//! Sidebar container: top tab strip (`Files Git Servers Ext`) + active panel body,
//! plus shared panel helpers (`panel_header`, `row_bg`, `status_color`, `parse_hex`).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::types::{FileStatus, HitTarget, SidebarBody, SidebarState, SidebarView, UiColors, glyphs};

use super::draw::{Cx, bold, fill, put, st, width};
use super::text::cut;
use super::{extensions_panel, file_tree, git_panel, servers_panel};

pub(crate) fn render(buf: &mut Buffer, area: Rect, state: &SidebarState, cx: &mut Cx) {
    cx.hits.viewports.sidebar_rect = area;
    if area.width == 0 || area.height == 0 {
        return;
    }
    let tabs_row = Rect::new(area.x, area.y, area.width, 1);
    render_tabs(buf, tabs_row, state, cx);
    if area.height <= 1 {
        return;
    }
    let body = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    fill(buf, body, cx.c.sidebar_bg);
    match &state.body {
        SidebarBody::Files(f) => file_tree::render(buf, body, f, state.focused, cx),
        SidebarBody::Git(g) => git_panel::render(buf, body, g, state.focused, cx),
        SidebarBody::Extensions(e) => extensions_panel::render(buf, body, e, state.focused, cx),
        SidebarBody::Servers { items, selected, scroll, focused } => {
            servers_panel::render(buf, body, items, *selected, *scroll, state.focused || *focused, cx);
        }
    }
}

fn render_tabs(buf: &mut Buffer, area: Rect, state: &SidebarState, cx: &mut Cx) {
    let c = cx.c;
    fill(buf, area, c.bar_bg);

    let names: [&str; 4] = SidebarView::ALL.map(SidebarView::label);
    let shorts: [&str; 4] = SidebarView::ALL.map(SidebarView::short);
    let strip_width = |labels: &[&str], pad: u16, gap: u16| -> u16 {
        let count = labels.len() as u16;
        let tabs: u16 = labels.iter().map(|l| width(l) + 2 * pad).sum();
        let lead: u16 = if pad > 0 { 0 } else { 1 };
        lead + tabs + gap * count.saturating_sub(1)
    };
    let (long, pad, gap) = if strip_width(&names, 1, 1) <= area.width {
        (true, 1u16, 1u16)
    } else if strip_width(&names, 1, 0) <= area.width {
        (true, 1, 0)
    } else if strip_width(&names, 0, 1) <= area.width {
        (true, 0, 1)
    } else if strip_width(&shorts, 1, 1) <= area.width {
        (false, 1, 1)
    } else {
        (false, 0, 1)
    };

    // Unified left margin (`area.x + 1`): start pill at `area.x` when padded (`" Files "`)
    // so the text starts at `area.x + 1` (or start directly at `area.x + 1` when unpadded).
    let mut x = area.x.saturating_add(if pad > 0 { 0 } else { 1 });
    for (idx, view) in SidebarView::ALL.iter().copied().enumerate() {
        if x >= area.right() {
            break;
        }
        let label = if long { names[idx] } else { shorts[idx] };
        let w = (width(label) + 2 * pad).min(area.right() - x);
        let tab_rect = Rect::new(x, area.y, w, 1);
        let active = state.view == view;
        let hovered = cx.hovered(tab_rect);
        let bg = if active {
            if state.focused { c.status_bg } else { c.tree_selected_bg }
        } else if hovered {
            c.hover_bg
        } else {
            c.bar_bg
        };
        let fg = if active {
            if state.focused { c.status_fg } else { c.text }
        } else {
            c.inactive_tab_fg
        };
        fill(buf, tab_rect, bg);
        let mut style = st(fg, bg);
        if active {
            style = bold(style);
        }
        put(buf, x + pad, area.y, label, style, tab_rect.right());
        cx.hit(tab_rect, HitTarget::SidebarTab(view));
        x = tab_rect.right().saturating_add(gap);
    }
}

/// Shared panel header (`EXPLORER`, `SOURCE CONTROL`, `FLEET`, `EXTENSIONS`):
/// 1 row in `sidebar_bg`, left-padded by 1 (`area.x + 1`), uppercased title in `dim` (focused) or `faint`.
/// `right_reserved` reserves columns on the right for caller-drawn buttons/headlines.
pub(crate) fn panel_header(buf: &mut Buffer, area: Rect, title: &str, focused: bool, right_reserved: u16, cx: &Cx) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let c = cx.c;
    let row = Rect::new(area.x, area.y, area.width, 1);
    fill(buf, row, c.sidebar_bg);
    let max_title = area.width.saturating_sub(2 + right_reserved) as usize;
    if max_title > 0 {
        let fg = if focused { c.dim } else { c.faint };
        let text = cut(&title.to_uppercase(), max_title);
        put(buf, area.x + 1, area.y, &text, st(fg, c.sidebar_bg), area.right().saturating_sub(right_reserved));
    }
}

/// Draw the `▴` collapse-all button at `(x, y)` (width 1, or 2 with trailing space if `gap`).
pub(crate) fn draw_collapse_all(buf: &mut Buffer, x: u16, y: u16, gap: bool, cx: &mut Cx) {
    let w = if gap { 2 } else { 1 };
    let rect = Rect::new(x, y, w, 1);
    let hovered = cx.hovered(rect);
    let bg = if hovered { cx.c.hover_bg } else { cx.c.sidebar_bg };
    let fg = if hovered { cx.c.text } else { cx.c.dim };
    fill(buf, rect, bg);
    put(buf, x, y, if gap { "▴ " } else { glyphs::COLLAPSE_ALL }, st(fg, bg), rect.right());
    cx.hit(rect, HitTarget::CollapseAll);
}

/// Row background matching druk's `rowBg`: selected+focused → `tree_selected_bg`,
/// selected+unfocused → `tree_focus_bg`, hovered → `hover_bg`, else `sidebar_bg`.
pub(crate) fn row_bg(selected: bool, focused: bool, hovered: bool, c: &UiColors) -> Color {
    if selected {
        if focused { c.tree_selected_bg } else { c.tree_focus_bg }
    } else if hovered {
        c.hover_bg
    } else {
        c.sidebar_bg
    }
}

/// Git file status colour: Added/Untracked → `git_added`, Deleted → `git_deleted`, Modified → `git_modified`.
pub(crate) fn status_color(status: FileStatus, c: &UiColors) -> Color {
    match status {
        FileStatus::Added | FileStatus::Untracked => c.git_added,
        FileStatus::Deleted => c.git_deleted,
        FileStatus::Modified => c.git_modified,
    }
}

/// Parse `#rrggbb` colour strings from `IconEntry::color`.
pub(crate) fn parse_hex(s: &str) -> Option<Color> {
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color::Rgb(r, g, b))
}

/// Subtle scrollbar thumb on the rightmost column when a sidebar list overflows.
pub(crate) fn draw_scrollbar(buf: &mut Buffer, area: Rect, total: usize, scroll: usize, c: &UiColors) {
    let h = usize::from(area.height);
    if area.width == 0 || h == 0 || total <= h {
        return;
    }
    let thumb_h = ((h * h) / total).max(1).min(h);
    let max_scroll = total - h;
    let thumb_y = (scroll.min(max_scroll) * (h - thumb_h)).checked_div(max_scroll).unwrap_or(0);
    let x = area.right() - 1;
    for dy in thumb_y..thumb_y + thumb_h {
        let y = area.y + dy as u16;
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_symbol(glyphs::SCROLL_THUMB);
            cell.set_fg(c.scrollbar);
        }
    }
}
