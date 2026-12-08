//! Editor pane: gutter, text, syntax/overlay spans, inline cards, tracks, scrollbar;
//! plus quick-look previews and image placeholders.
//!
//! Ported from druk's `EditorPane.tsx`, `PreviewPane.tsx`, and `ImageView.tsx`.

use std::path::Path;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};

use crate::types::{
    CardPart, CardTone, CursorStyle, EditorRow, EditorRowKind, EditorView, GutterSign, HitTarget,
    LineChangeKind, NoteKind, PreviewState, Severity, SpanStyle, UiColors, VimMode, glyphs,
};

use super::draw::{
    Cx, bold, caret_cell, fill, page_bar, put, rounded_box, st, width, window,
};
use super::icons::icon_ref;
use super::text::{char_width, cut, cut_cow, cut_left, wrap_text};
use super::theme::{blend, syntax_style};

/// Maximum width of an inline diagnostic or review card (druk's `CARD_COLUMNS`).
const CARD_MAX_COLS: u16 = 100;

/// Text area of an editor drawn in `slot` (excludes gutter, tracks and scrollbar).
pub(crate) fn text_rect(slot: Rect, number_width: u16, fold_column: bool) -> Rect {
    let gutter = 1 + number_width + u16::from(fold_column) + 1;
    let right = 3;
    let w = slot.width.saturating_sub(gutter + right);
    Rect::new(slot.x + gutter.min(slot.width), slot.y, w, slot.height)
}

pub(crate) fn severity_color(sev: Severity, c: &UiColors) -> Color {
    match sev {
        Severity::Error => c.error,
        Severity::Warning => c.dirty,
        Severity::Info | Severity::Hint => c.dim,
    }
}

fn git_color(kind: LineChangeKind, c: &UiColors) -> Color {
    match kind {
        LineChangeKind::Added => c.git_added,
        LineChangeKind::Modified => c.git_modified,
        LineChangeKind::DeletedAbove => c.git_deleted,
    }
}

fn review_kind_color(kind: NoteKind, c: &UiColors) -> Color {
    match kind {
        NoteKind::Issue => c.error,
        NoteKind::Suggestion => c.accent,
        NoteKind::Question => c.dirty,
        NoteKind::Note => c.dim,
    }
}

fn card_tone_color(tone: CardTone, c: &UiColors) -> Color {
    match tone {
        CardTone::Diagnostic(sev) => severity_color(sev, c),
        CardTone::Review(kind) => review_kind_color(kind, c),
        CardTone::Info => c.accent,
    }
}

fn virtual_tone_color(tone: CardTone, c: &UiColors) -> Color {
    match tone {
        CardTone::Diagnostic(Severity::Error) => blend(c.solid_bg, c.error, 0.62),
        CardTone::Diagnostic(Severity::Warning) => blend(c.solid_bg, c.dirty, 0.62),
        CardTone::Diagnostic(Severity::Info | Severity::Hint) => c.dim,
        CardTone::Review(kind) => blend(c.solid_bg, review_kind_color(kind, c), 0.62),
        CardTone::Info => c.dim,
    }
}

fn render_notice(buf: &mut Buffer, row: Rect, notice: &str, c: &UiColors) {
    let bg = blend(c.solid_bg, c.dirty, 0.14);
    fill(buf, row, bg);
    let x = put(buf, row.x + 1, row.y, &format!("{} ", glyphs::WARNING), st(c.dirty, bg), row.right());
    let room = usize::from(row.right().saturating_sub(x));
    if room > 0 {
        let msg = cut(notice, room);
        put(buf, x, row.y, &msg, st(c.text, bg), row.right());
    }
}

#[derive(Clone, Copy)]
struct ResolvedSpan {
    start: usize,
    end: usize,
    fg: Option<Color>,
    bg: Option<Color>,
    add_modifier: Modifier,
    underline_color: Option<Color>,
}

const STACK_SPANS: usize = 16;

#[allow(clippy::large_enum_variant)]
enum SpanTable {
    Stack { items: [ResolvedSpan; STACK_SPANS], len: usize },
    Heap(Vec<ResolvedSpan>),
}

impl SpanTable {
    fn as_slice(&self) -> &[ResolvedSpan] {
        match self {
            SpanTable::Stack { items, len } => &items[..*len],
            SpanTable::Heap(v) => v.as_slice(),
        }
    }
}

/// Pre-resolve every `StyledSpan` on `row` once (one `BTreeMap` lookup per syntax span,
/// zero heap allocation for rows with ≤ 16 spans).
fn resolve_spans(row: &EditorRow, cx: &Cx) -> SpanTable {
    let c = &cx.c;
    let convert = |span: &crate::types::StyledSpan| -> Option<ResolvedSpan> {
        if span.start >= span.end {
            return None;
        }
        let (fg, bg, add_modifier, underline_color) = match span.style {
            SpanStyle::Syntax => {
                let syn = span
                    .group
                    .as_deref()
                    .map(|g| syntax_style(cx.t, g))
                    .unwrap_or_else(|| Style::new().fg(c.text));
                (syn.fg, syn.bg, syn.add_modifier, None)
            }
            SpanStyle::WordHighlight => (None, Some(blend(c.solid_bg, c.accent, 0.20)), Modifier::empty(), None),
            SpanStyle::SearchMatch => (None, Some(blend(c.solid_bg, c.dirty, 0.22)), Modifier::empty(), None),
            SpanStyle::SearchCurrent => (None, Some(blend(c.solid_bg, c.dirty, 0.50)), Modifier::empty(), None),
            SpanStyle::ConflictOurs => (None, Some(blend(c.solid_bg, c.git_deleted, 0.14)), Modifier::empty(), None),
            SpanStyle::ConflictTheirs => (None, Some(blend(c.solid_bg, c.git_added, 0.14)), Modifier::empty(), None),
            SpanStyle::ConflictMarker => {
                (Some(c.dirty), Some(blend(c.solid_bg, c.dirty, 0.18)), Modifier::BOLD, None)
            }
            SpanStyle::Diagnostic(sev) => {
                let (bg, ul) = match sev {
                    Severity::Error => (blend(c.solid_bg, c.error, 0.16), c.error),
                    Severity::Warning => (blend(c.solid_bg, c.dirty, 0.13), c.dirty),
                    Severity::Info | Severity::Hint => (blend(c.solid_bg, c.dim, 0.10), c.dim),
                };
                (None, Some(bg), Modifier::UNDERLINED, Some(ul))
            }
            SpanStyle::Selection => (None, Some(c.tree_selected_bg), Modifier::empty(), None),
        };
        Some(ResolvedSpan { start: span.start, end: span.end, fg, bg, add_modifier, underline_color })
    };

    if row.spans.len() <= STACK_SPANS {
        let mut items = [ResolvedSpan {
            start: 0,
            end: 0,
            fg: None,
            bg: None,
            add_modifier: Modifier::empty(),
            underline_color: None,
        }; STACK_SPANS];
        let mut len = 0usize;
        for sp in &row.spans {
            if let Some(r) = convert(sp) {
                items[len] = r;
                len += 1;
            }
        }
        SpanTable::Stack { items, len }
    } else {
        let mut out = Vec::with_capacity(row.spans.len());
        for sp in &row.spans {
            if let Some(r) = convert(sp) {
                out.push(r);
            }
        }
        SpanTable::Heap(out)
    }
}

#[inline]
fn style_at(ci: usize, base: Style, spans: &[ResolvedSpan]) -> Style {
    let mut style = base;
    for sp in spans {
        if ci >= sp.start && ci < sp.end {
            if let Some(fg) = sp.fg {
                style.fg = Some(fg);
            }
            if let Some(bg) = sp.bg {
                style.bg = Some(bg);
            }
            style.add_modifier |= sp.add_modifier;
            if let Some(ul) = sp.underline_color {
                style.underline_color = Some(ul);
            }
        }
    }
    style
}

#[allow(clippy::too_many_arguments)]
fn draw_gutter(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    max_x: u16,
    row: &EditorRow,
    number_width: u16,
    fold_column: bool,
    row_bg: Color,
    cx: &Cx,
) {
    if x >= max_x || !matches!(row.kind, EditorRowKind::Text) {
        return;
    }
    let c = &cx.c;

    // Column 0: diagnostic/review sign (takes priority) or git change bar.
    if let Some(sign) = row.sign {
        let (glyph, col) = match sign {
            GutterSign::Diagnostic(sev) => (sev.glyph(), severity_color(sev, c)),
            GutterSign::Review => (glyphs::REVIEW, c.accent),
        };
        put(buf, x, y, glyph, st(col, row_bg), max_x);
    } else if let Some(git) = row.git {
        let glyph = match git {
            LineChangeKind::Added | LineChangeKind::Modified => glyphs::GIT_BAR,
            LineChangeKind::DeletedAbove => glyphs::GIT_DELETED,
        };
        put(buf, x, y, glyph, st(git_color(git, c), row_bg), max_x);
    }

    // Columns 1..1+number_width: right-aligned 1-indexed line number.
    let num_x = x.saturating_add(1);
    if let Some(line_no) = row.line {
        let nw = usize::from(number_width);
        let num_s = format!("{:>nw$}", line_no + 1);
        let fg = if row.current_line { c.dim } else { c.gutter };
        put(buf, num_x, y, &num_s, st(fg, row_bg), max_x.min(num_x.saturating_add(number_width)));
    }

    // Optional fold marker column after line numbers.
    if fold_column {
        let fx = num_x.saturating_add(number_width);
        if fx < max_x {
            if let Some(collapsed) = row.fold {
                let fold_rect = Rect::new(fx, y, 1, 1);
                let glyph = if collapsed { glyphs::DIR_CLOSED } else { glyphs::DIR_OPEN };
                let fg = if cx.hovered(fold_rect) {
                    c.accent
                } else if collapsed {
                    c.text
                } else {
                    c.gutter
                };
                put(buf, fx, y, glyph, st(fg, row_bg), max_x);
            }
        }
    }
}

fn draw_card_row(
    buf: &mut Buffer,
    text: Rect,
    y: u16,
    tone: CardTone,
    part: &CardPart,
    c: &UiColors,
) {
    if text.width == 0 || y < buf.area.top() || y >= buf.area.bottom() {
        return;
    }
    let card_w = text.width.min(CARD_MAX_COLS);
    let border_col = card_tone_color(tone, c);
    let bg = c.panel_bg;
    let bs = st(border_col, bg);
    let card_rect = Rect::new(text.x, y, card_w, 1);
    fill(buf, card_rect, bg);

    if card_w == 1 {
        put(buf, text.x, y, "│", bs, text.x + 1);
        return;
    }

    let l = text.x;
    let r = text.x + card_w - 1;
    match part {
        CardPart::Top { title } => {
            put(buf, l, y, "╭", bs, l + 1);
            for x in l + 1..r {
                put(buf, x, y, "─", bs, x + 1);
            }
            put(buf, r, y, "╮", bs, r + 1);
            if !title.is_empty() && card_w > 4 {
                let padded = if title.starts_with(' ') && title.ends_with(' ') {
                    title.clone()
                } else {
                    format!(" {} ", title.trim())
                };
                let max_title = usize::from(card_w.saturating_sub(3));
                let shown = cut(&padded, max_title);
                put(buf, l + 1, y, &shown, bold(st(border_col, bg)), r);
            }
        }
        CardPart::Body(line) => {
            put(buf, l, y, "│", bs, l + 1);
            put(buf, r, y, "│", bs, r + 1);
            if card_w > 4 {
                let inner_w = usize::from(card_w - 4);
                let shown = cut(line, inner_w);
                put(buf, l + 2, y, &shown, st(c.text, bg), r.saturating_sub(1));
            } else if card_w > 2 {
                let inner_w = usize::from(card_w - 2);
                let shown = cut(line, inner_w);
                put(buf, l + 1, y, &shown, st(c.text, bg), r);
            }
        }
        CardPart::Bottom => {
            put(buf, l, y, "╰", bs, l + 1);
            for x in l + 1..r {
                put(buf, x, y, "─", bs, x + 1);
            }
            put(buf, r, y, "╯", bs, r + 1);
        }
    }
}

/// Paint one `EditorRowKind::Text` line into `text` at screen row `y`.
/// Returns the virtual cell column of `caret_col` if requested.
#[allow(clippy::too_many_arguments)]
fn draw_text_row(
    buf: &mut Buffer,
    text: Rect,
    y: u16,
    row: &EditorRow,
    tab_size: u8,
    hscroll: usize,
    row_bg: Color,
    caret_col: Option<usize>,
    cx: &Cx,
) -> Option<usize> {
    if text.width == 0 || y < buf.area.top() || y >= buf.area.bottom() {
        return None;
    }
    let c = &cx.c;
    let base_style = Style::new().fg(c.text).bg(row_bg);
    let span_table = resolve_spans(row, cx);
    let spans = span_table.as_slice();
    let guides = row.indent_guides.as_slice();
    let tab_sz = usize::from(tab_size.max(1));
    let view_end = hscroll.saturating_add(usize::from(text.width));

    let mut virt_col = 0usize;
    let mut caret_virt: Option<usize> = None;
    let mut guide_idx = 0usize;
    let mut char_count = 0usize;

    for (ci, ch) in row.text.chars().enumerate() {
        char_count = ci + 1;
        if caret_col == Some(ci) {
            caret_virt = Some(virt_col);
        }
        let style = if spans.is_empty() { base_style } else { style_at(ci, base_style, spans) };
        while guide_idx < guides.len() && guides[guide_idx] < ci {
            guide_idx += 1;
        }
        let is_guide = (ch == ' ' || ch == '\t') && guides.get(guide_idx) == Some(&ci);

        if ch == '\t' {
            let advance = tab_sz - (virt_col % tab_sz);
            for k in 0..advance {
                let vc = virt_col + k;
                if vc >= hscroll && vc < view_end {
                    let sx = text.x + (vc - hscroll) as u16;
                    if let Some(cell) = buf.cell_mut((sx, y)) {
                        if k == 0 && is_guide {
                            cell.set_symbol(glyphs::INDENT_GUIDE);
                            cell.set_style(style.fg(c.indent_guide));
                        } else {
                            cell.set_symbol(" ");
                            cell.set_style(style);
                        }
                    }
                }
            }
            virt_col += advance;
            continue;
        }

        let w = char_width(ch);
        if w == 0 {
            continue;
        }

        if virt_col >= hscroll && virt_col + w <= view_end {
            let sx = text.x + (virt_col - hscroll) as u16;
            if let Some(cell) = buf.cell_mut((sx, y)) {
                if is_guide {
                    cell.set_symbol(glyphs::INDENT_GUIDE);
                    cell.set_style(style.fg(c.indent_guide));
                } else {
                    let mut tmp = [0u8; 4];
                    cell.set_symbol(ch.encode_utf8(&mut tmp));
                    cell.set_style(style);
                }
            }
            for k in 1..w {
                if let Some(cell) = buf.cell_mut((sx + k as u16, y)) {
                    cell.set_symbol("");
                    cell.set_style(style);
                }
            }
        }
        virt_col += w;
    }

    if let Some(cc) = caret_col {
        if cc >= char_count {
            caret_virt = Some(virt_col);
        }
    }

    // Paint one cell past line end if selection spans the newline.
    if row.selected_eol && virt_col >= hscroll && virt_col < view_end {
        let sx = text.x + (virt_col - hscroll) as u16;
        if let Some(cell) = buf.cell_mut((sx, y)) {
            cell.set_symbol(" ");
            cell.set_style(st(c.text, c.tree_selected_bg));
        }
    }

    // Virtual ghost text (inline diagnostic / review note / fold summary).
    if let Some((ghost, tone)) = &row.virtual_text {
        if !ghost.is_empty() {
            let start_vc = virt_col.saturating_add(2);
            if start_vc < view_end {
                let draw_vc = start_vc.max(hscroll);
                let skip_cells = draw_vc - start_vc;
                let sx = text.x + (draw_vc - hscroll) as u16;
                let room = usize::from(text.right().saturating_sub(sx));
                if room > 0 {
                    let sliced = if skip_cells == 0 {
                        ghost.as_str()
                    } else {
                        skip_display_cells(ghost, skip_cells)
                    };
                    if !sliced.is_empty() {
                        let shown = cut_cow(sliced, room);
                        let gfg = virtual_tone_color(*tone, c);
                        put(buf, sx, y, &shown, st(gfg, row_bg), text.right());
                    }
                }
            }
        }
    }

    caret_virt
}

fn skip_display_cells(s: &str, mut skip: usize) -> &str {
    for (idx, ch) in s.char_indices() {
        if skip == 0 {
            return &s[idx..];
        }
        let w = if ch == '\t' { 1 } else { char_width(ch) };
        skip = skip.saturating_sub(w);
    }
    ""
}

fn draw_tracks(buf: &mut Buffer, body: Rect, v: &EditorView, cx: &mut Cx) {
    if body.width == 0 || body.height == 0 {
        return;
    }
    let c = cx.c;
    let sb_x = body.right() - 1;
    let sb_rect = Rect::new(sb_x, body.y, 1, body.height);
    let sb_fg = if cx.hovered(sb_rect) { c.dim } else { c.scrollbar };

    let has_git = body.width >= 2;
    let has_prob = body.width >= 3;
    let git_x = body.right().saturating_sub(2);
    let prob_x = body.right().saturating_sub(3);

    for i in 0..usize::from(body.height) {
        let y = body.y + i as u16;
        let cell = v.track.get(i).copied().unwrap_or_default();

        if has_prob {
            if let Some(sev) = cell.problem {
                put(buf, prob_x, y, "•", st(severity_color(sev, &c), c.bg), prob_x + 1);
            }
        }
        if has_git {
            if let Some(git) = cell.git {
                put(buf, git_x, y, glyphs::GIT_BAR, st(git_color(git, &c), c.bg), git_x + 1);
            }
        }
        if cell.thumb {
            put(buf, sb_x, y, glyphs::SCROLL_THUMB, st(sb_fg, c.bg), sb_x + 1);
        }
    }

    cx.hit(sb_rect, HitTarget::EditorScrollbar);
}

pub(crate) fn render(buf: &mut Buffer, area: Rect, v: &EditorView, cx: &mut Cx) {
    let c = cx.c;
    fill(buf, area, c.bg);
    if area.width == 0 || area.height == 0 {
        cx.hits.viewports.editor_text = Rect::new(area.x, area.y, 0, 0);
        return;
    }

    let body = if let Some(notice) = &v.notice {
        if !notice.is_empty() && area.height >= 2 {
            render_notice(buf, Rect::new(area.x, area.y, area.width, 1), notice, &c);
            Rect::new(area.x, area.y + 1, area.width, area.height - 1)
        } else {
            area
        }
    } else {
        area
    };

    let gutter_w = 1 + v.number_width + u16::from(v.fold_column) + 1;
    let text = text_rect(body, v.number_width, v.fold_column);
    cx.hits.viewports.editor_text = text;

    let hscroll = if v.wrap { 0 } else { v.hscroll };
    let eff_cursor_style = match v.vim_mode {
        Some(VimMode::Normal | VimMode::Visual) => CursorStyle::Block,
        Some(VimMode::Insert) => CursorStyle::Line,
        None => v.cursor_style,
    };

    let row_count = v.rows.len().min(usize::from(body.height));
    for (row_idx, row) in v.rows.iter().take(row_count).enumerate() {
        let y = body.y + row_idx as u16;
        let is_text = matches!(row.kind, EditorRowKind::Text);
        let row_bg = if row.current_line && is_text { c.current_line } else { c.bg };

        // Fill gutter + text background (tracks remain `c.bg`).
        let paint_w = body.width.saturating_sub(3.min(body.width));
        if paint_w > 0 && row_bg != c.bg {
            fill(buf, Rect::new(body.x, y, paint_w, 1), row_bg);
        }

        let g_rect = Rect::new(body.x, y, gutter_w.min(body.width), 1);
        draw_gutter(buf, body.x, y, g_rect.right(), row, v.number_width, v.fold_column, row_bg, cx);
        cx.hit(g_rect, HitTarget::EditorGutter(row_idx));

        match &row.kind {
            EditorRowKind::Text => {
                let caret_col = v.cursor.and_then(|(r, col)| (r == row_idx).then_some(col));
                let caret_virt = draw_text_row(
                    buf,
                    text,
                    y,
                    row,
                    v.tab_size,
                    hscroll,
                    row_bg,
                    caret_col,
                    cx,
                );
                if let Some(cv) = caret_virt {
                    let view_end = hscroll.saturating_add(usize::from(text.width));
                    if cv >= hscroll && cv < view_end {
                        let cx_pos = text.x + (cv - hscroll) as u16;
                        let pos = Position::new(cx_pos, y);
                        cx.caret = Some(pos);
                        cx.cursor = Some(pos);
                        cx.cursor_style = eff_cursor_style;
                        match eff_cursor_style {
                            CursorStyle::Block => caret_cell(buf, cx_pos, y, &c),
                            CursorStyle::Underline => {
                                if let Some(cell) = buf.cell_mut((cx_pos, y)) {
                                    cell.modifier.insert(Modifier::UNDERLINED);
                                }
                            }
                            CursorStyle::Line => {}
                        }
                    }
                }
            }
            EditorRowKind::Card { tone, part } => {
                draw_card_row(buf, text, y, *tone, part, &c);
            }
            EditorRowKind::Filler => {}
        }
    }

    draw_tracks(buf, body, v, cx);
    cx.hit(text, HitTarget::EditorText);
}

pub(crate) fn render_preview(buf: &mut Buffer, area: Rect, p: &PreviewState, cx: &mut Cx) {
    let c = cx.c;
    if area.width == 0 || area.height == 0 {
        cx.hits.viewports.page_list = 0;
        return;
    }

    match p {
        PreviewState::File(v) => {
            let name = v
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| v.path.display().to_string());
            let full_hints = " preview · Enter opens · Space closes ";
            let hints = if usize::from(area.width) >= full_hints.len() + 12 {
                full_hints
            } else {
                " preview · Esc "
            };
            let title_room = usize::from(area.width).saturating_sub(width(hints) as usize + 2);
            let title = format!(" {}", cut(&name, title_room));
            page_bar(buf, area, &title, hints, &c);
            if area.height > 1 {
                let body = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
                render(buf, body, v, cx);
            }
        }
        PreviewState::Dir { path, entries, scroll } => {
            fill(buf, area, c.solid_bg);
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let full_hints = " preview · → opens · Space closes ";
            let hints = if usize::from(area.width) >= full_hints.len() + 12 {
                full_hints
            } else {
                " preview · Esc "
            };
            let title_room = usize::from(area.width).saturating_sub(width(hints) as usize + 2);
            let title = format!(" {}", cut(&name, title_room));
            page_bar(buf, area, &title, hints, &c);

            let body = Rect::new(area.x, area.y + 1, area.width, area.height.saturating_sub(1));
            cx.hits.viewports.page_list = body.height;
            if body.height == 0 {
                return;
            }
            if entries.is_empty() {
                put(buf, body.x + 2, body.y, "Empty folder", st(c.dim, c.solid_bg), body.right());
                return;
            }
            let range = window(entries.len(), *scroll, usize::from(body.height));
            for (vis, idx) in range.enumerate() {
                let entry = &entries[idx];
                let y = body.y + vis as u16;
                let mut x = body.x + 2;
                let glyph: &str = if let Some(icons) = &cx.t.icons {
                    icon_ref(icons, &entry.name, entry.is_dir, false).glyph.as_str()
                } else if entry.is_dir {
                    glyphs::DIR_CLOSED
                } else {
                    " "
                };
                let gfg = if entry.is_dir { c.folder } else { c.dim };
                x = put(buf, x, y, glyph, st(gfg, c.solid_bg), body.right());
                x = put(buf, x, y, " ", st(c.text, c.solid_bg), body.right());
                let suffix = if entry.symlink {
                    format!(" {}", glyphs::SYMLINK)
                } else if entry.is_dir {
                    "/".to_string()
                } else {
                    String::new()
                };
                let room = usize::from(body.right().saturating_sub(x));
                let display = format!("{}{}", entry.name, suffix);
                let shown = cut(&display, room);
                let nstyle = if entry.is_dir {
                    bold(st(c.folder, c.solid_bg))
                } else {
                    st(c.text, c.solid_bg)
                };
                put(buf, x, y, &shown, nstyle, body.right());
                cx.hit(Rect::new(body.x, y, body.width, 1), HitTarget::PageRow(idx));
            }
        }
    }
}

pub(crate) fn render_image(buf: &mut Buffer, area: Rect, path: &Path, note: &str, cx: &mut Cx) {
    let c = cx.c;
    fill(buf, area, c.bg);
    if area.width == 0 || area.height == 0 {
        return;
    }

    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let caption = if note.is_empty() {
        format!(" {name}")
    } else {
        format!(" {name} — {note}")
    };
    put(buf, area.x, area.y, &cut(&caption, usize::from(area.width)), st(c.dim, c.bg), area.right());

    if area.height < 5 || area.width < 12 {
        return;
    }

    let card_w = area.width.saturating_sub(4).clamp(12, 64).min(area.width);
    let inner_w = usize::from(card_w.saturating_sub(4)).max(1);
    let path_str = cut_left(&path.display().to_string(), inner_w);
    let mut lines: Vec<(String, Style)> = vec![
        (cut(&name, inner_w), bold(st(c.text, c.panel_bg))),
        (path_str, st(c.dim, c.panel_bg)),
    ];
    if !note.is_empty() {
        for wrapped in wrap_text(note, inner_w) {
            lines.push((wrapped, st(c.faint, c.panel_bg)));
        }
    }

    let max_body = usize::from(area.height.saturating_sub(4)).max(1);
    lines.truncate(max_body);
    let card_h = (lines.len() as u16 + 2).min(area.height.saturating_sub(1));
    let cx_left = area.x + (area.width - card_w) / 2;
    let cy_top = area.y + 1 + (area.height.saturating_sub(1).saturating_sub(card_h)) / 2;
    let card = Rect::new(cx_left, cy_top, card_w, card_h);
    rounded_box(buf, card, c.border, c.panel_bg, " Image ", st(c.dim, c.panel_bg));
    for (i, (text, style)) in lines.iter().enumerate() {
        let y = card.y + 1 + i as u16;
        if y >= card.bottom().saturating_sub(1) {
            break;
        }
        put(buf, card.x + 2, y, text, *style, card.right().saturating_sub(1));
    }
}
