//! Source control sidebar panel (druk's `GitPanel.tsx`).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::types::{ChangeArea, ChangeRow, GitPanelState, HitTarget, TextField, glyphs};

use super::draw::{Cx, bold, fill, follow, put, put_right, st, text_field, width};
use super::icons;
use super::sidebar::{draw_collapse_all, draw_scrollbar, panel_header, parse_hex, row_bg, status_color};
use super::text::cut;

pub(crate) fn render(buf: &mut Buffer, area: Rect, state: &GitPanelState, focused: bool, cx: &mut Cx) {
    if area.width == 0 || area.height == 0 {
        cx.hits.viewports.sidebar_list = 0;
        return;
    }
    let c = cx.c;

    // Row 0: SOURCE CONTROL + optional `▴ ` collapse-all + headline (`vs base` or branch).
    let raw_headline = match &state.base {
        Some(base) => format!("vs {base}"),
        None => state.headline.clone(),
    };
    let head_room = area.width.saturating_sub(19).max(6) as usize;
    let headline = cut(&raw_headline, head_room);
    let head_w = width(&headline);
    let collapse_w = if state.can_collapse { 2 } else { 0 };
    let right_reserved = head_w + collapse_w + 1;
    panel_header(buf, area, "Source control", focused, right_reserved, cx);

    let head_fg = if state.base.is_some() {
        c.accent
    } else if focused {
        c.text
    } else {
        c.dim
    };
    let head_x = area.right().saturating_sub(head_w + 1);
    if head_w > 0 && head_x >= area.x {
        put(buf, head_x, area.y, &headline, st(head_fg, c.sidebar_bg), area.right().saturating_sub(1));
    }
    if state.can_collapse && head_x >= area.x + 2 {
        draw_collapse_all(buf, head_x - 2, area.y, true, cx);
    }

    let mut y = area.y + 1;

    // Rows 1..=2 (when in_repo && staging): commit message box + Commit / Sync buttons.
    if state.in_repo && state.staging {
        if y < area.bottom() {
            let msg_rect = Rect::new(area.x, y, area.width, 1);
            let hovered = cx.hovered(msg_rect) && !state.message_editing;
            let bg = if hovered { c.hover_bg } else { c.sidebar_bg };
            fill(buf, msg_rect, bg);
            let after_icon = put(buf, area.x + 1, y, glyphs::MESSAGE, st(c.faint, bg), area.right());
            let field_w = area.right().saturating_sub(after_icon);
            if field_w > 0 {
                let field_rect = Rect::new(after_icon, y, field_w, 1);
                if state.message_editing {
                    let placeholder = if state.has_message_history {
                        "Commit message (↑ history)"
                    } else {
                        "Commit message"
                    };
                    let tf = TextField {
                        value: state.commit_message.clone(),
                        cursor: state.message_cursor,
                        placeholder: placeholder.into(),
                    };
                    text_field(buf, field_rect, &tf, true, &c);
                } else if state.commit_message.is_empty() {
                    let s = cut("Message (c to edit)", usize::from(field_w));
                    put(buf, field_rect.x, y, &s, st(c.faint, bg), field_rect.right());
                } else {
                    let s = cut(&state.commit_message, usize::from(field_w));
                    put(buf, field_rect.x, y, &s, st(c.text, bg), field_rect.right());
                }
            }
            cx.hit(msg_rect, HitTarget::CommitMessage);
            y += 1;
        }

        if y < area.bottom() {
            let btn_row = Rect::new(area.x, y, area.width, 1);
            fill(buf, btn_row, c.sidebar_bg);

            // Commit button on the left.
            let commit_label = if state.busy { glyphs::COMMIT_BUSY } else { glyphs::COMMIT };
            let commit_w = width(commit_label).min(area.width.saturating_sub(1));
            let commit_rect = Rect::new(area.x + 1, y, commit_w, 1);
            let commit_lit = cx.hovered(commit_rect) && !state.busy;
            let commit_bg = if commit_lit { c.hover_bg } else { c.sidebar_bg };
            let commit_fg = if state.busy { c.faint } else { c.accent };
            fill(buf, commit_rect, commit_bg);
            put(buf, commit_rect.x, y, commit_label, bold(st(commit_fg, commit_bg)), commit_rect.right());
            cx.hit(commit_rect, HitTarget::CommitButton);

            // Sync / publish button on the right.
            if state.has_branch {
                let sync_label = if state.has_upstream {
                    let mut s = String::from(glyphs::SYNC);
                    if state.ahead > 0 {
                        s.push_str(&format!(" {}{}", glyphs::AHEAD, state.ahead));
                    }
                    if state.behind > 0 {
                        s.push_str(&format!(" {}{}", glyphs::BEHIND, state.behind));
                    }
                    s.push(' ');
                    s
                } else {
                    format!("{} ", glyphs::PUBLISH)
                };
                let sync_w = width(&sync_label);
                let min_x = commit_rect.right().saturating_add(1);
                if min_x < area.right() {
                    let avail = area.right() - min_x;
                    let draw_w = sync_w.min(avail);
                    let sx = area.right() - draw_w;
                    let sync_rect = Rect::new(sx, y, draw_w, 1);
                    let sync_lit = cx.hovered(sync_rect) && !state.busy;
                    let sync_bg = if sync_lit { c.hover_bg } else { c.sidebar_bg };
                    let sync_fg = if state.busy {
                        c.faint
                    } else if sync_lit {
                        c.text
                    } else {
                        c.dim
                    };
                    fill(buf, sync_rect, sync_bg);
                    put(buf, sx, y, &sync_label, st(sync_fg, sync_bg), sync_rect.right());
                    cx.hit(sync_rect, HitTarget::SyncButton);
                }
            }
            y += 1;
        }
    }

    if y >= area.bottom() {
        cx.hits.viewports.sidebar_list = 0;
        return;
    }

    let list_area = Rect::new(area.x, y, area.width, area.bottom() - y);
    let h = usize::from(list_area.height);
    cx.hits.viewports.sidebar_list = list_area.height;

    if !state.in_repo || state.rows.is_empty() {
        let msg = if state.in_repo { "no changes" } else { "open a repository to use git" };
        let s = cut(msg, area.width.saturating_sub(2) as usize);
        put(buf, list_area.x + 2, list_area.y, &s, st(c.faint, c.sidebar_bg), list_area.right());
        return;
    }

    let cur = state.cursor.min(state.rows.len().saturating_sub(1));
    let start = follow(state.rows.len(), state.scroll, h, cur);
    let end = (start + h).min(state.rows.len());

    let stage_cols: u16 = if state.staging { 2 } else { 0 };

    for (vis, i) in (start..end).enumerate() {
        let row = &state.rows[i];
        let ry = list_area.y + vis as u16;
        let row_rect = Rect::new(list_area.x, ry, list_area.width, 1);
        let is_cur = i == cur;
        let hovered = cx.hovered(row_rect);
        let bg = row_bg(is_cur, focused, hovered, &c);
        fill(buf, row_rect, bg);

        let right_after_stage = list_area.right().saturating_sub(stage_cols);
        let row_area = match row {
            ChangeRow::Section { area, .. } | ChangeRow::Dir { area, .. } => *area,
            ChangeRow::File { change, .. } => change.area,
        };

        match row {
            ChangeRow::Section { area: ch_area, count, collapsed } => {
                let arrow = if *collapsed { glyphs::DIR_CLOSED } else { glyphs::DIR_OPEN };
                let x = put(buf, list_area.x + 1, ry, &format!("{arrow} "), st(c.dim, bg), right_after_stage);
                let count_s = format!("{count} ");
                let count_x = put_right(buf, right_after_stage, ry, &count_s, st(c.faint, bg), x);
                let label = cut(ch_area.title(), usize::from(count_x.saturating_sub(x)));
                put(buf, x, ry, &label, bold(st(c.folder, bg)), count_x);
            }
            ChangeRow::Dir { label, depth, collapsed, .. } => {
                let indent = 1 + (*depth as u16) * 2;
                let base = label.rsplit('/').next().unwrap_or(label);
                let icon = cx
                    .t
                    .icons
                    .as_ref()
                    .map(|t| icons::icon_for(t, base, true, !collapsed));
                let glyph = icon
                    .as_ref()
                    .map(|e| e.glyph.as_str())
                    .unwrap_or(if *collapsed { glyphs::DIR_CLOSED } else { glyphs::DIR_OPEN });
                let gcol = icon
                    .as_ref()
                    .and_then(|e| e.color.as_deref())
                    .and_then(parse_hex)
                    .unwrap_or(c.dim);
                let x = put(buf, list_area.x + indent, ry, &format!("{glyph} "), st(gcol, bg), right_after_stage);
                let short = cut(label, usize::from(right_after_stage.saturating_sub(x)));
                put(buf, x, ry, &short, bold(st(c.folder, bg)), right_after_stage);
            }
            ChangeRow::File { change, label, depth } => {
                let indent = 1 + (*depth as u16) * 2;
                let base = change.rel.rsplit('/').next().unwrap_or(label);
                let icon = cx
                    .t
                    .icons
                    .as_ref()
                    .map(|t| icons::icon_for(t, base, false, false));
                let glyph = icon.as_ref().map(|e| e.glyph.as_str()).unwrap_or("");
                let gcol = icon
                    .as_ref()
                    .and_then(|e| e.color.as_deref())
                    .and_then(parse_hex)
                    .unwrap_or(c.faint);
                let x = put(buf, list_area.x + indent, ry, &format!("{glyph} "), st(gcol, bg), right_after_stage);
                let mark_s = format!("{} ", change.status.mark());
                let mark_x = put_right(buf, right_after_stage, ry, &mark_s, st(status_color(change.status, &c), bg), x);
                let short = cut(label, usize::from(mark_x.saturating_sub(x)));
                put(buf, x, ry, &short, st(c.text, bg), mark_x);
            }
        }

        // Stage / unstage glyph (`−` for staged, `+` otherwise) held open for alignment.
        if state.staging && list_area.width >= 2 {
            let show_stage = matches!(row, ChangeRow::Section { .. }) || is_cur || hovered;
            if show_stage {
                let sg = if row_area == ChangeArea::Staged { glyphs::UNSTAGE } else { glyphs::STAGE };
                put(buf, right_after_stage, ry, &format!("{sg} "), st(c.accent, bg), list_area.right());
            }
        }

        cx.hit(row_rect, HitTarget::SidebarRow(i));
    }

    draw_scrollbar(buf, list_area, state.rows.len(), start, &c);
}
