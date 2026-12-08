//! Review notes sidebar panel (druk's `ReviewPanel.tsx`).
#![allow(dead_code)]

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::types::{HitTarget, ReviewPanelState, ReviewRow, glyphs};

use super::draw::{Cx, bold, fill, follow, put, put_right, st, width};
use super::sidebar::{draw_collapse_all, draw_scrollbar, panel_header, row_bg};
use super::text::cut;

pub(crate) fn render(
    buf: &mut Buffer,
    area: Rect,
    state: &ReviewPanelState,
    focused: bool,
    review_count: usize,
    cx: &mut Cx,
) {
    if area.width == 0 || area.height == 0 {
        cx.hits.viewports.sidebar_list = 0;
        return;
    }
    let c = cx.c;

    // Row 0: REVIEW header + optional `▴ ` + `N item(s)`.
    let count_raw = format!("{review_count} item{}", if review_count == 1 { "" } else { "s" });
    let count_label = cut(&count_raw, area.width.saturating_sub(12).max(4) as usize);
    let count_w = width(&count_label);
    let collapse_w = if state.can_collapse { 2 } else { 0 };
    panel_header(buf, area, "Review", focused, count_w + collapse_w + 1, cx);

    let count_x = area.right().saturating_sub(count_w + 1);
    let count_fg = if focused { c.text } else { c.dim };
    if count_w > 0 && count_x >= area.x {
        put(buf, count_x, area.y, &count_label, st(count_fg, c.sidebar_bg), area.right().saturating_sub(1));
    }
    if state.can_collapse && count_x >= area.x + 2 {
        draw_collapse_all(buf, count_x - 2, area.y, true, cx);
    }

    if area.height == 1 {
        cx.hits.viewports.sidebar_list = 0;
        return;
    }

    // Reserve 1 bottom row for the key hint footer when there are ≥ 2 rows below the header.
    let footer_h: u16 = if area.height >= 3 { 1 } else { 0 };
    let list_area = Rect::new(area.x, area.y + 1, area.width, area.height - 1 - footer_h);
    let h = usize::from(list_area.height);
    cx.hits.viewports.sidebar_list = list_area.height;

    if state.rows.is_empty() {
        let s = cut("no review notes", area.width.saturating_sub(2) as usize);
        put(buf, list_area.x + 2, list_area.y, &s, st(c.faint, c.sidebar_bg), list_area.right());
    } else {
        let cur = state.cursor.min(state.rows.len().saturating_sub(1));
        let start = follow(state.rows.len(), state.scroll, h, cur);
        let end = (start + h).min(state.rows.len());

        for (vis, i) in (start..end).enumerate() {
            let row = &state.rows[i];
            let ry = list_area.y + vis as u16;
            let row_rect = Rect::new(list_area.x, ry, list_area.width, 1);
            let bg = row_bg(i == cur, focused, cx.hovered(row_rect), &c);
            fill(buf, row_rect, bg);

            match row {
                ReviewRow::File { rel, count, collapsed, .. } => {
                    let arrow = if *collapsed { glyphs::DIR_CLOSED } else { glyphs::DIR_OPEN };
                    let x = put(buf, list_area.x + 1, ry, &format!("{arrow} "), st(c.dim, bg), list_area.right());
                    let count_s = format!("{count} ");
                    let count_x = put_right(buf, list_area.right(), ry, &count_s, st(c.faint, bg), x);
                    let short = cut(rel, usize::from(count_x.saturating_sub(x)));
                    put(buf, x, ry, &short, bold(st(c.folder, bg)), count_x);
                }
                ReviewRow::Note { note, depth, .. } => {
                    let indent: u16 = if *depth > 0 { 5 } else { 3 };
                    let raw_label = if *depth > 0 {
                        match &note.author {
                            Some(a) => format!("↳ @{a}"),
                            None => "↳ you".to_string(),
                        }
                    } else {
                        format!("{} {}", note.kind.label(), note.line + 1)
                    };
                    let max_label = list_area.width.saturating_sub(indent + 2) as usize;
                    let label = cut(&raw_label, max_label);
                    let label_fg = if *depth == 0 { c.accent } else { c.dim };
                    let after_label = put(buf, list_area.x + indent, ry, &label, st(label_fg, bg), list_area.right());

                    let body_room = list_area.right().saturating_sub(after_label + 2) as usize;
                    if body_room > 3 {
                        let flat: String = note.body.split_whitespace().collect::<Vec<_>>().join(" ");
                        let snippet = cut(&flat, body_room);
                        put(buf, after_label + 1, ry, &snippet, st(c.text, bg), list_area.right().saturating_sub(1));
                    }
                }
            }

            cx.hit(row_rect, HitTarget::SidebarRow(i));
        }

        draw_scrollbar(buf, list_area, state.rows.len(), start, &c);
    }

    if footer_h > 0 {
        let fy = area.bottom() - 1;
        let frect = Rect::new(area.x, fy, area.width, 1);
        fill(buf, frect, c.sidebar_bg);
        let hint = cut("↑↓ · Enter · r reply · ⌫ · Esc", area.width.saturating_sub(2) as usize);
        put(buf, area.x + 1, fy, &hint, st(c.faint, c.sidebar_bg), area.right());
    }
}
