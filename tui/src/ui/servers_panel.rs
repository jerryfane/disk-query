//! Servers (`FLEET`) sidebar panel modeled after `file-explorer`'s FLEET layout:
//! 2-line primary host cards with per-host identity bars and clickable `▾ N`/`▸ N`
//! container chevrons, 1-line nested Proxmox LXC container rows (`│ • name   id`),
//! and collapsible `SSH CONFIG (N)` section.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::types::{HitTarget, ServerPanelItem, ServerRow, ServerStatus, UiColors, glyphs};

use super::draw::{Cx, bold, fill, put, put_right, st, width};
use super::sidebar::{draw_scrollbar, panel_header, row_bg};
use super::text::cut_cow;

fn host_accent(row: &ServerRow, c: &UiColors) -> Color {
    match row.id.to_ascii_lowercase().as_str() {
        "local" => Color::Rgb(0x4f, 0x8e, 0xf7),
        "basement" => Color::Rgb(0x3f, 0xb9, 0x6f),
        "pv1" => Color::Rgb(0xd9, 0xa1, 0x3b),
        "legion" => Color::Rgb(0xb4, 0x8e, 0xf7),
        "bork" => Color::Rgb(0xe0, 0x77, 0x5d),
        _ => match row.label.to_ascii_lowercase().as_str() {
            "this mac" | "local" => Color::Rgb(0x4f, 0x8e, 0xf7),
            "basement" => Color::Rgb(0x3f, 0xb9, 0x6f),
            "pv1" => Color::Rgb(0xd9, 0xa1, 0x3b),
            "legion" => Color::Rgb(0xb4, 0x8e, 0xf7),
            "bork" => Color::Rgb(0xe0, 0x77, 0x5d),
            _ => c.accent,
        },
    }
}

fn host_status_dot(status: &ServerStatus, c: &UiColors) -> (&'static str, Color) {
    match status {
        ServerStatus::Connected | ServerStatus::Local => (glyphs::ERROR, c.git_added),
        ServerStatus::Connecting => (glyphs::SPINNER[0], c.dirty),
        ServerStatus::Error(_) => (glyphs::ERROR, c.error),
        ServerStatus::Idle => (glyphs::ERROR, c.faint),
    }
}

fn item_height(item: &ServerPanelItem, avail_h: u16) -> u16 {
    match item {
        ServerPanelItem::Host(_) => if avail_h >= 2 { 2 } else { 1 },
        ServerPanelItem::Container { .. } | ServerPanelItem::Section { .. } => 1,
    }
}

pub(crate) fn render(
    buf: &mut Buffer,
    area: Rect,
    items: &[ServerPanelItem],
    selected: usize,
    scroll: usize,
    focused: bool,
    cx: &mut Cx,
) {
    if area.width == 0 || area.height == 0 {
        cx.hits.viewports.sidebar_list = 0;
        return;
    }
    let c = cx.c;

    // Row 0: clean `FLEET` section header.
    panel_header(buf, area, "Fleet", focused, 1, cx);

    if area.height == 1 {
        cx.hits.viewports.sidebar_list = 0;
        return;
    }

    let footer_h: u16 = if area.height >= 3 { 1 } else { 0 };
    let list_area = Rect::new(area.x, area.y + 1, area.width, area.height - 1 - footer_h);
    let max_h = list_area.height;

    if items.is_empty() {
        cx.hits.viewports.sidebar_list = max_h;
        let msg = cut_cow("no servers", usize::from(list_area.width.saturating_sub(2)));
        put(buf, list_area.x.saturating_add(1).min(list_area.right()), list_area.y, &msg, st(c.faint, c.sidebar_bg), list_area.right());
    } else {
        let cur = selected.min(items.len() - 1);
        let mut start = scroll.min(cur);

        // Keep `cur` inside `list_area.height` with a single linear backwards pass.
        if start < cur {
            let mut used = item_height(&items[cur], max_h);
            let mut best = cur;
            while best > start {
                let prev_h = item_height(&items[best - 1], max_h);
                if used.saturating_add(prev_h) > max_h {
                    break;
                }
                used += prev_h;
                best -= 1;
            }
            start = best;
        }

        let mut y = list_area.y;
        let mut drawn_items = 0u16;

        for (idx, item) in items.iter().enumerate().skip(start) {
            let rem = list_area.bottom().saturating_sub(y);
            if rem == 0 {
                break;
            }
            let h = item_height(item, max_h).min(rem);
            let is_selected = idx == cur;

            match item {
                ServerPanelItem::Host(row) => {
                    let card_rect = Rect::new(list_area.x, y, list_area.width, h);
                    let hovered = cx.hovered(card_rect);
                    let bg = if is_selected {
                        row_bg(true, focused, false, &c)
                    } else if row.active {
                        c.tree_focus_bg
                    } else if hovered {
                        c.hover_bg
                    } else {
                        c.sidebar_bg
                    };
                    fill(buf, card_rect, bg);

                    let accent = host_accent(row, &c);
                    let bar = if row.active { glyphs::ACTIVE_TAB } else { " " };
                    let mut x = put(buf, list_area.x, y, bar, st(accent, bg), list_area.right());

                    let (dot, dot_col) = host_status_dot(&row.status, &c);
                    x = put(buf, x, y, dot, st(dot_col, bg), list_area.right());
                    x = put(buf, x, y, " ", st(c.text, bg), list_area.right());

                    let mut rx = list_area.right().saturating_sub(1).max(x);
                    let mut toggle_rect: Option<Rect> = None;
                    if !row.containers.is_empty() {
                        let chev = if row.containers_expanded { glyphs::DIR_OPEN } else { glyphs::DIR_CLOSED };
                        let badge = format!("{chev} {}", row.containers.len());
                        let bw = width(&badge);
                        if rx > x + bw + 2 {
                            let bx = rx - bw;
                            let trect = Rect::new(bx, y, bw, 1);
                            let thov = cx.hovered(trect);
                            let tbg = if thov { c.hover_bg } else { bg };
                            let tfg = if thov { c.text } else { c.faint };
                            fill(buf, trect, tbg);
                            put(buf, bx, y, &badge, st(tfg, tbg), rx);
                            toggle_rect = Some(trect);
                            rx = bx.saturating_sub(1);
                        }
                    }

                    let label_room = usize::from(rx.saturating_sub(x));
                    if label_room > 0 {
                        let lbl = cut_cow(&row.label, label_room);
                        let lstyle = if row.active || is_selected {
                            bold(st(c.text, bg))
                        } else {
                            st(c.dim, bg)
                        };
                        put(buf, x, y, &lbl, lstyle, rx);
                    }

                    // Line 2: left active bar + indented capacity / connecting / error detail.
                    if h >= 2 {
                        let y2 = y + 1;
                        if row.active {
                            put(buf, list_area.x, y2, glyphs::ACTIVE_TAB, st(accent, bg), list_area.right());
                        }
                        let x2 = list_area.x.saturating_add(3).min(list_area.right());
                        let r2 = list_area.right().saturating_sub(1).max(x2);
                        let room2 = usize::from(r2.saturating_sub(x2));
                        if room2 > 0 {
                            let (detail, dfg): (&str, Color) = match &row.status {
                                ServerStatus::Connecting => ("connecting…", c.dirty),
                                ServerStatus::Error(err) if !err.is_empty() => (err.as_str(), c.error),
                                _ => match row.disk_summary.as_deref().filter(|s| !s.is_empty()) {
                                    Some(summary) => (summary, c.faint),
                                    None => (row.root.as_str(), c.faint),
                                },
                            };
                            let shown = cut_cow(detail, room2);
                            put(buf, x2, y2, &shown, st(dfg, bg), r2);
                        }
                    }

                    // Register card hit first, then chevron toggle on top so topmost wins.
                    cx.hit(card_rect, HitTarget::ServerRow(idx));
                    if let Some(tr) = toggle_rect {
                        cx.hit(tr, HitTarget::ServerToggleExpand(idx));
                    }
                }
                ServerPanelItem::Container { container, active, .. } => {
                    let row_rect = Rect::new(list_area.x, y, list_area.width, 1);
                    let hovered = cx.hovered(row_rect);
                    let bg = if is_selected {
                        row_bg(true, focused, false, &c)
                    } else if *active {
                        c.tree_focus_bg
                    } else if hovered {
                        c.hover_bg
                    } else {
                        c.sidebar_bg
                    };
                    fill(buf, row_rect, bg);

                    let mut x = list_area.x.saturating_add(1).min(list_area.right());
                    x = put(buf, x, y, "│ ", st(c.border, bg), list_area.right());
                    let dot_col = if container.running() { c.git_added } else { c.faint };
                    x = put(buf, x, y, "• ", st(dot_col, bg), list_area.right());

                    let id_s = format!("{}", container.id);
                    let id_w = width(&id_s);
                    let mut rx = list_area.right().saturating_sub(1).max(x);
                    if rx > x + id_w + 2 {
                        rx = put_right(buf, rx, y, &id_s, st(c.faint, bg), x + 2);
                        rx = rx.saturating_sub(1);
                    }

                    let name_room = usize::from(rx.saturating_sub(x));
                    if name_room > 0 {
                        let name = cut_cow(&container.name, name_room);
                        let nstyle = if *active {
                            bold(st(c.accent, bg))
                        } else if is_selected {
                            bold(st(c.text, bg))
                        } else {
                            st(c.text, bg)
                        };
                        put(buf, x, y, &name, nstyle, rx);
                    }

                    cx.hit(row_rect, HitTarget::ServerRow(idx));
                }
                ServerPanelItem::Section { label, count, collapsed } => {
                    let row_rect = Rect::new(list_area.x, y, list_area.width, 1);
                    let bg = row_bg(is_selected, focused, cx.hovered(row_rect), &c);
                    fill(buf, row_rect, bg);

                    let chev = if *collapsed { glyphs::DIR_CLOSED } else { glyphs::DIR_OPEN };
                    let heading = format!("{chev} {} ({count})", label.to_uppercase());
                    let sx = list_area.x.saturating_add(1).min(list_area.right());
                    let room = usize::from(list_area.right().saturating_sub(sx + 1));
                    let shown = cut_cow(&heading, room);
                    let sstyle = if is_selected { bold(st(c.text, bg)) } else { st(c.dim, bg) };
                    put(buf, sx, y, &shown, sstyle, list_area.right());

                    cx.hit(row_rect, HitTarget::ServerRow(idx));
                }
            }

            y = y.saturating_add(h);
            drawn_items += 1;
        }

        cx.hits.viewports.sidebar_list = drawn_items.max(1);
        draw_scrollbar(buf, list_area, items.len(), start, &c);
    }

    if footer_h > 0 {
        let fy = area.bottom() - 1;
        let frect = Rect::new(area.x, fy, area.width, 1);
        fill(buf, frect, c.sidebar_bg);
        let room = usize::from(area.width.saturating_sub(2));
        let raw = if room >= 33 {
            "Enter open · →/← fold · r refresh"
        } else if room >= 25 {
            "Enter open · →/← fold · r"
        } else {
            "Enter · →/← · r"
        };
        let hint = cut_cow(raw, room);
        put(buf, area.x.saturating_add(1).min(area.right()), fy, &hint, st(c.faint, c.sidebar_bg), area.right().saturating_sub(1));
    }
}
