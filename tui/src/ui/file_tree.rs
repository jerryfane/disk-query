//! Explorer file tree sidebar panel (druk's `FileTree.tsx`) with VS Code-style
//! folder/file icons, right-justified `Size` / `↓Size` toggle mode, and zero-allocation
//! row painting.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::types::{FileStatus, FileTreeState, HitTarget, TreeSort, glyphs};

use super::draw::{Cx, bold, fill, follow, put, st, width, window};
use super::icons;
use super::sidebar::{draw_collapse_all, draw_scrollbar, panel_header, parse_hex, row_bg, status_color};
use super::text::{cut_cow, format_bytes_compact_buf};
use super::theme::blend;

const SYMLINK_SUFFIX: &str = " ↗";

fn status_mark_padded(s: FileStatus) -> &'static str {
    match s {
        FileStatus::Added => "A ",
        FileStatus::Modified => "M ",
        FileStatus::Deleted => "D ",
        FileStatus::Untracked => "U ",
    }
}

/// Slightly darken warm light-gold folder icons on light themes for contrast.
fn adapt_icon_color(raw: Color, is_dir: bool, cx: &Cx) -> Color {
    if cx.t.light && is_dir {
        blend(raw, cx.c.text, 0.28)
    } else {
        raw
    }
}

pub(crate) fn render(buf: &mut Buffer, area: Rect, state: &FileTreeState, focused: bool, cx: &mut Cx) {
    if area.width == 0 || area.height == 0 {
        cx.hits.viewports.sidebar_list = 0;
        return;
    }
    let c = cx.c;
    let size_mode = state.sort == TreeSort::SizeDesc;

    // Row 0: EXPLORER header + right-justified `Size` / `↓Size` button + optional `▴` collapse-all.
    let size_label = if size_mode { "↓Size" } else { "Size" };
    let size_w = width(size_label);
    let collapse_w = u16::from(state.can_collapse);
    let show_size_btn = area.width >= size_w + collapse_w + 11;
    let right_reserved = collapse_w + 1 + if show_size_btn { size_w + 1 } else { 0 };
    panel_header(buf, area, "Explorer", focused, right_reserved, cx);

    let mut right_cursor = area.right().saturating_sub(1);
    if state.can_collapse && area.width >= 3 {
        right_cursor = right_cursor.saturating_sub(1);
        draw_collapse_all(buf, right_cursor, area.y, false, cx);
        right_cursor = right_cursor.saturating_sub(1);
    }
    if show_size_btn && right_cursor >= area.x + size_w {
        let sx = right_cursor - size_w;
        let btn_rect = Rect::new(sx, area.y, size_w, 1);
        let hovered = cx.hovered(btn_rect);
        let bg = if hovered { c.hover_bg } else { c.sidebar_bg };
        let fg = if size_mode {
            c.accent
        } else if hovered {
            c.text
        } else {
            c.dim
        };
        let style = if size_mode { bold(st(fg, bg)) } else { st(fg, bg) };
        fill(buf, btn_rect, bg);
        put(buf, sx, area.y, size_label, style, btn_rect.right());
        cx.hit(btn_rect, HitTarget::TreeSortToggle);
    }

    if area.height == 1 {
        cx.hits.viewports.sidebar_list = 0;
        return;
    }

    // Row 1: Uppercased project root name (clickable -> workspace switcher).
    let root_row = Rect::new(area.x, area.y + 1, area.width, 1);
    fill(buf, root_row, c.sidebar_bg);
    let root_upper = state.root_name.to_uppercase();
    let max_root = area.width.saturating_sub(2) as usize;
    let root_label = cut_cow(&root_upper, max_root);
    let root_w = width(&root_label);
    if root_w > 0 && area.width > 1 {
        let proj_rect = Rect::new(area.x + 1, area.y + 1, root_w, 1);
        let hovered = cx.hovered(proj_rect);
        let bg = if hovered { c.hover_bg } else { c.sidebar_bg };
        let fg = if focused || hovered { c.text } else { c.dim };
        fill(buf, proj_rect, bg);
        put(buf, proj_rect.x, proj_rect.y, &root_label, bold(st(fg, bg)), proj_rect.right());
        cx.hit(proj_rect, HitTarget::ProjectName);
    }

    if area.height <= 2 {
        cx.hits.viewports.sidebar_list = 0;
        return;
    }

    // Remaining rows: windowed file tree list.
    let list_area = Rect::new(area.x, area.y + 2, area.width, area.height - 2);
    let h = usize::from(list_area.height);
    cx.hits.viewports.sidebar_list = list_area.height;

    let start = match state.cursor {
        Some(cur) if !state.rows.is_empty() => follow(state.rows.len(), state.scroll, h, cur.min(state.rows.len() - 1)),
        _ => window(state.rows.len(), state.scroll, h).start,
    };
    let end = (start + h).min(state.rows.len());
    let mut size_buf = [0u8; 16];

    for (vis, i) in (start..end).enumerate() {
        let row = &state.rows[i];
        let y = list_area.y + vis as u16;
        let row_rect = Rect::new(list_area.x, y, list_area.width, 1);
        let selected = row.selected || state.cursor == Some(i);
        let bg = row_bg(selected, focused, cx.hovered(row_rect), &c);
        fill(buf, row_rect, bg);

        let indent = (row.node.depth * 2) as u16;
        let icon = cx
            .t
            .icons
            .as_ref()
            .map(|theme| icons::icon_ref(theme, &row.node.name, row.node.is_dir, row.expanded));

        // Render VS Code open/closed folder or file icon directly (no accordion `▸`/`▾`
        // unless the user explicitly selected `iconTheme: "none"`).
        let glyph: &str = match icon {
            Some(e) => e.glyph.as_str(),
            None if row.node.is_dir => {
                if row.expanded { glyphs::DIR_OPEN } else { glyphs::DIR_CLOSED }
            }
            None => " ",
        };
        let glyph_color = if row.cut {
            c.faint
        } else {
            icon.and_then(|e| e.color.as_deref())
                .and_then(parse_hex)
                .map(|col| adapt_icon_color(col, row.node.is_dir, cx))
                .unwrap_or(if row.node.is_dir { c.dim } else { c.faint })
        };
        let name_color = if row.cut {
            c.faint
        } else if !size_mode {
            if let Some(s) = row.status {
                status_color(s, &c)
            } else if row.ignored {
                c.dim
            } else if row.node.is_dir {
                c.folder
            } else {
                c.text
            }
        } else if row.ignored {
            c.dim
        } else if row.node.is_dir {
            c.folder
        } else {
            c.text
        };

        let patched_icons = cx.t.icons.as_ref().is_some_and(|t| t.patched_font);
        // Unified left margin: depth-0 icons start at `area.x + 1` (aligned with `Files`,
        // `EXPLORER`, and repo title).
        let gx = list_area.x.saturating_add(indent + 1);
        let sym_cols: u16 = if row.node.symlink { 2 } else { 0 };
        // Leave 1 clean space before the sidebar divider even when no badge is shown.
        let mut content_right = list_area.right().saturating_sub(1);

        // Unified right margin (`area.right() - 2`, leaving 1 clean space before divider):
        // in Size Mode (`TreeSort::SizeDesc`) show compact disk size IN PLACE OF git marks;
        // in Name Mode show git mark (`M`/`A`/`U`/`D`) and NO disk sizes.
        if size_mode {
            let (sz_str, sz_fg) = match row.node.size_bytes {
                Some(b) => (
                    format_bytes_compact_buf(b, &mut size_buf),
                    if row.node.is_dir { c.accent } else { c.dim },
                ),
                None => ("—", c.faint),
            };
            let sw = width(sz_str);
            if list_area.right() > gx.saturating_add(sw + 6) {
                let sz_x = list_area.right() - sw - 1;
                put(buf, sz_x, y, sz_str, st(sz_fg, bg), list_area.right());
                content_right = sz_x.saturating_sub(1);
            }
        } else if let Some(mark) = row.status {
            if list_area.width >= 2 {
                let mx = list_area.right() - 2;
                put(buf, mx, y, status_mark_padded(mark), st(status_color(mark, &c), bg), list_area.right());
                // Always leave at least 1 space cell between filename and git mark.
                content_right = mx.saturating_sub(1);
            }
        }

        // Draw icon + spacing + name: 1-cell icon + 1 space (`gx + 2`), keeping 1 space after
        // wider 2-cell fallback glyphs too.
        if gx < content_right {
            let after_glyph = put(buf, gx, y, glyph, st(glyph_color, bg), content_right);
            let name_x = if patched_icons {
                gx.saturating_add(2).max(after_glyph.saturating_add(1))
            } else {
                after_glyph.saturating_add(1)
            };
            let name_room = content_right.saturating_sub(name_x).saturating_sub(sym_cols) as usize;
            if name_room > 0 {
                let short_name = cut_cow(&row.node.name, name_room);
                let after_name = put(buf, name_x, y, &short_name, st(name_color, bg), content_right);
                if row.node.symlink && after_name + 2 <= content_right {
                    put(buf, after_name, y, SYMLINK_SUFFIX, st(c.dim, bg), content_right);
                }
            }
        }

        cx.hit(row_rect, HitTarget::SidebarRow(i));
    }

    draw_scrollbar(buf, list_area, state.rows.len(), start, &c);
}
