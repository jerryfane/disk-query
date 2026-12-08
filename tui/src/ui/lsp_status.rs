//! Language server status page (server list, state indicators, filetypes, command, log tail).
//!
//! Ported from druk's `LspStatusView.tsx`.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::types::{HitTarget, LspStatusState, UiColors};

use super::draw::{Cx, fill, follow, page_bar, put, st, width, window};

fn state_visual(state: &str, c: &UiColors) -> (&'static str, Color) {
    match state.to_ascii_lowercase().as_str() {
        "running" | "ready" => ("●", c.git_added),
        "starting" => ("◌", c.dirty),
        "crashed" | "failed" | "error" => ("✗", c.error),
        _ => ("○", c.dim),
    }
}

pub(crate) fn render(buf: &mut Buffer, area: Rect, s: &LspStatusState, cx: &mut Cx) {
    let c = cx.c;
    fill(buf, area, c.solid_bg);
    if area.width == 0 || area.height == 0 {
        cx.hits.viewports.page_list = 0;
        return;
    }

    let full_hints = " ↑↓ server · PgUp/PgDn log · r restart · d remove · Esc close ";
    let hints = if width(full_hints) + 18 <= area.width { full_hints } else { " Esc close " };
    page_bar(buf, area, " Language servers", hints, &c);

    let body = Rect::new(area.x, area.y + 1, area.width, area.height.saturating_sub(1));
    if body.height == 0 {
        cx.hits.viewports.page_list = 0;
        return;
    }

    if s.servers.is_empty() {
        cx.hits.viewports.page_list = body.height;
        let y = if body.height > 1 { body.y + 1 } else { body.y };
        let x = body.x.saturating_add(2).min(body.right());
        put(
            buf,
            x,
            y,
            "No language servers yet — one starts when a file of its language opens.",
            st(c.dim, c.solid_bg),
            body.right(),
        );
        return;
    }

    let top_pad: u16 = if body.height >= 4 { 1 } else { 0 };
    let avail = body.height.saturating_sub(top_pad);
    let max_servers = if body.height >= 8 { (body.height / 2).max(3) } else { avail };
    let server_h = (s.servers.len() as u16).min(max_servers).min(avail).max(1);
    cx.hits.viewports.page_list = server_h;

    let len = s.servers.len();
    let cur = s.cursor.min(len - 1);
    let start = follow(len, s.scroll, usize::from(server_h), cur);
    let range = window(len, start, usize::from(server_h));
    let right = body.right();

    for (vis, idx) in range.enumerate() {
        let y = body.y + top_pad + vis as u16;
        let row_rect = Rect::new(body.x, y, body.width, 1);
        let server = &s.servers[idx];
        let selected = idx == cur;
        let bg = if selected {
            c.tree_selected_bg
        } else if cx.hovered(row_rect) {
            c.hover_bg
        } else {
            c.solid_bg
        };
        fill(buf, row_rect, bg);
        cx.hit(row_rect, HitTarget::PageRow(idx));

        let (glyph, state_fg) = state_visual(&server.state, &c);
        let arrow = if selected { "▸" } else { " " };
        let prefix = format!(" {arrow} {glyph} ");
        let mut x = put(buf, body.x, y, &prefix, st(state_fg, bg), right);

        let label = if server.name.is_empty() { &server.id } else { &server.name };
        x = put(buf, x, y, label, st(c.text, bg), right);
        x = put(buf, x, y, " · ", st(c.faint, bg), right);
        x = put(buf, x, y, &server.state, st(state_fg, bg), right);

        if !server.filetypes.is_empty() {
            let fts = format!(" · {}", server.filetypes.join(", "));
            x = put(buf, x, y, &fts, st(c.dim, bg), right);
        }
        if !server.command.is_empty() {
            let cmd = format!(" · {}", server.command);
            put(buf, x, y, &cmd, st(c.faint, bg), right);
        }
    }

    // Log tail for the selected server below a 1-row gap.
    let log_start_y = body.y + top_pad + server_h + 1;
    if log_start_y >= body.bottom() {
        return;
    }
    let log_h = usize::from(body.bottom() - log_start_y);
    let log_x = body.x.saturating_add(1).min(right);
    let selected_server = &s.servers[cur];

    if selected_server.log.is_empty() {
        put(buf, log_x, log_start_y, " No log output yet.", st(c.faint, c.solid_bg), right);
        return;
    }

    let tail_start = selected_server.log.len().saturating_sub(log_h);
    for (vis, line) in selected_server.log[tail_start..].iter().enumerate() {
        let y = log_start_y + vis as u16;
        if y >= body.bottom() {
            break;
        }
        put(buf, log_x, y, line, st(c.dim, c.solid_bg), right);
    }
}
