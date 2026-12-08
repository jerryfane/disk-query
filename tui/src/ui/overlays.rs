//! Overlays: rounded modals (Prompt, Confirm, Choice, List/palette/pickers,
//! Search in-file & project, Problems, Help), bottom KeyPeek strip,
//! and caret-anchored Completion & Hover popups.
//!
//! Ported from druk's `Overlay.tsx`, `PromptModal.tsx`, `ConfirmModal.tsx`,
//! `ChoiceModal.tsx`, `FilterList.tsx`, `CommandPalette.tsx`, `FilePicker.tsx`,
//! `SearchPanel.tsx`, `ProblemsModal.tsx`, `HelpOverlay.tsx`, `KeyPeek.tsx`,
//! `CompletionMenu.tsx`, and `HoverPeek.tsx`.

use std::collections::HashSet;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier};

use crate::types::{
    ChoiceOverlay, CompletionItem, ConfirmOverlay, ContextMenuOverlay, Diagnostic, HelpOverlay,
    HelpSection, HitTarget, KeyPeekOverlay, KeyScope, ListItem, ListKind, ListOverlay,
    OverlayState, ProblemRow, ProblemsOverlay, PromptOverlay, SearchMatch, SearchOptions,
    SearchOverlay, SearchScope, Severity, StyledLine, UiColors, glyphs,
};

use super::draw::{
    Align, Cx, PAD, bold, fill, follow, list_rows, modal, modal_width, put, put_right,
    rounded_box, st, text_field, top_inset, width, window,
};
use super::editor_pane::severity_color;
use super::text::{char_width, cut, display_width, fit, wrap_text};
use super::theme::syntax_style;

fn pad_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!(" {trimmed} ")
    }
}

fn scope_label(scope: KeyScope) -> &'static str {
    match scope {
        KeyScope::Editor => "editor",
        KeyScope::Extensions => "extensions",
        KeyScope::Git => "source control",
        KeyScope::Review => "review",
        KeyScope::Tree => "file tree",
    }
}

pub(crate) fn render(buf: &mut Buffer, screen: Rect, ov: &OverlayState, cx: &mut Cx) {
    if screen.width == 0 || screen.height == 0 {
        return;
    }
    match ov {
        OverlayState::Prompt(p) => render_prompt(buf, screen, p, cx),
        OverlayState::Confirm(cf) => render_confirm(buf, screen, cf, cx),
        OverlayState::Choice(ch) => render_choice(buf, screen, ch, cx),
        OverlayState::List(list) => render_list(buf, screen, list, cx),
        OverlayState::Search(s) => render_search(buf, screen, s, cx),
        OverlayState::Problems(pr) => render_problems(buf, screen, pr, cx),
        OverlayState::Help(help) => render_help(buf, screen, help, cx),
        OverlayState::KeyPeek(kp) => render_key_peek(buf, screen, kp, cx),
        OverlayState::Completion { items, selected } => {
            render_completion(buf, screen, items, *selected, cx);
        }
        OverlayState::Hover { title, lines } => render_hover(buf, screen, title, lines, cx),
        OverlayState::ContextMenu(cm) => render_context_menu(buf, screen, cm, cx),
    }
}

// ── 1. Prompt ───────────────────────────────────────────────────────────────

fn render_prompt(buf: &mut Buffer, screen: Rect, p: &PromptOverlay, cx: &mut Cx) {
    let c = cx.c;
    let w = modal_width(screen.width, 0.5, 60, 80);
    let has_err = p.error.as_deref().is_some_and(|e| !e.is_empty());
    let inner_h = 3 + u16::from(has_err);
    let inner = modal(buf, cx, screen, w, inner_h, &pad_title(&p.title), None, Align::Center, true);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut y = inner.y;
    text_field(buf, Rect::new(inner.x, y, inner.width, 1), &p.field, true, &c);
    y += 1;

    if let Some(err) = p.error.as_deref().filter(|e| !e.is_empty()) {
        if y < inner.bottom() {
            let shown = cut(err, usize::from(inner.width));
            put(buf, inner.x, y, &shown, st(c.error, c.panel_bg), inner.right());
            y += 1;
        }
    }

    // Blank spacer line, then footer.
    let footer_y = (y + 1).min(inner.bottom().saturating_sub(1));
    if footer_y < inner.bottom() && footer_y > inner.y {
        let footer = if p.footer.is_empty() {
            "Enter confirm · Esc cancel"
        } else {
            &p.footer
        };
        let shown = cut(footer, usize::from(inner.width));
        put(buf, inner.x, footer_y, &shown, st(c.dim, c.panel_bg), inner.right());
    }
}

// ── 2. Confirm ──────────────────────────────────────────────────────────────

fn render_confirm(buf: &mut Buffer, screen: Rect, cf: &ConfirmOverlay, cx: &mut Cx) {
    let c = cx.c;
    let w = modal_width(screen.width, 0.5, 60, 84);
    let content_w = usize::from(w.min(screen.width).saturating_sub(2 + 2 * PAD)).max(1);
    let max_msg = usize::from(screen.height.saturating_sub(7)).max(1);
    let mut lines = wrap_text(&cf.message, content_w);
    lines.truncate(max_msg);

    let accent = cf.danger.then_some(c.error);
    let inner_h = (lines.len() as u16) + 3; // message + blank + buttons + footer
    let inner = modal(
        buf,
        cx,
        screen,
        w,
        inner_h,
        &pad_title(&cf.title),
        accent,
        Align::Center,
        true,
    );
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut y = inner.y;
    for line in &lines {
        if y >= inner.bottom() {
            break;
        }
        put(buf, inner.x, y, &cut(line, usize::from(inner.width)), st(c.text, c.panel_bg), inner.right());
        y += 1;
    }

    // Blank row before buttons if room permits.
    if y + 2 < inner.bottom() {
        y += 1;
    }

    if y < inner.bottom() {
        let verb = if cf.verb.is_empty() { "Confirm" } else { &cf.verb };
        let confirm_lbl = format!(" {verb} ");
        let cancel_lbl = " Cancel ";
        let confirm_w = width(&confirm_lbl).min(inner.width);
        let confirm_rect = Rect::new(inner.x, y, confirm_w, 1);
        let confirm_accent = if cf.danger { c.error } else { c.accent };
        let (cfg, cbg) = if cf.confirm_selected {
            (c.solid_bg, confirm_accent)
        } else if cx.hovered(confirm_rect) {
            (confirm_accent, c.hover_bg)
        } else {
            (confirm_accent, c.solid_bg)
        };
        fill(buf, confirm_rect, cbg);
        put(buf, confirm_rect.x, y, &confirm_lbl, bold(st(cfg, cbg)), confirm_rect.right());
        cx.hit(confirm_rect, HitTarget::OverlayConfirm);

        let cancel_x = confirm_rect.right().saturating_add(2);
        if cancel_x < inner.right() {
            let cancel_w = width(cancel_lbl).min(inner.right() - cancel_x);
            let cancel_rect = Rect::new(cancel_x, y, cancel_w, 1);
            let (kfg, kbg) = if !cf.confirm_selected {
                (c.text, c.tree_selected_bg)
            } else if cx.hovered(cancel_rect) {
                (c.text, c.hover_bg)
            } else {
                (c.dim, c.solid_bg)
            };
            fill(buf, cancel_rect, kbg);
            put(buf, cancel_rect.x, y, cancel_lbl, st(kfg, kbg), cancel_rect.right());
            cx.hit(cancel_rect, HitTarget::OverlayCancel);
        }
        y += 1;
    }

    if y < inner.bottom() {
        let hint = format!("Enter to {} · Esc to cancel", cf.verb);
        put(buf, inner.x, y, &cut(&hint, usize::from(inner.width)), st(c.dim, c.panel_bg), inner.right());
    }
}

// ── 3. Choice ───────────────────────────────────────────────────────────────

fn render_choice(buf: &mut Buffer, screen: Rect, ch: &ChoiceOverlay, cx: &mut Cx) {
    let c = cx.c;
    let w = modal_width(screen.width, 0.54, 64, 88);
    let content_w = usize::from(w.min(screen.width).saturating_sub(2 + 2 * PAD)).max(1);
    let mut msg_lines = if ch.message.is_empty() {
        Vec::new()
    } else {
        wrap_text(&ch.message, content_w)
    };
    let max_msg = usize::from(screen.height.saturating_sub(9)).max(1);
    msg_lines.truncate(max_msg);

    let msg_block = if msg_lines.is_empty() { 0 } else { msg_lines.len() as u16 + 1 };
    let max_choices = screen.height.saturating_sub(4 + msg_block).max(1) as usize;
    let shown_choices = ch.choices.len().clamp(1, max_choices);
    let inner_h = msg_block + shown_choices as u16 + 2; // + blank + footer

    let inner = modal(
        buf,
        cx,
        screen,
        w,
        inner_h,
        &pad_title(&ch.title),
        Some(c.dirty),
        Align::Center,
        true,
    );
    if inner.width == 0 || inner.height == 0 {
        cx.hits.viewports.overlay_list = 0;
        return;
    }

    let mut y = inner.y;
    for line in &msg_lines {
        if y >= inner.bottom() {
            break;
        }
        put(buf, inner.x, y, &cut(line, usize::from(inner.width)), st(c.text, c.panel_bg), inner.right());
        y += 1;
    }
    if !msg_lines.is_empty() && y < inner.bottom() {
        y += 1;
    }

    let footer_reserve = if inner.bottom().saturating_sub(y) >= 3 { 2 } else { u16::from(inner.bottom().saturating_sub(y) >= 2) };
    let list_h = inner.bottom().saturating_sub(y).saturating_sub(footer_reserve);
    cx.hits.viewports.overlay_list = list_h;

    if ch.choices.is_empty() {
        if list_h > 0 {
            put(buf, inner.x, y, "No choices", st(c.dim, c.panel_bg), inner.right());
        }
    } else if list_h > 0 {
        let sel = ch.selected.min(ch.choices.len() - 1);
        let start = follow(ch.choices.len(), 0, usize::from(list_h), sel);
        let range = window(ch.choices.len(), start, usize::from(list_h));
        for (vis, idx) in range.enumerate() {
            let item = &ch.choices[idx];
            let ry = y + vis as u16;
            let row_rect = Rect::new(inner.x, ry, inner.width, 1);
            let active = idx == sel;
            let bg = if active {
                c.tree_selected_bg
            } else if cx.hovered(row_rect) {
                c.hover_bg
            } else {
                c.panel_bg
            };
            fill(buf, row_rect, bg);
            let bar = if active { "▌ " } else { "  " };
            let x = put(buf, inner.x, ry, bar, st(c.dirty, bg), inner.right());
            let mut right_limit = inner.right();
            if !item.note.is_empty() && right_limit > x + 6 {
                let note_s = format!(" {} ", cut(&item.note, usize::from(inner.width / 3)));
                right_limit = put_right(buf, inner.right(), ry, &note_s, st(c.faint, bg), x + 4);
            }
            let room = usize::from(right_limit.saturating_sub(x));
            let fg = if active { c.text } else { c.dim };
            put(buf, x, ry, &cut(&item.label, room), st(fg, bg), right_limit);
            cx.hit(row_rect, HitTarget::OverlayItem(idx));
        }
    }

    if inner.bottom() > inner.y {
        let fy = inner.bottom() - 1;
        put(
            buf,
            inner.x,
            fy,
            &cut("↑↓ choose · Enter confirm · Esc cancel", usize::from(inner.width)),
            st(c.dim, c.panel_bg),
            inner.right(),
        );
    }
}

// ── 4. List (Palette, Files, Tabs, Branches, Workspaces, …) ─────────────────

#[allow(clippy::too_many_arguments)]
fn draw_matched_label(
    buf: &mut Buffer,
    mut x: u16,
    y: u16,
    max_x: u16,
    label: &str,
    matched: &[usize],
    kind: ListKind,
    active: bool,
    bg: Color,
    c: &UiColors,
) -> u16 {
    if x >= max_x {
        return x;
    }
    let room = usize::from(max_x - x);
    let shown = cut(label, room);
    let base_fg = if active { c.text } else { c.dim };
    let dir_end = if kind == ListKind::Files {
        shown.rfind('/').map(|b| shown[..=b].chars().count()).unwrap_or(0)
    } else {
        0
    };

    if matched.is_empty() && dir_end == 0 {
        return put(buf, x, y, &shown, st(base_fg, bg), max_x);
    }

    let hit_set: HashSet<usize> = matched.iter().copied().collect();
    for (ci, ch) in shown.chars().enumerate() {
        let w = char_width(ch) as u16;
        if w == 0 {
            continue;
        }
        if x + w > max_x {
            break;
        }
        let style = if hit_set.contains(&ci) {
            bold(st(c.accent, bg))
        } else if ci < dir_end {
            st(c.faint, bg)
        } else {
            st(base_fg, bg)
        };
        let mut tmp = [0u8; 4];
        x = put(buf, x, y, ch.encode_utf8(&mut tmp), style, max_x);
    }
    x
}

fn render_list(buf: &mut Buffer, screen: Rect, list: &ListOverlay, cx: &mut Cx) {
    let c = cx.c;
    let w = match list.kind {
        ListKind::Files | ListKind::Locations => modal_width(screen.width, 0.62, 72, 110),
        ListKind::Palette => modal_width(screen.width, 0.55, 58, 92),
        _ => modal_width(screen.width, 0.56, 56, 92),
    };
    let visible_rows = list_rows(screen.height.saturating_sub(top_inset(screen.height)), 8, 18);
    let title = if !list.trail.is_empty() {
        format!(" {} ", list.trail.join(" › "))
    } else {
        pad_title(&list.title)
    };
    let inner_h = 1 + 1 + visible_rows + 1;
    let inner = modal(buf, cx, screen, w, inner_h, &title, None, Align::Top, true);
    if inner.width == 0 || inner.height == 0 {
        cx.hits.viewports.overlay_list = 0;
        return;
    }

    // Row 0: query input.
    text_field(buf, Rect::new(inner.x, inner.y, inner.width, 1), &list.query, true, &c);

    // Reserve row 1 blank (when tall enough) and last row footer.
    let list_top = if inner.height >= 4 { inner.y + 2 } else { inner.y + 1 };
    let footer_h = u16::from(inner.height >= 3);
    let list_h = inner.bottom().saturating_sub(list_top).saturating_sub(footer_h);
    cx.hits.viewports.overlay_list = list_h;

    if list.items.is_empty() {
        if list_h > 0 {
            let empty = if list.empty.is_empty() { "No matches" } else { &list.empty };
            put(buf, inner.x, list_top, &cut(empty, usize::from(inner.width)), st(c.dim, c.panel_bg), inner.right());
        }
    } else if list_h > 0 {
        let sel = list.selected.min(list.items.len() - 1);
        let start = follow(list.items.len(), list.scroll, usize::from(list_h), sel);
        let range = window(list.items.len(), start, usize::from(list_h));
        for (vis, idx) in range.enumerate() {
            let item: &ListItem = &list.items[idx];
            let ry = list_top + vis as u16;
            let row_rect = Rect::new(inner.x, ry, inner.width, 1);
            let active = idx == sel;
            let bg = if active {
                c.tree_selected_bg
            } else if cx.hovered(row_rect) {
                c.hover_bg
            } else {
                c.panel_bg
            };
            fill(buf, row_rect, bg);

            let bar = if active { "▌ " } else { "  " };
            let mut x = put(buf, inner.x, ry, bar, st(c.accent, bg), inner.right());
            if item.checked {
                x = put(buf, x, ry, &format!("{} ", glyphs::CHECK), st(c.git_added, bg), inner.right());
            }

            // Right-aligned hint (e.g. key chord) and submenu chevron.
            let mut right_limit = inner.right();
            if item.has_children && right_limit > x + 2 {
                let chev = format!(" {} ", glyphs::SUBMENU);
                right_limit = put_right(buf, right_limit, ry, &chev, st(c.dim, bg), x + 2);
            }
            if !item.hint.is_empty() && right_limit > x + 4 {
                let hint_s = format!(" {} ", item.hint);
                right_limit = put_right(buf, right_limit, ry, &hint_s, st(c.faint, bg), x + 4);
            }

            let after_lbl = draw_matched_label(
                buf,
                x,
                ry,
                right_limit,
                &item.label,
                &item.matched,
                list.kind,
                active,
                bg,
                &c,
            );

            if !item.detail.is_empty() && after_lbl + 2 < right_limit {
                let det_room = usize::from(right_limit - (after_lbl + 2));
                if det_room >= 2 {
                    let det = cut(&item.detail, det_room);
                    put(buf, after_lbl + 2, ry, &det, st(c.faint, bg), right_limit);
                }
            }

            cx.hit(row_rect, HitTarget::OverlayItem(idx));
        }
    }

    if footer_h > 0 {
        let footer = match list.kind {
            ListKind::Palette if !list.trail.is_empty() => "←/Esc back · Enter run",
            ListKind::Palette => "↑↓ move · Enter open · Esc close",
            ListKind::Files => "↑↓ move · Enter open · Esc close",
            _ => "↑↓ move · Enter select · Esc close",
        };
        let fy = inner.bottom() - 1;
        put(buf, inner.x, fy, &cut(footer, usize::from(inner.width)), st(c.dim, c.panel_bg), inner.right());
    }
}

// ── 5. Search (in-file top-right no scrim, project centered with preview) ───

fn draw_search_options(buf: &mut Buffer, right: u16, y: u16, min_x: u16, opts: SearchOptions, c: &UiColors) -> u16 {
    let chips = [
        (".*", opts.regex),
        ("ab", opts.whole_word),
        ("Aa", opts.case_sensitive),
    ];
    let mut rx = right;
    for (label, lit) in chips {
        let chip = format!(" {label} ");
        let cw = width(&chip);
        if rx < min_x + cw {
            break;
        }
        rx -= cw;
        let bg = if lit { c.tree_selected_bg } else { c.panel_bg };
        let style = if lit { bold(st(c.accent, bg)) } else { st(c.dim, bg) };
        fill(buf, Rect::new(rx, y, cw, 1), bg);
        put(buf, rx, y, &chip, style, rx + cw);
    }
    rx
}

enum FlatSearchRow<'a> {
    File { rel: &'a str, count: usize, folded: bool },
    Match(&'a SearchMatch),
}

fn slice_around_match(text: &str, col: usize, room: usize) -> (String, usize, bool) {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= room {
        return (text.to_string(), col.min(chars.len()), false);
    }
    let start = col.saturating_sub(12).min(chars.len().saturating_sub(room));
    let end = (start + room).min(chars.len());
    let sliced: String = chars[start..end].iter().collect();
    (sliced, col.saturating_sub(start), start > 0)
}

#[allow(clippy::too_many_arguments)]
fn draw_styled_preview_line(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    max_x: u16,
    line_no: usize,
    styled: &StyledLine,
    hit: Option<&SearchMatch>,
    replace: Option<&str>,
    cx: &Cx,
) {
    let c = &cx.c;
    let is_hit = hit.is_some_and(|h| h.line == line_no);
    let bg = if is_hit { c.current_line } else { c.solid_bg };
    fill(buf, Rect::new(x, y, max_x.saturating_sub(x), 1), bg);

    let gutter = format!("{:>5} ", line_no + 1);
    let mut px = put(buf, x, y, &gutter, st(c.gutter, bg), max_x);
    if px >= max_x {
        return;
    }

    let chars: Vec<char> = styled.text.chars().collect();
    let mut char_styles = vec![st(if is_hit { c.text } else { c.dim }, bg); chars.len()];
    for sp in &styled.spans {
        let s = sp.start.min(chars.len());
        let e = sp.end.min(chars.len());
        if s < e {
            let syn = syntax_style(cx.t, &sp.group).bg(bg);
            for st_cell in &mut char_styles[s..e] {
                *st_cell = syn;
            }
        }
    }

    let room = usize::from(max_x.saturating_sub(px));
    let shift = if let Some(h) = hit.filter(|h| h.line == line_no) {
        if h.end_col > room { h.col.saturating_sub(12) } else { 0 }
    } else {
        0
    };
    if shift > 0 {
        px = put(buf, px, y, glyphs::ELLIPSIS, st(c.dim, bg), max_x);
    }

    let (hit_start, hit_end) = match hit.filter(|h| h.line == line_no) {
        Some(h) => (h.col, h.end_col),
        None => (usize::MAX, usize::MAX),
    };
    let swap = replace.unwrap_or("");
    let mut drew_swap = false;

    for (ci, &ch) in chars.iter().enumerate().skip(shift) {
        let ch = if ch == '\t' { ' ' } else { ch };
        let w = char_width(ch) as u16;
        if w == 0 {
            continue;
        }
        if px + w > max_x {
            break;
        }
        let mut style = char_styles[ci];
        if ci >= hit_start && ci < hit_end {
            style = if !swap.is_empty() {
                st(c.git_deleted, bg).add_modifier(Modifier::CROSSED_OUT)
            } else {
                bold(st(c.accent, bg))
            };
        }
        let mut tmp = [0u8; 4];
        px = put(buf, px, y, ch.encode_utf8(&mut tmp), style, max_x);
        if !swap.is_empty() && !drew_swap && ci + 1 == hit_end {
            drew_swap = true;
            px = put(buf, px, y, swap, bold(st(c.git_added, bg)), max_x);
        }
    }
}

fn render_search(buf: &mut Buffer, screen: Rect, s: &SearchOverlay, cx: &mut Cx) {
    let c = cx.c;
    let listed = s.scope == SearchScope::Project;
    let replacing = s.replace.is_some();

    if !listed {
        // In-file search: compact top-right panel WITHOUT scrim.
        let w = modal_width(screen.width, 0.42, 44, 56);
        let inner_h = 3 + u16::from(replacing);
        let inner = modal(buf, cx, screen, w, inner_h, " Search in file ", None, Align::Right, false);
        cx.hits.viewports.overlay_list = 0;
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let mut y = inner.y;
        let opts_x = draw_search_options(buf, inner.right(), y, inner.x + 8, s.options, &c);
        let query_w = opts_x.saturating_sub(inner.x).saturating_sub(1).max(1);
        text_field(buf, Rect::new(inner.x, y, query_w, 1), &s.query, !s.replace_focused, &c);
        y += 1;

        if let Some(rep) = &s.replace {
            if y < inner.bottom() {
                text_field(buf, Rect::new(inner.x, y, inner.width, 1), rep, s.replace_focused, &c);
                y += 1;
            }
        }

        if y < inner.bottom() {
            let summary = if s.scanning && s.summary.is_empty() {
                "Searching…"
            } else {
                &s.summary
            };
            let sfg = if s.error { c.error } else { c.dim };
            put(buf, inner.x, y, &cut(summary, usize::from(inner.width)), st(sfg, c.panel_bg), inner.right());
            y += 1;
        }

        if y < inner.bottom() {
            let hints = if replacing {
                "Enter replace · Ctrl+A all · Tab back"
            } else {
                "Enter jump · Tab replace · Ctrl+C/W/R"
            };
            put(buf, inner.x, y, &cut(hints, usize::from(inner.width)), st(c.dim, c.panel_bg), inner.right());
        }
        return;
    }

    // Project search: wide top-centred panel WITH scrim, grouped results, and preview.
    let w = modal_width(screen.width, 0.86, 64, 160);
    let mut flat: Vec<FlatSearchRow<'_>> = Vec::new();
    for g in &s.groups {
        flat.push(FlatSearchRow::File { rel: &g.rel, count: g.matches.len(), folded: g.folded });
        if !g.folded {
            for m in &g.matches {
                flat.push(FlatSearchRow::Match(m));
            }
        }
    }

    let chrome: u16 = 4 + u16::from(replacing); // query + [replace] + summary + blank + footer
    let max_inner = screen.height.saturating_sub(2 + top_inset(screen.height)).max(4);
    let show_preview = !s.preview.is_empty() && screen.height >= 20 && max_inner > chrome + 5;
    let preview_lines_h: u16 = if show_preview {
        let cap = max_inner.saturating_sub(chrome + 4).min(9) as usize;
        s.preview.len().min(cap).max(1) as u16
    } else {
        0
    };
    let preview_total: u16 = if show_preview { preview_lines_h + 2 } else { 0 }; // blank/rule + lines
    let avail_list = max_inner.saturating_sub(chrome + preview_total);
    let results_h = avail_list.clamp(2, 18).min(max_inner.saturating_sub(chrome).max(1));
    let inner_h = (chrome + results_h + preview_total).min(screen.height.saturating_sub(2));

    let inner = modal(buf, cx, screen, w, inner_h, " Search in project ", None, Align::Top, true);
    if inner.width == 0 || inner.height == 0 {
        cx.hits.viewports.overlay_list = 0;
        return;
    }

    let mut y = inner.y;
    // Query + option chips.
    let opts_x = draw_search_options(buf, inner.right(), y, inner.x + 10, s.options, &c);
    let query_w = opts_x.saturating_sub(inner.x).saturating_sub(1).max(1);
    text_field(buf, Rect::new(inner.x, y, query_w, 1), &s.query, !s.replace_focused, &c);
    y += 1;

    if let Some(rep) = &s.replace {
        if y < inner.bottom() {
            text_field(buf, Rect::new(inner.x, y, inner.width, 1), rep, s.replace_focused, &c);
            y += 1;
        }
    }

    // Summary row.
    if y < inner.bottom() {
        let summary = if s.scanning {
            if s.summary.is_empty() {
                "Searching…".to_string()
            } else {
                format!("{} (searching…)", s.summary)
            }
        } else {
            s.summary.clone()
        };
        let sfg = if s.error { c.error } else { c.dim };
        put(buf, inner.x, y, &cut(&summary, usize::from(inner.width)), st(sfg, c.panel_bg), inner.right());
        y += 1;
    }

    // Blank spacer.
    if y + 2 < inner.bottom() {
        y += 1;
    }

    let footer_h = u16::from(inner.bottom() > y);
    let actual_preview = if show_preview && inner.bottom().saturating_sub(y + footer_h) > preview_total + 1 {
        preview_total
    } else {
        0
    };
    let list_h = inner.bottom().saturating_sub(y + footer_h + actual_preview);
    cx.hits.viewports.overlay_list = list_h;

    let replace_str = s.replace.as_ref().map(|r| r.value.as_str()).filter(|v| !v.is_empty());

    if flat.is_empty() {
        if list_h > 0 && !s.scanning && !s.query.value.is_empty() {
            put(buf, inner.x, y, "No matches", st(c.dim, c.panel_bg), inner.right());
        }
    } else if list_h > 0 {
        let sel = s.selected.min(flat.len() - 1);
        let start = follow(flat.len(), s.scroll, usize::from(list_h), sel);
        let range = window(flat.len(), start, usize::from(list_h));
        for (vis, idx) in range.enumerate() {
            let ry = y + vis as u16;
            let row_rect = Rect::new(inner.x, ry, inner.width, 1);
            let active = idx == sel;
            match &flat[idx] {
                FlatSearchRow::File { rel, count, folded } => {
                    let bg = if active {
                        c.tree_selected_bg
                    } else if cx.hovered(row_rect) {
                        c.hover_bg
                    } else {
                        c.solid_bar_bg
                    };
                    fill(buf, row_rect, bg);
                    let arrow = if *folded { glyphs::DIR_CLOSED } else { glyphs::DIR_OPEN };
                    let count_s = format!(" {count} match{} ", if *count == 1 { "" } else { "es" });
                    let cx_right = put_right(
                        buf,
                        inner.right(),
                        ry,
                        &count_s,
                        st(if active { c.accent } else { c.faint }, bg),
                        inner.x + 4,
                    );
                    let lbl = format!("{arrow} {rel}");
                    let room = usize::from(cx_right.saturating_sub(inner.x));
                    put(buf, inner.x, ry, &cut(&lbl, room), bold(st(c.folder, bg)), cx_right);
                }
                FlatSearchRow::Match(m) => {
                    let bg = if active {
                        c.tree_selected_bg
                    } else if cx.hovered(row_rect) {
                        c.hover_bg
                    } else {
                        c.panel_bg
                    };
                    fill(buf, row_rect, bg);
                    let bar = if active { "▌" } else { " " };
                    let mut mx = put(buf, inner.x, ry, bar, st(c.accent, bg), inner.right());
                    let gutter = format!("{:>5}  ", m.line + 1);
                    mx = put(
                        buf,
                        mx,
                        ry,
                        &gutter,
                        st(if active { c.accent } else { c.faint }, bg),
                        inner.right(),
                    );
                    let swap_len = replace_str.map_or(0, |r| display_width(r, 1));
                    let text_room = usize::from(inner.right().saturating_sub(mx)).saturating_sub(1 + swap_len);
                    let (sliced, rel_col, was_cut) = slice_around_match(&m.preview, m.col, text_room.max(1));
                    if was_cut {
                        mx = put(buf, mx, ry, glyphs::ELLIPSIS, st(c.dim, bg), inner.right());
                    }
                    let match_len = m.end_col.saturating_sub(m.col);
                    let chars: Vec<char> = sliced.chars().collect();
                    let head: String = chars[..rel_col.min(chars.len())].iter().collect();
                    let hit_end = (rel_col + match_len).min(chars.len());
                    let hit_s: String = chars[rel_col.min(chars.len())..hit_end].iter().collect();
                    let tail: String = chars[hit_end..].iter().collect();
                    let txt_fg = if active { c.text } else { c.dim };

                    mx = put(buf, mx, ry, &head, st(txt_fg, bg), inner.right());
                    if let Some(rep) = replace_str {
                        mx = put(
                            buf,
                            mx,
                            ry,
                            &hit_s,
                            st(c.git_deleted, bg).add_modifier(Modifier::CROSSED_OUT),
                            inner.right(),
                        );
                        mx = put(buf, mx, ry, rep, bold(st(c.git_added, bg)), inner.right());
                    } else {
                        mx = put(buf, mx, ry, &hit_s, bold(st(c.accent, bg)), inner.right());
                    }
                    put(buf, mx, ry, &tail, st(txt_fg, bg), inner.right());
                }
            }
            cx.hit(row_rect, HitTarget::OverlayItem(idx));
        }
    }
    y += list_h;

    // Context preview box.
    if actual_preview >= 2 {
        // Horizontal separator rule.
        let rule = "─".repeat(usize::from(inner.width));
        put(buf, inner.x, y, &rule, st(c.border, c.panel_bg), inner.right());
        y += 1;
        let max_lines = usize::from(actual_preview.saturating_sub(1));
        for (line_no, styled) in s.preview.iter().take(max_lines) {
            if y >= inner.bottom().saturating_sub(footer_h) {
                break;
            }
            draw_styled_preview_line(
                buf,
                inner.x,
                y,
                inner.right(),
                *line_no,
                styled,
                s.preview_hit.as_ref(),
                replace_str,
                cx,
            );
            y += 1;
        }
    }

    if footer_h > 0 {
        let hints = if replacing {
            "↑↓ move · Enter replace · Ctrl+A replace all · Tab back · Esc close"
        } else {
            "↑↓ move · Enter jump · Tab fold · Shift+Tab all · Ctrl+C/W/R · Esc close"
        };
        let fy = inner.bottom() - 1;
        put(buf, inner.x, fy, &cut(hints, usize::from(inner.width)), st(c.dim, c.panel_bg), inner.right());
    }
}

// ── 6. Problems ─────────────────────────────────────────────────────────────

fn diag_origin(d: &Diagnostic) -> String {
    match (&d.source, &d.code) {
        (Some(src), Some(code)) => format!("{src}({code})"),
        (None, Some(code)) => format!("({code})"),
        (Some(src), None) => src.clone(),
        (None, None) => String::new(),
    }
}

fn diag_location(r: &ProblemRow) -> String {
    format!("{}:{}:{}", r.rel, r.diagnostic.line + 1, r.diagnostic.col + 1)
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn render_problems(buf: &mut Buffer, screen: Rect, pr: &ProblemsOverlay, cx: &mut Cx) {
    let c = cx.c;
    let w = modal_width(screen.width, 0.7, 64, 120);
    let room = usize::from(w.min(screen.width).saturating_sub(2 + 2 * PAD)).max(1);

    let (mut errs, mut warns, mut infos) = (0usize, 0usize, 0usize);
    for row in &pr.rows {
        match row.diagnostic.severity {
            Severity::Error => errs += 1,
            Severity::Warning => warns += 1,
            Severity::Info | Severity::Hint => infos += 1,
        }
    }
    let mut parts = Vec::new();
    if errs > 0 {
        parts.push(format!("{errs} error{}", if errs == 1 { "" } else { "s" }));
    }
    if warns > 0 {
        parts.push(format!("{warns} warning{}", if warns == 1 { "" } else { "s" }));
    }
    if infos > 0 {
        parts.push(format!("{infos} info"));
    }
    let heading = if parts.is_empty() { "No problems".to_string() } else { parts.join(" · ") };

    let sel = pr.selected.min(pr.rows.len().saturating_sub(1));
    let cur = pr.rows.get(sel);
    let detail_lines: Vec<String> = cur.map_or_else(Vec::new, |r| {
        let mut wrapped = wrap_text(&one_line(&r.diagnostic.message), room);
        let max_d = usize::from(screen.height.saturating_sub(14)).clamp(1, 5);
        if wrapped.len() > max_d {
            let tail = wrapped[max_d - 1..].join(" ");
            wrapped.truncate(max_d - 1);
            wrapped.push(cut(&tail, room));
        }
        wrapped
    });
    let detail_h = detail_lines.len() as u16;
    let chrome = 5 + detail_h + u16::from(cur.is_some());
    let visible = list_rows(screen.height, chrome + 4, 20).min(pr.rows.len().max(1) as u16);
    let inner_h = (chrome + visible).min(screen.height.saturating_sub(2));

    let title = if pr.title.trim().is_empty() { " Problems ".to_string() } else { pad_title(&pr.title) };
    let inner = modal(buf, cx, screen, w, inner_h, &title, Some(c.dirty), Align::Center, true);
    if inner.width == 0 || inner.height == 0 {
        cx.hits.viewports.overlay_list = 0;
        return;
    }

    let mut y = inner.y;
    put(buf, inner.x, y, &cut(&heading, usize::from(inner.width)), st(c.dim, c.panel_bg), inner.right());
    y += 1;
    if y + 2 < inner.bottom() {
        y += 1; // blank row
    }

    let bottom_block = detail_h + u16::from(cur.is_some()) + 2; // detail + meta + blank + footer
    let list_h = inner.bottom().saturating_sub(y).saturating_sub(bottom_block.min(inner.bottom().saturating_sub(y).saturating_sub(1)));
    cx.hits.viewports.overlay_list = list_h;

    if pr.rows.is_empty() {
        if list_h > 0 {
            put(buf, inner.x, y, "No diagnostics", st(c.dim, c.panel_bg), inner.right());
        }
    } else if list_h > 0 {
        let loc_w = pr
            .rows
            .iter()
            .map(|r| display_width(&diag_location(r), 1))
            .max()
            .unwrap_or(0)
            .min((usize::from(inner.width) * 45) / 100);

        let start = follow(pr.rows.len(), pr.scroll, usize::from(list_h), sel);
        let range = window(pr.rows.len(), start, usize::from(list_h));
        for (vis, idx) in range.enumerate() {
            let row = &pr.rows[idx];
            let ry = y + vis as u16;
            let row_rect = Rect::new(inner.x, ry, inner.width, 1);
            let active = idx == sel;
            let bg = if active {
                c.tree_selected_bg
            } else if cx.hovered(row_rect) {
                c.hover_bg
            } else {
                c.panel_bg
            };
            fill(buf, row_rect, bg);

            let bar = if active { "▌ " } else { "  " };
            let mut rx = put(buf, inner.x, ry, bar, st(c.dirty, bg), inner.right());
            let sev = row.diagnostic.severity;
            rx = put(buf, rx, ry, &format!("{} ", sev.glyph()), st(severity_color(sev, &c), bg), inner.right());

            let txt_fg = if active { c.text } else { c.dim };
            let loc = fit(&diag_location(row), loc_w);
            rx = put(buf, rx, ry, &loc, st(txt_fg, bg), inner.right());

            let origin = diag_origin(&row.diagnostic);
            let mut right_limit = inner.right();
            if !origin.is_empty() && right_limit > rx + 6 {
                let note = format!(" {}", cut(&origin, usize::from(inner.width / 3)));
                right_limit = put_right(buf, inner.right(), ry, &note, st(c.faint, bg), rx + 4);
            }

            if rx + 1 < right_limit {
                let msg_room = usize::from(right_limit - (rx + 1));
                let msg = cut(&one_line(&row.diagnostic.message), msg_room);
                put(buf, rx + 1, ry, &msg, st(txt_fg, bg), right_limit);
            }

            cx.hit(row_rect, HitTarget::OverlayItem(idx));
        }
    }
    y += list_h;

    if y + 1 < inner.bottom() {
        y += 1; // spacer before detail
    }
    for dline in &detail_lines {
        if y + 1 >= inner.bottom() {
            break;
        }
        put(buf, inner.x, y, &cut(dline, usize::from(inner.width)), st(c.text, c.panel_bg), inner.right());
        y += 1;
    }
    if let Some(row) = cur {
        if y + 1 < inner.bottom() {
            let mut meta = vec![row.diagnostic.severity.label().to_string(), diag_location(row)];
            let origin = diag_origin(&row.diagnostic);
            if !origin.is_empty() {
                meta.push(origin);
            }
            let meta_s = meta.join(" · ");
            put(buf, inner.x, y, &cut(&meta_s, usize::from(inner.width)), st(c.dim, c.panel_bg), inner.right());
        }
    }

    if inner.bottom() > inner.y {
        let footer = if pr.rows.is_empty() {
            "Esc close".to_string()
        } else {
            format!("{}/{} · ↑↓ move · Enter jump · Esc close", sel + 1, pr.rows.len())
        };
        let fy = inner.bottom() - 1;
        put(buf, inner.x, fy, &cut(&footer, usize::from(inner.width)), st(c.dim, c.panel_bg), inner.right());
    }
}

// ── 7. Help ─────────────────────────────────────────────────────────────────

enum HelpLine<'a> {
    Header(&'a str),
    Key(&'a str, &'a str),
    Gap,
}

fn flatten_help(sections: &[HelpSection]) -> Vec<HelpLine<'_>> {
    let mut lines = Vec::new();
    for (i, sec) in sections.iter().enumerate() {
        if i > 0 {
            lines.push(HelpLine::Gap);
        }
        lines.push(HelpLine::Header(&sec.title));
        for (k, lbl) in &sec.rows {
            lines.push(HelpLine::Key(k, lbl));
        }
    }
    lines
}

fn render_help(buf: &mut Buffer, screen: Rect, help: &HelpOverlay, cx: &mut Cx) {
    let c = cx.c;
    let w = modal_width(screen.width, 0.52, 58, 84);
    let lines = flatten_help(&help.sections);
    let visible = lines.len().min(usize::from(screen.height.saturating_sub(7)).max(3)).max(1);
    let inner_h = (visible as u16 + 2).min(screen.height.saturating_sub(2));

    let inner = modal(
        buf,
        cx,
        screen,
        w,
        inner_h,
        " Keyboard shortcuts ",
        None,
        Align::Center,
        true,
    );
    if inner.width == 0 || inner.height == 0 {
        cx.hits.viewports.overlay_list = 0;
        return;
    }

    let footer_h = u16::from(inner.height >= 2);
    let list_h = inner.height.saturating_sub(footer_h + u16::from(inner.height >= 3));
    cx.hits.viewports.overlay_list = list_h;

    let range = window(lines.len(), help.scroll, usize::from(list_h));
    let key_col = 20u16.min(inner.width / 2);

    for (vis, idx) in range.enumerate() {
        let ry = inner.y + vis as u16;
        match lines[idx] {
            HelpLine::Header(title) => {
                put(buf, inner.x, ry, &cut(title, usize::from(inner.width)), bold(st(c.accent, c.panel_bg)), inner.right());
            }
            HelpLine::Key(k, lbl) => {
                let kx = inner.x.saturating_add(1).min(inner.right());
                let kw = usize::from(key_col.saturating_sub(1));
                put(buf, kx, ry, &cut(k, kw), st(c.text, c.panel_bg), inner.x + key_col);
                let lx = inner.x.saturating_add(key_col + 1).min(inner.right());
                let lw = usize::from(inner.right().saturating_sub(lx));
                if lw > 0 {
                    put(buf, lx, ry, &cut(lbl, lw), st(c.dim, c.panel_bg), inner.right());
                }
            }
            HelpLine::Gap => {}
        }
    }

    if footer_h > 0 {
        let overflowing = lines.len() > usize::from(list_h);
        let footer = if overflowing { "↑↓ scroll · Esc close" } else { "Press Esc to close" };
        let fy = inner.bottom() - 1;
        put(buf, inner.x, fy, &cut(footer, usize::from(inner.width)), st(c.dim, c.panel_bg), inner.right());
    }
}

// ── 8. KeyPeek (bottom multi-column strip, no scrim) ────────────────────────

const KP_GAP: usize = 3;
const KP_KEY_GAP: usize = 1;
const KP_INDENT: usize = 1;
const KP_MIN_COL: usize = 24;
const KP_MIN_LABEL: usize = 8;

fn kp_block_height(sec: &HelpSection) -> usize {
    sec.rows.len() + 1
}

fn kp_column_height(col: &[&HelpSection]) -> usize {
    if col.is_empty() {
        return 0;
    }
    col.iter().map(|s| kp_block_height(s) + 1).sum::<usize>() - 1
}

fn kp_fill(sections: &[HelpSection], limit: usize) -> Vec<Vec<&HelpSection>> {
    let mut cols: Vec<Vec<&HelpSection>> = vec![Vec::new()];
    let mut used = 0usize;
    for sec in sections {
        let cur = cols.last_mut().unwrap();
        let cost = if cur.is_empty() { kp_block_height(sec) } else { kp_block_height(sec) + 1 };
        if !cur.is_empty() && used + cost > limit {
            cols.push(vec![sec]);
            used = kp_block_height(sec);
        } else {
            cur.push(sec);
            used += cost;
        }
    }
    cols
}

fn kp_pack(sections: &[HelpSection], num_cols: usize) -> Vec<Vec<&HelpSection>> {
    if sections.is_empty() {
        return Vec::new();
    }
    let mut low = sections.iter().map(kp_block_height).max().unwrap_or(1);
    let refs: Vec<&HelpSection> = sections.iter().collect();
    let mut high = kp_column_height(&refs);
    while low < high {
        let mid = (low + high) / 2;
        if kp_fill(sections, mid).len() <= num_cols {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    kp_fill(sections, low)
}

fn kp_natural_width(col: &[&HelpSection]) -> usize {
    let mut best = 0usize;
    for sec in col {
        best = best.max(display_width(&sec.title, 1));
        for (k, l) in &sec.rows {
            best = best.max(KP_INDENT + display_width(k, 1) + KP_KEY_GAP + display_width(l, 1));
        }
    }
    best + KP_GAP
}

fn render_key_peek(buf: &mut Buffer, screen: Rect, kp: &KeyPeekOverlay, cx: &mut Cx) {
    let c = cx.c;
    if screen.width < 6 || screen.height < 4 {
        return;
    }
    let inner_w = usize::from(screen.width.saturating_sub(2 + 2 * PAD)).max(1);
    let max_rows = usize::from(screen.height.saturating_sub(4)).max(1);

    let title = format!(" Keys · {} · any key closes ", scope_label(kp.scope));

    if kp.sections.is_empty() {
        let outer_h = 3u16.min(screen.height.saturating_sub(1));
        let top = screen.bottom().saturating_sub(1 + outer_h).max(screen.y);
        let outer = Rect::new(screen.x, top, screen.width, outer_h);
        rounded_box(buf, outer, c.accent, c.panel_bg, &title, st(c.text, c.panel_bg));
        cx.hit(outer, HitTarget::OverlayPanel);
        return;
    }

    let max_cols = (inner_w / KP_MIN_COL).min(kp.sections.len()).max(1);
    let mut columns = kp_pack(&kp.sections, 1);
    for cols in (2..=max_cols).rev() {
        let cand = kp_pack(&kp.sections, cols);
        let wanted: usize = cand.iter().map(|col| kp_natural_width(col)).sum();
        if wanted * 100 <= inner_w * 108 {
            columns = cand;
            break;
        }
    }
    for cols in (columns.len() + 1)..=max_cols {
        let max_h = columns.iter().map(|col| kp_column_height(col)).max().unwrap_or(0);
        if max_h <= max_rows {
            break;
        }
        columns = kp_pack(&kp.sections, cols);
    }

    let naturals: Vec<usize> = columns.iter().map(|col| kp_natural_width(col)).collect();
    let wanted: usize = naturals.iter().sum();
    let col_widths: Vec<usize> = if wanted > inner_w && wanted > 0 {
        naturals.iter().map(|&nw| (nw * inner_w / wanted).max(1)).collect()
    } else {
        let extra = inner_w.saturating_sub(wanted) / columns.len().max(1);
        naturals.iter().map(|&nw| nw + extra).collect()
    };

    let rows = columns
        .iter()
        .map(|col| kp_column_height(col))
        .max()
        .unwrap_or(1)
        .min(max_rows);

    let outer_h = (rows as u16 + 2).min(screen.height.saturating_sub(1));
    let top = screen.bottom().saturating_sub(1 + outer_h).max(screen.y);
    let outer = Rect::new(screen.x, top, screen.width, outer_h);
    rounded_box(buf, outer, c.accent, c.panel_bg, &title, st(c.text, c.panel_bg));
    cx.hit(outer, HitTarget::OverlayPanel);

    let inner = super::draw::content_rect(outer);
    let body_rows = usize::from(inner.height);
    if body_rows == 0 || inner.width == 0 {
        return;
    }

    let mut col_x = inner.x;
    for (col, cw) in columns.iter().zip(col_widths.iter().copied()) {
        if col_x >= inner.right() {
            break;
        }
        let col_right = col_x.saturating_add(cw as u16).min(inner.right());
        let mut lines: Vec<HelpLine<'_>> = Vec::new();
        for (i, sec) in col.iter().enumerate() {
            if i > 0 {
                lines.push(HelpLine::Gap);
            }
            lines.push(HelpLine::Header(&sec.title));
            for (k, l) in &sec.rows {
                lines.push(HelpLine::Key(k, l));
            }
        }

        let truncated = lines.len() > body_rows;
        if truncated {
            lines.truncate(body_rows.saturating_sub(1));
            while matches!(lines.last(), Some(HelpLine::Gap)) {
                lines.pop();
            }
        }

        let room = cw.saturating_sub(KP_GAP + KP_INDENT + KP_KEY_GAP);
        let max_k = col
            .iter()
            .flat_map(|s| s.rows.iter().map(|(k, _)| display_width(k, 1)))
            .max()
            .unwrap_or(0);
        let key_w = max_k.min(room.saturating_sub(KP_MIN_LABEL).max(1));
        let lbl_w = room.saturating_sub(key_w).max(KP_MIN_LABEL);

        for (ri, line) in lines.iter().enumerate() {
            let ry = inner.y + ri as u16;
            if ry >= inner.bottom() {
                break;
            }
            match *line {
                HelpLine::Header(t) => {
                    put(buf, col_x, ry, &cut(t, cw.saturating_sub(1)), bold(st(c.accent, c.panel_bg)), col_right);
                }
                HelpLine::Key(k, l) => {
                    let ks = format!("{}{}", " ".repeat(KP_INDENT), fit(k, key_w));
                    let nx = put(buf, col_x, ry, &ks, st(c.text, c.panel_bg), col_right);
                    let ls = format!("{}{}", " ".repeat(KP_KEY_GAP), cut(l, lbl_w));
                    put(buf, nx, ry, &ls, st(c.dim, c.panel_bg), col_right);
                }
                HelpLine::Gap => {}
            }
        }

        if truncated && body_rows > 0 {
            let ry = inner.y + (lines.len().min(body_rows - 1)) as u16;
            let more = format!(" {}", cut("… more (F1)", cw.saturating_sub(KP_GAP).max(1)));
            put(buf, col_x, ry, &more, st(c.dim, c.panel_bg), col_right);
        }

        col_x = col_right;
    }
}

// ── 9. Completion popup anchored at caret ───────────────────────────────────

fn completion_kind_glyph(kind: Option<&str>, c: &UiColors) -> (&'static str, Color) {
    let k = kind.unwrap_or("").to_ascii_lowercase();
    match k.as_str() {
        "function" | "method" | "constructor" => ("ƒ", c.accent),
        "class" | "struct" | "interface" | "enum" | "type" | "typeparameter" => ("◆", c.folder),
        "module" | "namespace" | "package" | "file" => ("▣", c.git_added),
        "variable" | "field" | "property" | "constant" | "enummember" => ("∙", c.git_modified),
        "keyword" | "operator" | "snippet" => ("▪", c.dim),
        _ => ("·", c.dim),
    }
}

fn render_completion(
    buf: &mut Buffer,
    screen: Rect,
    items: &[CompletionItem],
    selected: usize,
    cx: &mut Cx,
) {
    let c = cx.c;
    if screen.width < 8 || screen.height < 4 {
        cx.hits.viewports.overlay_list = 0;
        return;
    }

    let anchor = cx.caret.unwrap_or(Position::new(screen.x + 4, screen.y + 4));
    let sel = selected.min(items.len().saturating_sub(1));
    let current = items.get(sel);

    // Measure desired popup width.
    let max_label = items.iter().map(|it| display_width(&it.label, 1)).max().unwrap_or(14);
    let max_kind = items
        .iter()
        .filter_map(|it| it.kind.as_deref())
        .map(|k| display_width(k, 1))
        .max()
        .unwrap_or(0);
    let desired_w = (max_label + max_kind + 9).clamp(26, 56) as u16;
    let w = desired_w.min(screen.width.saturating_sub(2)).max(8);
    let inner_w = usize::from(w.saturating_sub(2)).max(1);

    let list_rows_n = items.len().clamp(1, 8).min(usize::from(screen.height.saturating_sub(4)).max(1));
    let detail_lines: Vec<String> = current
        .and_then(|it| it.detail.as_deref())
        .filter(|d| !d.trim().is_empty())
        .map(|d| {
            let mut ls = wrap_text(d, inner_w.saturating_sub(2).max(1));
            ls.truncate(2);
            ls
        })
        .unwrap_or_default();
    let has_detail = !detail_lines.is_empty() && screen.height >= (list_rows_n as u16 + detail_lines.len() as u16 + 6);
    let footer_h = u16::from(!items.is_empty());
    let detail_h = if has_detail { 1 + detail_lines.len() as u16 } else { 0 };
    let outer_h = (list_rows_n as u16 + footer_h + detail_h + 2).min(screen.height);

    // Place below caret if space permits, else flip above.
    let below_top = anchor.y.saturating_add(1);
    let below_room = screen.bottom().saturating_sub(below_top);
    let above_room = anchor.y.saturating_sub(screen.y);
    let top = if below_room >= outer_h || below_room >= above_room {
        below_top.min(screen.bottom().saturating_sub(outer_h))
    } else {
        anchor.y.saturating_sub(outer_h).max(screen.y)
    };
    let left = anchor.x.saturating_sub(2).min(screen.right().saturating_sub(w)).max(screen.x);
    let outer = Rect::new(left, top, w, outer_h);

    rounded_box(buf, outer, c.scrollbar, c.panel_bg, "", st(c.text, c.panel_bg));
    cx.hit(outer, HitTarget::OverlayPanel);

    let inner = Rect::new(outer.x + 1, outer.y + 1, outer.width.saturating_sub(2), outer.height.saturating_sub(2));
    if inner.width == 0 || inner.height == 0 {
        cx.hits.viewports.overlay_list = 0;
        return;
    }

    if items.is_empty() {
        cx.hits.viewports.overlay_list = 0;
        put(buf, inner.x, inner.y, &cut(" No suggestions", usize::from(inner.width)), st(c.dim, c.panel_bg), inner.right());
        return;
    }

    let list_h = (list_rows_n as u16).min(inner.height.saturating_sub(footer_h + detail_h).max(1));
    cx.hits.viewports.overlay_list = list_h;

    let start = follow(items.len(), 0, usize::from(list_h), sel);
    let range = window(items.len(), start, usize::from(list_h));
    let total = items.len();
    let shown = usize::from(list_h);
    let (thumb_top, thumb_len) = if total > shown && shown > 0 {
        let len = ((shown * shown) / total).max(1).min(shown);
        let max_s = total.saturating_sub(shown);
        let top_i = (start * (shown - len)).checked_div(max_s).unwrap_or(0);
        (top_i, len)
    } else {
        (0, 0)
    };

    for (vis, idx) in range.enumerate() {
        let item = &items[idx];
        let ry = inner.y + vis as u16;
        let row_rect = Rect::new(inner.x, ry, inner.width, 1);
        let active = idx == sel;
        let bg = if active {
            c.tree_selected_bg
        } else if cx.hovered(row_rect) {
            c.hover_bg
        } else {
            c.panel_bg
        };
        fill(buf, row_rect, bg);

        let bar = if active { "▌" } else { " " };
        let mut x = put(buf, inner.x, ry, bar, st(c.accent, bg), inner.right());
        let (glyph, gcol) = completion_kind_glyph(item.kind.as_deref(), &c);
        x = put(buf, x, ry, &format!("{glyph} "), st(gcol, bg), inner.right());

        // Rightmost column: mini scrollbar when list overflows.
        let mut right_limit = inner.right();
        if total > shown && right_limit > x + 1 {
            right_limit -= 1;
            let track_ch = if vis >= thumb_top && vis < thumb_top + thumb_len {
                "█"
            } else {
                "│"
            };
            put(buf, right_limit, ry, track_ch, st(c.scrollbar, bg), right_limit + 1);
        }

        if let Some(k) = item.kind.as_deref().filter(|k| !k.is_empty()) {
            if right_limit > x + 8 {
                let tag = format!(" {} ", cut(k, 12));
                right_limit = put_right(buf, right_limit, ry, &tag, st(c.faint, bg), x + 4);
            }
        }

        let lbl_room = usize::from(right_limit.saturating_sub(x));
        let fg = if active { c.text } else { c.dim };
        put(buf, x, ry, &cut(&item.label, lbl_room), st(fg, bg), right_limit);
        cx.hit(row_rect, HitTarget::OverlayItem(idx));
    }

    let mut y = inner.y + list_h;
    if footer_h > 0 && y < inner.bottom() {
        let counter = format!("{}/{} ", sel + 1, items.len());
        let cx_left = put_right(buf, inner.right(), y, &counter, st(c.faint, c.panel_bg), inner.x);
        let kind_s = current.and_then(|it| it.kind.as_deref()).unwrap_or("");
        let left_s = if !kind_s.is_empty() {
            format!(" {kind_s} · Tab accepts")
        } else {
            " Tab accepts".to_string()
        };
        let room = usize::from(cx_left.saturating_sub(inner.x));
        put(buf, inner.x, y, &cut(&left_s, room), st(c.faint, c.panel_bg), cx_left);
        y += 1;
    }

    if has_detail && y < inner.bottom() {
        let rule = "─".repeat(usize::from(inner.width));
        put(buf, inner.x, y, &rule, st(c.border, c.panel_bg), inner.right());
        y += 1;
        for line in &detail_lines {
            if y >= inner.bottom() {
                break;
            }
            put(buf, inner.x + 1, y, &cut(line, inner_w.saturating_sub(2).max(1)), st(c.text, c.panel_bg), inner.right());
            y += 1;
        }
    }
}

// ── 10. Hover popup near caret ──────────────────────────────────────────────

fn render_hover(buf: &mut Buffer, screen: Rect, title: &str, lines: &[String], cx: &mut Cx) {
    let c = cx.c;
    if screen.width < 8 || screen.height < 4 {
        return;
    }

    let max_w = modal_width(screen.width, 0.55, 32, 76);
    let longest = lines.iter().map(|l| display_width(l, 1)).max().unwrap_or(16);
    let wanted_w = ((longest + 4) as u16)
        .clamp(24.min(max_w), max_w)
        .min(screen.width.saturating_sub(2))
        .max(8);
    let inner_w = usize::from(wanted_w.saturating_sub(4)).max(1);

    let mut wrapped: Vec<String> = Vec::new();
    for raw in lines {
        for sub in raw.split('\n') {
            if sub.trim().is_empty() {
                wrapped.push(String::new());
            } else {
                wrapped.extend(wrap_text(sub.trim(), inner_w));
            }
        }
    }
    if wrapped.is_empty() {
        wrapped.push(String::new());
    }

    let max_body = usize::from(screen.height.saturating_sub(6)).clamp(1, 12);
    let body_h = wrapped.len().min(max_body);
    let shown: Vec<String> = if wrapped.len() <= body_h {
        wrapped
    } else {
        let mut kept = wrapped[..body_h.saturating_sub(1)].to_vec();
        let rest = wrapped.len() - kept.len();
        kept.push(cut(&format!("… {rest} more lines"), inner_w));
        kept
    };

    let outer_h = (shown.len() as u16 + 2).min(screen.height);
    let anchor = cx.caret.unwrap_or(Position::new(
        screen.x + screen.width.saturating_sub(wanted_w) / 2,
        screen.y + top_inset(screen.height).max(2),
    ));

    // Prefer above caret; flip below if there's more space below.
    let above_room = anchor.y.saturating_sub(screen.y);
    let below_top = anchor.y.saturating_add(1);
    let below_room = screen.bottom().saturating_sub(below_top);
    let top = if above_room >= outer_h {
        anchor.y - outer_h
    } else if below_room >= outer_h {
        below_top
    } else if above_room >= below_room {
        screen.y
    } else {
        below_top.min(screen.bottom().saturating_sub(outer_h))
    };
    let left = anchor.x.min(screen.right().saturating_sub(wanted_w)).max(screen.x);
    let outer = Rect::new(left, top, wanted_w, outer_h);

    let box_title = if title.trim().is_empty() { " docs ".to_string() } else { pad_title(title) };
    rounded_box(buf, outer, c.accent, c.panel_bg, &box_title, st(c.text, c.panel_bg));
    cx.hit(outer, HitTarget::OverlayPanel);

    for (i, line) in shown.iter().enumerate() {
        let ry = outer.y + 1 + i as u16;
        if ry >= outer.bottom().saturating_sub(1) {
            break;
        }
        put(
            buf,
            outer.x + 2,
            ry,
            &cut(line, inner_w),
            st(c.text, c.panel_bg),
            outer.right().saturating_sub(1),
        );
    }
}

// ── 11. Context menu (right-click floating popup, no dim scrim) ─────────────

fn render_context_menu(buf: &mut Buffer, screen: Rect, cm: &ContextMenuOverlay, cx: &mut Cx) {
    if screen.width < 4 || screen.height < 3 || cm.items.is_empty() {
        return;
    }
    let c = cx.c;

    // Register full-screen backdrop first so clicking outside dismisses without dimming.
    cx.hit(screen, HitTarget::OverlayBackdrop);

    let sep_count = cm
        .items
        .iter()
        .enumerate()
        .filter(|(i, it)| *i > 0 && it.separator_before)
        .count();

    let max_row_w = cm
        .items
        .iter()
        .map(|it| {
            let lw = width(&it.label);
            let sw = if it.shortcut.is_empty() { 0 } else { 2 + width(&it.shortcut) };
            lw + sw
        })
        .max()
        .unwrap_or(0);

    let max_w = screen.width.min(40);
    let min_w = 18u16.min(max_w);
    let w = (max_row_w.saturating_add(4)).clamp(min_w, max_w);
    let h = ((2 + cm.items.len() + sep_count) as u16).min(screen.height);

    // Anchor at pointer `(cm.x, cm.y)`; flip left/up when overflowing right/bottom edge.
    let x = if cm.x.saturating_add(w) > screen.right() {
        cm.x.saturating_sub(w).max(screen.x).min(screen.right().saturating_sub(w))
    } else {
        cm.x.max(screen.x)
    };
    let y = if cm.y.saturating_add(h) > screen.bottom() {
        cm.y.saturating_sub(h).max(screen.y).min(screen.bottom().saturating_sub(h))
    } else {
        cm.y.max(screen.y)
    };

    let box_rect = Rect::new(x, y, w, h);
    rounded_box(buf, box_rect, c.border, c.panel_bg, "", st(c.text, c.panel_bg));
    cx.hit(box_rect, HitTarget::OverlayPanel);

    let inner_x = box_rect.x + 1;
    let inner_w = box_rect.width.saturating_sub(2);
    let inner_right = box_rect.right().saturating_sub(1);
    let inner_bottom = box_rect.bottom().saturating_sub(1);
    if inner_w == 0 {
        return;
    }

    let mut ry = box_rect.y + 1;
    let sep_rule = "─".repeat(usize::from(inner_w));
    for (idx, item) in cm.items.iter().enumerate() {
        if ry >= inner_bottom {
            break;
        }
        if idx > 0 && item.separator_before {
            put(buf, inner_x, ry, &sep_rule, st(c.border, c.panel_bg), inner_right);
            ry += 1;
            if ry >= inner_bottom {
                break;
            }
        }

        let row_rect = Rect::new(inner_x, ry, inner_w, 1);
        let hovered = cx.hovered(row_rect);
        let highlighted = item.enabled && (hovered || idx == cm.selected);
        let bg = if highlighted {
            if idx == cm.selected { c.tree_selected_bg } else { c.hover_bg }
        } else {
            c.panel_bg
        };
        fill(buf, row_rect, bg);

        let label_fg = if !item.enabled {
            c.faint
        } else if item.danger {
            c.error
        } else {
            c.text
        };
        let sc_fg = if !item.enabled { c.faint } else { c.dim };

        let text_x = inner_x.saturating_add(1).min(inner_right);
        let mut text_right = inner_right.saturating_sub(1).max(text_x);
        if !item.shortcut.is_empty() {
            let sw = width(&item.shortcut);
            if text_right > text_x + sw + 2 {
                text_right = put_right(buf, text_right, ry, &item.shortcut, st(sc_fg, bg), text_x + 2);
                text_right = text_right.saturating_sub(1);
            }
        }
        let room = usize::from(text_right.saturating_sub(text_x));
        if room > 0 {
            let shown = cut(&item.label, room);
            put(buf, text_x, ry, &shown, st(label_fg, bg), text_right);
        }

        cx.hit(row_rect, HitTarget::OverlayItem(idx));
        ry += 1;
    }
}
