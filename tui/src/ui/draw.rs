//! Shared drawing context and low-level cell helpers used by every widget file.
//!
//! Every widget is `fn render(buf: &mut Buffer, area: Rect, state: &X, cx: &mut Cx)`:
//! it paints into `buf` (clipped to `area`) and pushes its clickable regions /
//! viewport sizes into `cx.hits`.

#![allow(dead_code)] // shared helpers; some are used only by a subset of widgets

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};

use crate::types::{CursorStyle, HitMap, HitTarget, ResolvedTheme, TextField, UiColors};

use super::text::{char_width, display_width};

/// Horizontal padding inside modals (druk's `PAD`).
pub(crate) const PAD: u16 = 2;

/// Per-frame drawing context.
pub(crate) struct Cx<'a> {
    pub t: &'a ResolvedTheme,
    pub c: UiColors,
    /// Last mouse position (column, row) for hover tints.
    pub mouse: Option<(u16, u16)>,
    pub hits: HitMap,
    /// Terminal cursor to show after drawing (editor caret in line/underline style).
    pub cursor: Option<Position>,
    /// Screen cell of the editor caret (completion / hover anchor), set by the editor pane.
    pub caret: Option<Position>,
    /// Cursor style requested for `cursor`.
    pub cursor_style: CursorStyle,
}

impl<'a> Cx<'a> {
    pub fn new(t: &'a ResolvedTheme, mouse: Option<(u16, u16)>, screen: Rect) -> Self {
        let mut hits = HitMap {
            regions: Vec::with_capacity(128),
            viewports: Default::default(),
        };
        hits.viewports.screen = screen;
        Cx { t, c: t.colors, mouse, hits, cursor: None, caret: None, cursor_style: CursorStyle::Block }
    }

    /// The mouse is over `r`.
    pub fn hovered(&self, r: Rect) -> bool {
        self.mouse.is_some_and(|(x, y)| r.contains(Position { x, y }))
    }

    pub fn hit(&mut self, area: Rect, target: HitTarget) {
        self.hits.push(area, target);
    }
}

/// `Style` with fg and bg.
pub(crate) fn st(fg: Color, bg: Color) -> Style {
    Style::new().fg(fg).bg(bg)
}

pub(crate) fn bold(s: Style) -> Style {
    s.add_modifier(Modifier::BOLD)
}

pub(crate) fn italic(s: Style) -> Style {
    s.add_modifier(Modifier::ITALIC)
}

/// Clear `area` to spaces with background `bg` (fg reset, modifiers cleared).
pub(crate) fn fill(buf: &mut Buffer, area: Rect, bg: Color) {
    let area = area.intersection(buf.area);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.reset();
                cell.set_bg(bg);
            }
        }
    }
}

/// Re-style every cell's background in `area` without touching symbols / fg.
pub(crate) fn tint_bg(buf: &mut Buffer, area: Rect, bg: Color) {
    let area = area.intersection(buf.area);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_bg(bg);
            }
        }
    }
}

/// Paint `s` at (x, y), never past `max_x` (exclusive). Wide chars that would straddle
/// the edge are dropped; control chars are skipped; tabs become one space.
/// Returns the x after the last cell drawn.
pub(crate) fn put(buf: &mut Buffer, x: u16, y: u16, s: &str, style: Style, max_x: u16) -> u16 {
    let max_x = max_x.min(buf.area.right());
    if y < buf.area.top() || y >= buf.area.bottom() {
        return x;
    }
    let mut cx = x;
    if s.is_ascii() {
        let left = buf.area.left();
        for &raw in s.as_bytes() {
            let b = if raw == b'\t' { b' ' } else { raw };
            if !(0x20..0x7f).contains(&b) {
                continue;
            }
            if cx >= max_x {
                break;
            }
            if cx >= left {
                if let Some(cell) = buf.cell_mut((cx, y)) {
                    let sym = [b];
                    cell.set_symbol(std::str::from_utf8(&sym).unwrap_or(" "));
                    cell.set_style(style);
                }
            }
            cx += 1;
        }
        return cx;
    }
    for ch in s.chars() {
        let ch = if ch == '\t' { ' ' } else { ch };
        let w = char_width(ch) as u16;
        if w == 0 {
            continue;
        }
        if cx + w > max_x {
            break;
        }
        if cx >= buf.area.left() {
            if let Some(cell) = buf.cell_mut((cx, y)) {
                let mut tmp = [0u8; 4];
                cell.set_symbol(ch.encode_utf8(&mut tmp));
                cell.set_style(style);
            }
            // The trailing half of a wide char must be blanked so nothing shows through.
            for k in 1..w {
                if let Some(cell) = buf.cell_mut((cx + k, y)) {
                    cell.set_symbol("");
                    cell.set_style(style);
                }
            }
        }
        cx += w;
    }
    cx
}

/// Paint a sequence of styled pieces left to right; returns the end x.
pub(crate) fn put_spans(buf: &mut Buffer, x: u16, y: u16, spans: &[(&str, Style)], max_x: u16) -> u16 {
    let mut cx = x;
    for (s, style) in spans {
        cx = put(buf, cx, y, s, *style, max_x);
    }
    cx
}

/// Paint `s` right-aligned so it ends at `right` (exclusive); returns its start x.
pub(crate) fn put_right(buf: &mut Buffer, right: u16, y: u16, s: &str, style: Style, min_x: u16) -> u16 {
    let w = display_width(s, 1) as u16;
    let x = right.saturating_sub(w).max(min_x);
    put(buf, x, y, s, style, right);
    x
}

/// Width of a string in cells (tabs count one).
pub(crate) fn width(s: &str) -> u16 {
    display_width(s, 1).min(u16::MAX as usize) as u16
}

/// druk's `modalWidth`: `clamp(round(cols * share), min, max).min(cols - 2).max(20)`.
pub(crate) fn modal_width(cols: u16, share: f32, min: u16, max: u16) -> u16 {
    let wanted = ((f32::from(cols) * share).round() as u16).clamp(min, max.max(min));
    wanted.min(cols.saturating_sub(2)).max(20)
}

/// druk's `listRows`: `max(3, min(max, terminal - chrome))`.
pub(crate) fn list_rows(terminal: u16, chrome: u16, max: u16) -> u16 {
    terminal.saturating_sub(chrome).min(max).max(3)
}

/// druk's `topInset`: 3 rows from the top on terminals ≥ 28 rows, else 0 (centred).
pub(crate) fn top_inset(rows: u16) -> u16 {
    if rows >= 28 { 3 } else { 0 }
}

#[inline]
fn darken45(c: Color) -> Color {
    match c {
        Color::Rgb(r, g, b) => Color::Rgb(
            ((u16::from(r) * 141 + 128) >> 8) as u8,
            ((u16::from(g) * 141 + 128) >> 8) as u8,
            ((u16::from(b) * 141 + 128) >> 8) as u8,
        ),
        other => other,
    }
}

/// Darken everything already drawn in `area` (druk's 45 % black scrim). Skipped when
/// the theme is transparent (druk draws no scrim over an unpainted terminal).
pub(crate) fn scrim(buf: &mut Buffer, area: Rect, c: &UiColors) {
    if c.bg == Color::Reset {
        return;
    }
    let area = area.intersection(buf.area);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                let bg = if cell.bg == Color::Reset { c.solid_bg } else { cell.bg };
                let fg = if cell.fg == Color::Reset { c.text } else { cell.fg };
                cell.set_bg(darken45(bg));
                cell.set_fg(darken45(fg));
            }
        }
    }
}

/// Where an overlay panel sits on screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Align {
    /// Vertically centred (or from `top_inset` on tall terminals when `top`).
    Center,
    /// From `top_inset(rows)` (centred on short terminals).
    Top,
    /// Hanging from the top-right corner, one column in from the right edge.
    Right,
}

/// Placement of a modal of outer size `w × h` on `screen`.
pub(crate) fn place(screen: Rect, w: u16, h: u16, align: Align) -> Rect {
    let w = w.min(screen.width);
    let h = h.min(screen.height);
    let x_center = screen.x + (screen.width - w) / 2;
    match align {
        Align::Center => Rect::new(x_center, screen.y + (screen.height - h) / 2, w, h),
        Align::Top => {
            let inset = top_inset(screen.height);
            if inset > 0 {
                Rect::new(x_center, screen.y + inset.min(screen.height - h), w, h)
            } else {
                Rect::new(x_center, screen.y + (screen.height - h) / 2, w, h)
            }
        }
        Align::Right => {
            let inset = top_inset(screen.height).max(1).min(screen.height - h);
            let x = (screen.right()).saturating_sub(w + 1).max(screen.x);
            Rect::new(x, screen.y + inset, w, h)
        }
    }
}

/// Rounded box border (`╭─╮│╰─╯`) around `area`, filled with `bg`, with an optional
/// title (carrying its own spaces) drawn into the top border starting at column 2.
pub(crate) fn rounded_box(buf: &mut Buffer, area: Rect, border: Color, bg: Color, title: &str, title_style: Style) {
    if area.width < 2 || area.height < 2 {
        fill(buf, area, bg);
        return;
    }
    fill(buf, area, bg);
    let bs = st(border, bg);
    let (l, r, t, b) = (area.left(), area.right() - 1, area.top(), area.bottom() - 1);
    for x in l + 1..r {
        put(buf, x, t, "─", bs, x + 1);
        put(buf, x, b, "─", bs, x + 1);
    }
    for y in t + 1..b {
        put(buf, l, y, "│", bs, l + 1);
        put(buf, r, y, "│", bs, r + 1);
    }
    put(buf, l, t, "╭", bs, l + 1);
    put(buf, r, t, "╮", bs, r + 1);
    put(buf, l, b, "╰", bs, l + 1);
    put(buf, r, b, "╯", bs, r + 1);
    if !title.is_empty() && area.width > 4 {
        put(buf, l + 1, t, title, title_style.bg(bg), r);
    }
}

/// A druk `ModalPanel`: scrim (optional) over the whole screen, rounded `panel_bg` box
/// with `accent` border (or `accent_override`), title in the border, `PAD` columns of
/// horizontal padding. `inner_h` is the content height. Registers the backdrop and panel
/// hit regions. Returns the content rect (inside border and padding).
#[allow(clippy::too_many_arguments)]
pub(crate) fn modal(
    buf: &mut Buffer,
    cx: &mut Cx,
    screen: Rect,
    width: u16,
    inner_h: u16,
    title: &str,
    accent_override: Option<Color>,
    align: Align,
    with_scrim: bool,
) -> Rect {
    let c = cx.c;
    if with_scrim {
        scrim(buf, screen, &c);
    }
    if with_scrim || align != Align::Right {
        cx.hit(screen, HitTarget::OverlayBackdrop);
    }
    let outer = place(screen, width, inner_h.saturating_add(2), align);
    let border = accent_override.unwrap_or(c.accent);
    let title_fg = accent_override.unwrap_or(c.text);
    rounded_box(buf, outer, border, c.panel_bg, title, Style::new().fg(title_fg));
    cx.hit(outer, HitTarget::OverlayPanel);
    content_rect(outer)
}

/// Content rect of a rounded panel: inside the border, `PAD` columns each side.
pub(crate) fn content_rect(outer: Rect) -> Rect {
    let x = outer.x + 1 + PAD;
    let w = outer.width.saturating_sub(2 + 2 * PAD);
    Rect::new(x, outer.y + 1, w, outer.height.saturating_sub(2))
}

/// A one-line text input (druk's `TextInput`): `solid_bg` field, `text` value,
/// `faint` placeholder, a painted `cursor`-coloured caret when `focused`. Scrolls
/// horizontally to keep the caret visible.
pub(crate) fn text_field(buf: &mut Buffer, area: Rect, field: &TextField, focused: bool, c: &UiColors) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let bg = c.solid_bg;
    fill(buf, Rect::new(area.x, area.y, area.width, 1), bg);
    let max_x = area.right();
    if field.value.is_empty() {
        if !field.placeholder.is_empty() {
            put(buf, area.x, area.y, &field.placeholder, st(c.faint, bg), max_x);
        }
        if focused {
            caret_cell(buf, area.x, area.y, c);
        }
        return;
    }
    let chars: Vec<char> = field.value.chars().collect();
    let cur = field.cursor.min(chars.len());
    // Cells before the caret; leave room for the caret cell itself.
    let room = usize::from(area.width).saturating_sub(1);
    let mut start = 0;
    let mut before: usize = chars[..cur].iter().map(|&ch| char_width(ch)).sum();
    while before > room && start < cur {
        before -= char_width(chars[start]);
        start += 1;
    }
    let visible: String = chars[start..].iter().collect();
    put(buf, area.x, area.y, &visible, st(c.text, bg), max_x);
    if focused {
        let x = area.x + before as u16;
        if x < max_x {
            caret_cell(buf, x, area.y, c);
        }
    }
}

/// Paint a block caret over one cell (keeps the symbol, inverts to `cursor` bg).
pub(crate) fn caret_cell(buf: &mut Buffer, x: u16, y: u16, c: &UiColors) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        if cell.symbol().is_empty() {
            cell.set_symbol(" ");
        }
        cell.set_fg(c.solid_bg);
        cell.set_bg(c.cursor);
    }
}

/// druk's `Page` bar: one row in `solid_bar_bg`; `title` (carrying its own leading
/// space) in `text` on the left, `hints` in `dim` on the right.
pub(crate) fn page_bar(buf: &mut Buffer, area: Rect, title: &str, hints: &str, c: &UiColors) {
    let row = Rect::new(area.x, area.y, area.width, 1.min(area.height));
    fill(buf, row, c.solid_bar_bg);
    let hx = put_right(buf, row.right(), row.y, hints, st(c.dim, c.solid_bar_bg), row.x);
    let end = if hints.is_empty() { row.right() } else { hx };
    put(buf, row.x, row.y, title, st(c.text, c.solid_bar_bg), end);
}

/// Window `[scroll .. scroll + height]` clamped so the window never runs past the end.
pub(crate) fn window(len: usize, scroll: usize, height: usize) -> std::ops::Range<usize> {
    let start = scroll.min(len.saturating_sub(height.min(len)));
    start..(start + height).min(len)
}

/// Scroll offset that keeps `cursor` visible given a requested `scroll`.
pub(crate) fn follow(len: usize, scroll: usize, height: usize, cursor: usize) -> usize {
    if height == 0 {
        return 0;
    }
    let mut s = scroll;
    if cursor < s {
        s = cursor;
    } else if cursor >= s + height {
        s = cursor + 1 - height;
    }
    s.min(len.saturating_sub(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizing() {
        assert_eq!(modal_width(120, 0.5, 40, 80), 60);
        assert_eq!(modal_width(30, 0.5, 40, 80), 28);
        assert_eq!(modal_width(10, 0.5, 40, 80), 20);
        assert_eq!(list_rows(20, 10, 12), 10);
        assert_eq!(list_rows(10, 10, 12), 3);
        assert_eq!(window(10, 8, 5), 5..10);
        assert_eq!(follow(100, 0, 10, 15), 6);
    }

    #[test]
    fn put_clips_wide() {
        let mut b = Buffer::empty(Rect::new(0, 0, 5, 1));
        let end = put(&mut b, 0, 0, "ab日本", Style::new(), 5);
        assert_eq!(end, 4);
        assert_eq!(b[(2, 0)].symbol(), "日");
        assert_eq!(b[(4, 0)].symbol(), " ");
    }
}
