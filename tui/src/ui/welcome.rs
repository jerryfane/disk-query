//! Welcome screen shown when no tabs/pages are open (druk's `Welcome.tsx`).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::types::WelcomeState;

use super::draw::{Cx, bold, fill, put, st, width};
use super::text::{cut, display_width};

const CHROME_ROWS: u16 = 8;

pub(crate) fn render(buf: &mut Buffer, area: Rect, state: &WelcomeState, cx: &mut Cx) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let c = cx.c;
    fill(buf, area, c.bg);

    let title = format!("dq-tui v{}", state.version);
    let subtitle = match &state.branch {
        Some(branch) => format!("{} · {branch}", state.root_name),
        None => state.root_name.clone(),
    };

    let screen_room = usize::from(cx.hits.viewports.screen.height.saturating_sub(CHROME_ROWS));
    let pane_room = usize::from(area.height.saturating_sub(3));
    let key_limit = screen_room.min(pane_room);

    let key_col = state.keys.iter().map(|(k, _)| display_width(k, 1)).max().unwrap_or(0);
    let shown_keys: Vec<(String, &str)> = state
        .keys
        .iter()
        .take(key_limit)
        .map(|(k, label)| {
            let pad = key_col.saturating_sub(display_width(k, 1));
            (format!("{k}{}", " ".repeat(pad)), label.as_str())
        })
        .collect();

    let block_h = (2 + if shown_keys.is_empty() { 0 } else { 1 + shown_keys.len() }) as u16;
    let block_h = block_h.min(area.height);

    let max_key_row = shown_keys
        .iter()
        .map(|(k, l)| width(k) + 2 + width(l))
        .max()
        .unwrap_or(0);
    let block_w = width(&title).max(width(&subtitle)).max(max_key_row).min(area.width);

    let x = area.x + (area.width - block_w) / 2;
    let mut y = area.y + (area.height - block_h) / 2;
    let max_x = area.right();

    // Line 0: bold accent title.
    if y < area.bottom() {
        let t = cut(&title, usize::from(area.width));
        put(buf, x, y, &t, bold(st(c.accent, c.bg)), max_x);
        y += 1;
    }
    // Line 1: dim root · branch.
    if y < area.bottom() {
        let sub = cut(&subtitle, usize::from(area.width));
        put(buf, x, y, &sub, st(c.dim, c.bg), max_x);
        y += 1;
    }
    // Blank line + aligned key hints.
    if !shown_keys.is_empty() && y < area.bottom() {
        y += 1;
        for (k, label) in &shown_keys {
            if y >= area.bottom() {
                break;
            }
            let after_k = put(buf, x, y, &format!("{k}  "), st(c.dim, c.bg), max_x);
            if after_k < max_x {
                let short_l = cut(label, usize::from(max_x - after_k));
                put(buf, after_k, y, &short_l, st(c.faint, c.bg), max_x);
            }
            y += 1;
        }
    }
}
