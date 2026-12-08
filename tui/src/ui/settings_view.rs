//! Settings page (User/Project scope switcher, sections, typed value controls, description, config path).
//!
//! Ported from druk's `SettingsView.tsx`.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::types::{ConfigScope, HitTarget, SettingKind, SettingRow, SettingsPageState, UiColors};

use super::draw::{Cx, bold, fill, follow, put, put_right, st, width, window};
use super::text::{cut, cut_left};

fn draw_bar(buf: &mut Buffer, area: Rect, s: &SettingsPageState, cx: &mut Cx) {
    let c = cx.c;
    let bar_bg = c.solid_bar_bg;
    let bar = Rect::new(area.x, area.y, area.width, 1);
    fill(buf, bar, bar_bg);

    let y = bar.y;
    let right = bar.right();
    let x = put(buf, bar.x, y, " Settings — ", st(c.text, bar_bg), right);

    // Clickable User / Project scope switcher.
    let scope_start = x;
    let user_style = if s.scope == ConfigScope::User {
        bold(st(c.accent, bar_bg))
    } else {
        st(c.dim, bar_bg)
    };
    let proj_style = if s.scope == ConfigScope::Project {
        bold(st(c.accent, bar_bg))
    } else {
        st(c.dim, bar_bg)
    };
    let x = put(buf, x, y, "User", user_style, right);
    let x = put(buf, x, y, " / ", st(c.faint, bar_bg), right);
    let scope_end = put(buf, x, y, "Project", proj_style, right);
    if scope_end > scope_start {
        cx.hit(Rect::new(scope_start, y, scope_end - scope_start, 1), HitTarget::SettingsScope);
    }

    let selected_overridden = s.rows.get(s.cursor).is_some_and(|r| !r.section && r.overridden);
    let reset = if selected_overridden { " · Bksp reset" } else { "" };
    let full = format!(" ↑↓ move · ←→ change · Tab scope{reset} · Esc close ");
    let short = " ↑↓ · ←→ · Tab · Esc ";
    let used = scope_end.saturating_sub(bar.x) + 2;
    let hints = if width(&full) + used <= bar.width {
        full.as_str()
    } else if width(short) + used <= bar.width {
        short
    } else {
        ""
    };
    if !hints.is_empty() {
        put_right(buf, right, y, hints, st(c.dim, bar_bg), scope_end.saturating_add(1).min(right));
    }
}

/// Draw the right-aligned value control + optional overridden marker; returns start x of value column.
#[allow(clippy::too_many_arguments)]
fn draw_value(
    buf: &mut Buffer,
    right: u16,
    min_x: u16,
    y: u16,
    row: &SettingRow,
    active: bool,
    bg: ratatui::style::Color,
    value_room: usize,
    c: &UiColors,
) -> u16 {
    let val_fg = if active { c.accent } else { c.text };
    let mut rx = put_right(buf, right, y, " ", st(bg, bg), min_x);
    let val = cut(&row.value, value_room);

    match row.kind {
        SettingKind::Toggle => {
            let is_on = matches!(row.value.to_ascii_lowercase().as_str(), "on" | "true" | "yes" | "1");
            let (dot, dot_fg) = if is_on { ("● ", c.git_added) } else { ("○ ", c.faint) };
            rx = put_right(buf, rx, y, &val, st(val_fg, bg), min_x);
            rx = put_right(buf, rx, y, dot, st(dot_fg, bg), min_x);
        }
        SettingKind::Cycle => {
            rx = put_right(buf, rx, y, " ›", st(c.dim, bg), min_x);
            rx = put_right(buf, rx, y, &val, st(val_fg, bg), min_x);
            rx = put_right(buf, rx, y, "‹ ", st(c.dim, bg), min_x);
        }
        SettingKind::Pick => {
            rx = put_right(buf, rx, y, " ▾", st(c.dim, bg), min_x);
            rx = put_right(buf, rx, y, &val, st(val_fg, bg), min_x);
        }
        SettingKind::Number | SettingKind::Text => {
            rx = put_right(buf, rx, y, &val, st(val_fg, bg), min_x);
        }
    }

    if row.overridden {
        rx = put_right(buf, rx, y, "◆ ", st(c.accent, bg), min_x);
    }
    rx
}

pub(crate) fn render(buf: &mut Buffer, area: Rect, s: &SettingsPageState, cx: &mut Cx) {
    let c = cx.c;
    fill(buf, area, c.solid_bg);
    if area.width == 0 || area.height == 0 {
        cx.hits.viewports.page_list = 0;
        return;
    }

    draw_bar(buf, area, s, cx);

    let footer_h: u16 = if area.height >= 4 {
        2
    } else if area.height >= 3 {
        1
    } else {
        0
    };
    let list_h = area.height.saturating_sub(1 + footer_h);
    cx.hits.viewports.page_list = list_h;

    let list_top = area.y + 1;
    let right = area.right();

    if list_h > 0 {
        if s.rows.is_empty() {
            put(buf, area.x, list_top, "  No matching settings", st(c.dim, c.solid_bg), right);
        } else {
            let len = s.rows.len();
            let cur = s.cursor.min(len - 1);
            let start = follow(len, s.scroll, usize::from(list_h), cur);
            let range = window(len, start, usize::from(list_h));
            let value_room = usize::from((area.width / 2).saturating_sub(4)).max(8);

            for (vis, idx) in range.enumerate() {
                let y = list_top + vis as u16;
                let row_rect = Rect::new(area.x, y, area.width, 1);
                let row = &s.rows[idx];
                cx.hit(row_rect, HitTarget::PageRow(idx));

                if row.section {
                    fill(buf, row_rect, c.solid_bg);
                    let heading = format!("  {}", row.label);
                    put(buf, area.x, y, &heading, bold(st(c.faint, c.solid_bg)), right);
                    continue;
                }

                let active = idx == cur;
                let bg = if active {
                    c.tree_selected_bg
                } else if cx.hovered(row_rect) {
                    c.hover_bg
                } else {
                    c.solid_bg
                };
                fill(buf, row_rect, bg);

                let mark = if active { "▌ " } else { "  " };
                let x = put(buf, area.x, y, mark, st(c.accent, bg), right);
                let val_x = draw_value(buf, right, x, y, row, active, bg, value_room, &c);
                let label_room = usize::from(val_x.saturating_sub(x).saturating_sub(1));
                if label_room > 0 {
                    let lbl_fg = if active { c.text } else { c.dim };
                    let lbl = cut(&row.label, label_room);
                    put(buf, x, y, &lbl, st(lbl_fg, bg), val_x);
                }
            }
        }
    }

    // Selected row description (above config path footer).
    if footer_h >= 2 {
        let desc_y = area.bottom() - 2;
        if let Some(row) = s.rows.get(s.cursor).filter(|r| !r.section && !r.description.is_empty()) {
            let room = usize::from(area.width.saturating_sub(3));
            if room > 0 {
                let desc = format!("  {}", cut(&row.description, room));
                put(buf, area.x, desc_y, &desc, st(c.dim, c.solid_bg), right);
            }
        }
    }

    // Config file path + overridden legend footer.
    if footer_h >= 1 {
        let foot_y = area.bottom() - 1;
        let has_overridden = s.rows.iter().any(|r| !r.section && r.overridden);
        let legend = if has_overridden {
            match s.scope {
                ConfigScope::Project => " · ◆ set here",
                ConfigScope::User => " · ◆ set by project",
            }
        } else {
            ""
        };
        let path_room = usize::from(area.width).saturating_sub(2 + width(legend) as usize).max(4);
        let shown_path = cut_left(&s.config_file, path_room);
        let footer = format!(" {shown_path}{legend}");
        put(buf, area.x, foot_y, &footer, st(c.faint, c.solid_bg), right);
    }
}
