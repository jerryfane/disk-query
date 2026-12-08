//! Breadcrumbs row (druk's `Breadcrumbs.tsx`): `[server › ]src › hooks   ·   symbolA › symbolB`.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::types::{BreadcrumbsState, glyphs};

use super::draw::{Cx, bold, fill, put, st};
use super::text::{cut_cow, display_width};

pub(crate) fn render(buf: &mut Buffer, area: Rect, state: &BreadcrumbsState, cx: &mut Cx) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let c = cx.c;
    fill(buf, area, c.bg);

    let mut x = area.x + 1;
    let right = area.right();
    if x >= right {
        return;
    }

    // Prefix remote server label (`<server> › `) when active.
    if let Some(srv) = state.server_label.as_deref().filter(|s| !s.is_empty()) {
        let srv_cap = usize::from(right.saturating_sub(x)).min(20);
        let srv_s = cut_cow(srv, srv_cap);
        x = put(buf, x, area.y, &srv_s, bold(st(c.accent, c.bg)), right);
        if (!state.folders.is_empty() || !state.symbols.is_empty()) && x < right {
            x = put(buf, x, area.y, glyphs::CRUMB, st(c.faint, c.bg), right);
        }
    }

    let room = usize::from(right.saturating_sub(x).saturating_sub(1));
    if room == 0 {
        return;
    }
    let file_full = state.folders.join(glyphs::CRUMB);
    let syms_full = state.symbols.join(glyphs::CRUMB);
    let gap_w = display_width(glyphs::CRUMB_GAP, 1);

    let syms = cut_cow(&syms_full, room.saturating_sub(gap_w + 8));
    let file_room = if syms.is_empty() {
        room
    } else {
        room.saturating_sub(gap_w + display_width(&syms, 1)).max(8)
    };
    let file = cut_cow(&file_full, file_room);

    if !file.is_empty() {
        x = put(buf, x, area.y, &file, st(c.dim, c.bg), right);
    }
    if !syms.is_empty() {
        if !file.is_empty() {
            x = put(buf, x, area.y, glyphs::CRUMB_GAP, st(c.faint, c.bg), right);
        }
        put(buf, x, area.y, &syms, st(c.dim, c.bg), right);
    }
}
