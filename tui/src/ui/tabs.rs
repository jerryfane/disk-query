//! Editor tab strip (druk's `Tabs.tsx`): `← → ‹N  tab ×  N›  ¶ preview`.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::types::{HitTarget, Severity, TabEntry, TabStripState, UiColors, glyphs};

use super::draw::{Cx, fill, italic, put, st, width};
use super::sidebar::parse_hex;
use super::text::cut;

const MAX_LABEL: usize = 18;
const CHROME: u16 = 4; // indicator(1) + space(1) + close(1) + right-pad(1)
const SLOT: u16 = 2; // icon/severity glyph + space
const NAV_WIDTH: u16 = 5; // " ←" (2) + " → " (3)
const PREVIEW_WIDTH: u16 = 11; // " ¶ preview " (1 + 9 + 1)

fn severity_color(sev: Severity, c: &UiColors) -> Color {
    match sev {
        Severity::Error => c.error,
        Severity::Warning => c.dirty,
        Severity::Info | Severity::Hint => c.dim,
    }
}

fn tab_width(tab: &TabEntry) -> u16 {
    let short = cut(&tab.title, MAX_LABEL);
    let slot = if tab.severity.is_some() || tab.icon.is_some() { SLOT } else { 0 };
    width(&short) + CHROME + slot
}

fn visible_range(tabs: &[TabEntry], active: Option<usize>, budget: u16) -> (usize, usize) {
    if tabs.is_empty() {
        return (0, 0);
    }
    let act = active.unwrap_or(0).min(tabs.len() - 1);
    let mut first = act;
    let mut last = act;
    let mut used = tab_width(&tabs[act]);

    let overflow_w = |f: usize, l: usize| -> u16 {
        let mut w = 0u16;
        if f > 0 {
            w += 2 + f.to_string().len() as u16; // " ‹N"
        }
        let after = tabs.len() - 1 - l;
        if after > 0 {
            w += 3 + after.to_string().len() as u16; // " N› "
        }
        w
    };

    while first > 0 || last < tabs.len() - 1 {
        let prev_w = if first > 0 { tab_width(&tabs[first - 1]) } else { u16::MAX };
        let next_w = if last < tabs.len() - 1 { tab_width(&tabs[last + 1]) } else { u16::MAX };
        let (cand_first, cand_last, add) = if next_w <= prev_w {
            (first, last + 1, next_w)
        } else {
            (first - 1, last, prev_w)
        };
        if used.saturating_add(add).saturating_add(overflow_w(cand_first, cand_last)) > budget {
            break;
        }
        first = cand_first;
        last = cand_last;
        used += add;
    }
    (first, last + 1)
}

pub(crate) fn render(buf: &mut Buffer, area: Rect, state: &TabStripState, cx: &mut Cx) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let c = cx.c;
    fill(buf, area, c.bar_bg);

    let y = area.y;
    let mut x = area.x;

    // Navigation arrows: always drawn so tabs never jump.
    if x + 2 <= area.right() {
        let back_rect = Rect::new(x, y, 2, 1);
        let bg = if cx.hovered(back_rect) { c.hover_bg } else { c.bar_bg };
        let fg = if state.can_back { c.dim } else { c.faint };
        fill(buf, back_rect, bg);
        put(buf, x + 1, y, glyphs::NAV_BACK, st(fg, bg), back_rect.right());
        cx.hit(back_rect, HitTarget::NavBack);
        x += 2;
    }
    if x + 3 <= area.right() {
        let fwd_rect = Rect::new(x, y, 3, 1);
        let bg = if cx.hovered(fwd_rect) { c.hover_bg } else { c.bar_bg };
        let fg = if state.can_forward { c.dim } else { c.faint };
        fill(buf, fwd_rect, bg);
        put(buf, x + 1, y, glyphs::NAV_FORWARD, st(fg, bg), fwd_rect.right());
        cx.hit(fwd_rect, HitTarget::NavForward);
        x += 3;
    }

    // Markdown toggle button anchored on the right edge.
    let tabs_right = if let Some(rendered) = state.markdown {
        if area.width >= NAV_WIDTH + PREVIEW_WIDTH {
            let mx = area.right() - PREVIEW_WIDTH;
            let md_rect = Rect::new(mx, y, PREVIEW_WIDTH, 1);
            let bg = if cx.hovered(md_rect) { c.hover_bg } else { c.bar_bg };
            let fg = if rendered { c.accent } else { c.dim };
            let label = if rendered { glyphs::MD_SOURCE } else { glyphs::MD_PREVIEW };
            fill(buf, md_rect, bg);
            put(buf, mx + 1, y, label, st(fg, bg), md_rect.right());
            cx.hit(md_rect, HitTarget::MarkdownToggle);
            mx
        } else {
            area.right()
        }
    } else {
        area.right()
    };

    if state.tabs.is_empty() {
        put(buf, x, y, glyphs::NO_FILES, st(c.faint, c.bar_bg), tabs_right);
        return;
    }

    let budget = tabs_right.saturating_sub(x);
    let (first, end) = visible_range(&state.tabs, state.active, budget);
    let before = first;
    let after = state.tabs.len() - end;

    // Leading overflow indicator `‹N`.
    if before > 0 && x < tabs_right {
        let s = format!(" {}{}", glyphs::OVERFLOW_BEFORE, before);
        let w = width(&s).min(tabs_right - x);
        let r = Rect::new(x, y, w, 1);
        let bg = if cx.hovered(r) { c.hover_bg } else { c.bar_bg };
        fill(buf, r, bg);
        put(buf, x, y, &s, st(c.dim, bg), r.right());
        cx.hit(r, HitTarget::TabOverflow);
        x = r.right();
    }

    // Visible tabs.
    for (idx, tab) in state.tabs[first..end].iter().enumerate() {
        let tab_idx = first + idx;
        if x >= tabs_right {
            break;
        }
        let active = state.active == Some(tab_idx);
        let short = cut(&tab.title, MAX_LABEL);
        let slot: u16 = if tab.severity.is_some() || tab.icon.is_some() { SLOT } else { 0 };
        let w = (1 + slot + width(&short) + 3).min(tabs_right - x);
        let tab_rect = Rect::new(x, y, w, 1);
        let row_hovered = cx.hovered(tab_rect);
        let bg = if active {
            c.bg
        } else if row_hovered {
            c.hover_bg
        } else {
            c.bar_bg
        };
        fill(buf, tab_rect, bg);
        cx.hit(tab_rect, HitTarget::Tab(tab_idx));

        let mut tx = x;
        // Active indicator `▎` or space.
        let ind = if active { glyphs::ACTIVE_TAB } else { " " };
        tx = put(buf, tx, y, ind, st(c.accent, bg), tab_rect.right());

        // Diagnostic glyph replaces file icon.
        if let Some(sev) = tab.severity {
            tx = put(buf, tx, y, &format!("{} ", sev.glyph()), st(severity_color(sev, &c), bg), tab_rect.right());
        } else if let Some(icon) = &tab.icon {
            let ic = icon
                .color
                .as_deref()
                .and_then(parse_hex)
                .unwrap_or(if active { c.dim } else { c.faint });
            tx = put(buf, tx, y, &format!("{} ", icon.glyph), st(ic, bg), tab_rect.right());
        }

        // Title (italic when preview tab).
        let title_fg = match tab.severity {
            Some(sev) => severity_color(sev, &c),
            None if active => c.active_tab_fg,
            None => c.inactive_tab_fg,
        };
        let mut title_style = st(title_fg, bg);
        if tab.preview {
            title_style = italic(title_style);
        }
        let close_reserve = if tab_rect.width >= 3 { 2 } else { 0 };
        let title_max = tab_rect.right().saturating_sub(close_reserve);
        let after_title = put(buf, tx, y, &short, title_style, title_max);

        // Dirty dot `●` or close button `×`.
        if after_title + 2 <= tab_rect.right() {
            let cx_pos = after_title + 1;
            let close_rect = Rect::new(cx_pos, y, 1, 1);
            let close_hovered = cx.hovered(close_rect);
            if tab.dirty {
                put(buf, cx_pos, y, glyphs::DIRTY, st(c.dirty, bg), tab_rect.right());
            } else if active || row_hovered || close_hovered {
                let close_fg = if close_hovered { c.text } else { c.dim };
                put(buf, cx_pos, y, glyphs::CLOSE, st(close_fg, bg), tab_rect.right());
            }
            cx.hit(close_rect, HitTarget::TabClose(tab_idx));
        }

        x = tab_rect.right();
    }

    // Trailing overflow indicator `N›`.
    if after > 0 && x < tabs_right {
        let s = format!(" {}{} ", after, glyphs::OVERFLOW_AFTER);
        let w = width(&s).min(tabs_right - x);
        let r = Rect::new(x, y, w, 1);
        let bg = if cx.hovered(r) { c.hover_bg } else { c.bar_bg };
        fill(buf, r, bg);
        put(buf, x, y, &s, st(c.dim, bg), r.right());
        cx.hit(r, HitTarget::TabOverflow);
    }
}
