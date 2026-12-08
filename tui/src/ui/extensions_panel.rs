//! Extensions sidebar panel (druk's `ExtensionsPanel.tsx`).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::types::{ExtensionCategory, ExtensionRow, ExtensionsPanelState, HitTarget, TextField, glyphs};

use super::draw::{Cx, bold, fill, follow, put, put_right, st, text_field, width};
use super::sidebar::{draw_scrollbar, panel_header, row_bg};
use super::text::cut;

fn cat_label(cat: ExtensionCategory) -> &'static str {
    match cat {
        ExtensionCategory::Language => "lang",
        ExtensionCategory::Lsp => "lsp",
        ExtensionCategory::Theme => "theme",
        ExtensionCategory::Icons => "icons",
    }
}

pub(crate) fn render(buf: &mut Buffer, area: Rect, state: &ExtensionsPanelState, focused: bool, cx: &mut Cx) {
    if area.width == 0 || area.height == 0 {
        cx.hits.viewports.sidebar_list = 0;
        return;
    }
    let c = cx.c;

    // Row 0: EXTENSIONS header + `N installed`.
    let installed_count = state
        .rows
        .iter()
        .filter(|r| matches!(r, ExtensionRow::Item { installed: true, .. }))
        .count();
    let count_s = format!("{installed_count} installed");
    let count_w = width(&count_s);
    panel_header(buf, area, "Extensions", focused, count_w + 1, cx);
    let count_x = area.right().saturating_sub(count_w + 1);
    let count_fg = if focused { c.text } else { c.dim };
    if count_w > 0 && count_x >= area.x {
        put(buf, count_x, area.y, &count_s, st(count_fg, c.sidebar_bg), area.right().saturating_sub(1));
    }

    let mut y = area.y + 1;
    if y >= area.bottom() {
        cx.hits.viewports.sidebar_list = 0;
        return;
    }

    // Row 1: `/ ` search bar (clickable -> ExtensionsQuery).
    let search_rect = Rect::new(area.x, y, area.width, 1);
    let search_hover = cx.hovered(search_rect) && !state.searching;
    let sbg = if search_hover { c.hover_bg } else { c.sidebar_bg };
    fill(buf, search_rect, sbg);
    let after_slash = put(buf, area.x + 1, y, "/ ", st(c.faint, sbg), area.right());
    let field_w = area.right().saturating_sub(after_slash);
    if field_w > 0 {
        let frect = Rect::new(after_slash, y, field_w, 1);
        if state.searching {
            let tf = TextField {
                value: state.query.clone(),
                cursor: state.query.chars().count(),
                placeholder: "name, theme, lsp, go…".into(),
            };
            text_field(buf, frect, &tf, true, &c);
        } else if state.query.is_empty() {
            let s = cut("name, theme, lsp, go…", usize::from(field_w));
            put(buf, frect.x, y, &s, st(c.faint, sbg), frect.right());
        } else {
            let s = cut(&state.query, usize::from(field_w));
            put(buf, frect.x, y, &s, st(c.text, sbg), frect.right());
        }
    }
    cx.hit(search_rect, HitTarget::ExtensionsQuery);
    y += 1;

    // Optional note line (`market offline`, `checking…`).
    if let Some(note) = &state.note {
        if y + 1 < area.bottom() {
            let s = cut(note, area.width.saturating_sub(3) as usize);
            put(buf, area.x + 2, y, &s, st(c.faint, c.sidebar_bg), area.right());
            y += 1;
        }
    }

    if y >= area.bottom() {
        cx.hits.viewports.sidebar_list = 0;
        return;
    }

    let footer_h: u16 = if area.bottom() - y >= 2 { 1 } else { 0 };
    let list_area = Rect::new(area.x, y, area.width, area.bottom() - y - footer_h);
    let h = usize::from(list_area.height);
    cx.hits.viewports.sidebar_list = list_area.height;

    if state.rows.is_empty() {
        let s = cut("nothing matches", area.width.saturating_sub(2) as usize);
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
                ExtensionRow::Section { label, count, collapsed } => {
                    let arrow = if *collapsed { glyphs::DIR_CLOSED } else { glyphs::DIR_OPEN };
                    let x = put(buf, list_area.x + 1, ry, &format!("{arrow} "), st(c.dim, bg), list_area.right());
                    let count_s = format!("{count} ");
                    let count_x = put_right(buf, list_area.right(), ry, &count_s, st(c.faint, bg), x);
                    let short = cut(label, usize::from(count_x.saturating_sub(x)));
                    put(buf, x, ry, &short, bold(st(c.folder, bg)), count_x);
                }
                ExtensionRow::Item {
                    name,
                    version,
                    installed,
                    enabled,
                    update_available,
                    categories,
                    ..
                } => {
                    let disabled = *installed && !*enabled;
                    let glyph = if *installed {
                        if disabled { "   ✗ " } else { "   ✓ " }
                    } else {
                        "   + "
                    };
                    let gcol = if disabled { c.faint } else { c.accent };
                    let x = put(buf, list_area.x, ry, glyph, st(gcol, bg), list_area.right());

                    let ver_s = if *installed && *update_available {
                        format!("→ {version} ")
                    } else {
                        format!("{version} ")
                    };
                    let ver_fg = if *installed && *update_available { c.accent } else { c.faint };
                    let ver_x = put_right(buf, list_area.right(), ry, &ver_s, st(ver_fg, bg), x);

                    let name_fg = if disabled { c.dim } else { c.text };
                    let room = usize::from(ver_x.saturating_sub(x));
                    let short_name = cut(name, room);
                    let after_name = put(buf, x, ry, &short_name, st(name_fg, bg), ver_x);

                    if !categories.is_empty() {
                        let cats: String = categories.iter().map(|&k| cat_label(k)).collect::<Vec<_>>().join(" ");
                        let cat_w = width(&cats) + 2;
                        if after_name + cat_w < ver_x {
                            put(buf, after_name + 2, ry, &cats, st(c.faint, bg), ver_x);
                        }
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
        let hint = cut("↑↓ · Enter · Bksp uninstall", area.width.saturating_sub(2) as usize);
        put(buf, area.x + 1, fy, &hint, st(c.faint, c.sidebar_bg), area.right());
    }
}
