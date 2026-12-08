//! Rendered markdown view (`Ctrl+Alt+M`).
//!
//! Ported from druk's `MarkdownView.tsx`: page header, windowed styled blocks
//! (headings, wrapped paragraphs, lists/checkboxes, quotes, syntax-highlighted
//! code blocks, tables, horizontal rules), and scrollbar.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use crate::types::{MarkdownBlock, MarkdownViewState, MdSpan, StyledLine, UiColors, glyphs};

use super::draw::{Cx, bold, fill, italic, page_bar, put, st, width, window};
use super::text::{char_width, cut_cow, display_width, fit};
use super::theme::syntax_style;

/// One pre-rendered visual line in the markdown document.
struct VisualLine {
    bg: Color,
    /// Optional left-edge block marker painted before the content (e.g. code padding).
    spans: Vec<(String, Style)>,
    /// Whether `bg` fills the full content width (code blocks).
    full_bg: bool,
}

impl VisualLine {
    fn blank(bg: Color) -> Self {
        VisualLine { bg, spans: Vec::new(), full_bg: false }
    }
}

fn span_style(span: &MdSpan, base: Style, bg: Color, cx: &Cx) -> Style {
    let mut s = base.bg(bg);
    if span.style.code {
        let raw = syntax_style(cx.t, "markup.raw");
        if let Some(fg) = raw.fg {
            s = s.fg(fg);
        }
        s = s.bg(cx.c.panel_bg);
    }
    if span.style.link {
        let lnk = syntax_style(cx.t, "markup.link");
        s = s.fg(lnk.fg.unwrap_or(cx.c.accent)).add_modifier(Modifier::UNDERLINED);
    }
    if span.style.bold {
        s = s.add_modifier(Modifier::BOLD);
    }
    if span.style.italic {
        s = s.add_modifier(Modifier::ITALIC);
    }
    if span.style.strike {
        s = s.add_modifier(Modifier::CROSSED_OUT);
    }
    s
}

/// Word-wrap a sequence of `MdSpan`s into visual lines with a `first_prefix` on line 0
/// and a `cont_prefix` on continuation lines.
#[allow(clippy::too_many_arguments)]
fn wrap_md_spans(
    spans: &[MdSpan],
    base_style: Style,
    bg: Color,
    max_width: usize,
    first_prefix: Vec<(String, Style)>,
    cont_prefix: Vec<(String, Style)>,
    cx: &Cx,
) -> Vec<VisualLine> {
    let max_width = max_width.max(1);
    let prefix_w = |p: &[(String, Style)]| -> usize {
        p.iter().map(|(s, _)| display_width(s, 1)).sum()
    };

    // Tokenize spans into runs of non-whitespace words and single spaces so wrapping
    // preserves inline styles across word boundaries.
    let mut tokens: Vec<(String, Style, bool)> = Vec::new();
    for sp in spans {
        let style = span_style(sp, base_style, bg, cx);
        let text = if sp.text.is_empty() {
            sp.url.as_deref().unwrap_or("")
        } else {
            sp.text.as_str()
        };
        if sp.style.code {
            // Keep inline code together unless it exceeds line width.
            let padded = format!(" {text} ");
            tokens.push((padded, style, false));
            continue;
        }
        let mut cur = String::new();
        let mut in_ws: Option<bool> = None;
        for ch in text.chars() {
            let ws = ch.is_whitespace();
            if in_ws == Some(ws) {
                if ws {
                    // Collapse consecutive spaces into one.
                    continue;
                }
                cur.push(ch);
            } else {
                if !cur.is_empty() {
                    tokens.push((std::mem::take(&mut cur), style, in_ws == Some(true)));
                }
                cur.push(if ws { ' ' } else { ch });
                in_ws = Some(ws);
            }
        }
        if !cur.is_empty() {
            tokens.push((cur, style, in_ws == Some(true)));
        }
    }

    let mut out: Vec<VisualLine> = Vec::new();
    let mut cur_spans = first_prefix;
    let mut used = prefix_w(&cur_spans);
    let cont_w = prefix_w(&cont_prefix);

    let push_line = |out: &mut Vec<VisualLine>, spans: &mut Vec<(String, Style)>, used: &mut usize| {
        out.push(VisualLine { bg, spans: std::mem::take(spans), full_bg: false });
        *spans = cont_prefix.clone();
        *used = cont_w;
    };

    for (tok, style, is_ws) in tokens {
        let tw = display_width(&tok, 1);
        if is_ws {
            // Don't put leading whitespace at the start of a wrapped line.
            if used == cont_w && !out.is_empty() {
                continue;
            }
            if used + tw <= max_width {
                cur_spans.push((tok, style));
                used += tw;
            } else {
                push_line(&mut out, &mut cur_spans, &mut used);
            }
            continue;
        }

        if used + tw <= max_width {
            cur_spans.push((tok, style));
            used += tw;
            continue;
        }

        // Move to a new line if we already have content on this line.
        let line_start_w = if out.is_empty() {
            // At least prefix is already placed; break only if we drew something past prefix.
            used > cont_w
        } else {
            used > cont_w
        };
        if line_start_w && cont_w + tw <= max_width {
            push_line(&mut out, &mut cur_spans, &mut used);
            cur_spans.push((tok, style));
            used += tw;
            continue;
        }

        // Hard-split a token that is wider than a single line.
        let avail_first = max_width.saturating_sub(used);
        if avail_first == 0 && line_start_w {
            push_line(&mut out, &mut cur_spans, &mut used);
        }
        let mut chunk = String::new();
        let mut cw = 0usize;
        for ch in tok.chars() {
            let w = if ch == '\t' { 1 } else { char_width(ch) };
            let limit = max_width.saturating_sub(used).max(1);
            if cw + w > limit && !chunk.is_empty() {
                cur_spans.push((std::mem::take(&mut chunk), style));
                used += cw;
                cw = 0;
                push_line(&mut out, &mut cur_spans, &mut used);
            }
            chunk.push(ch);
            cw += w;
        }
        if !chunk.is_empty() {
            cur_spans.push((chunk, style));
            used += cw;
        }
    }

    if !cur_spans.is_empty() || out.is_empty() {
        out.push(VisualLine { bg, spans: cur_spans, full_bg: false });
    }
    out
}

fn render_code_line(line: &StyledLine, max_width: usize, cx: &Cx) -> VisualLine {
    let bg = cx.c.panel_bg;
    let pad = "  ";
    let mut out_spans: Vec<(String, Style)> = vec![(pad.to_string(), st(cx.c.text, bg))];
    let mut used = 2usize;

    let chars: Vec<char> = line.text.chars().collect();
    let mut char_styles = vec![st(cx.c.text, bg); chars.len()];
    for sp in &line.spans {
        let s = sp.start.min(chars.len());
        let e = sp.end.min(chars.len());
        if s >= e {
            continue;
        }
        let syn = syntax_style(cx.t, &sp.group).bg(bg);
        for st_cell in &mut char_styles[s..e] {
            *st_cell = syn;
        }
    }

    let mut run = String::new();
    let mut run_style: Option<Style> = None;
    for (ci, &ch) in chars.iter().enumerate() {
        let (piece, w) = if ch == '\t' {
            ("  ".to_string(), 2)
        } else {
            (ch.to_string(), char_width(ch))
        };
        if used + w > max_width {
            break;
        }
        let st_cur = char_styles[ci];
        if run_style == Some(st_cur) {
            run.push_str(&piece);
        } else {
            if let Some(prev) = run_style {
                if !run.is_empty() {
                    out_spans.push((std::mem::take(&mut run), prev));
                }
            }
            run = piece;
            run_style = Some(st_cur);
        }
        used += w;
    }
    if let Some(prev) = run_style {
        if !run.is_empty() {
            out_spans.push((run, prev));
        }
    }

    VisualLine { bg, spans: out_spans, full_bg: true }
}

fn render_table(header: &[String], rows: &[Vec<String>], max_width: usize, c: &UiColors) -> Vec<VisualLine> {
    let cols = header
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if cols == 0 {
        return Vec::new();
    }

    let mut widths = vec![1usize; cols];
    for (i, cell) in header.iter().enumerate() {
        widths[i] = widths[i].max(display_width(cell, 1));
    }
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i < cols {
                widths[i] = widths[i].max(display_width(cell, 1));
            }
        }
    }

    // Shrink widest columns until the table fits in `max_width`.
    let sep_total = 3 * cols.saturating_sub(1);
    let budget = max_width.saturating_sub(sep_total).max(cols);
    while widths.iter().sum::<usize>() > budget {
        if let Some((idx, &max_w)) = widths.iter().enumerate().max_by_key(|&(_, w)| w) {
            if max_w <= 1 {
                break;
            }
            widths[idx] -= 1;
        } else {
            break;
        }
    }

    let bg = c.solid_bg;
    let border_st = st(c.border, bg);
    let mut out = Vec::new();

    // Header row.
    if !header.is_empty() {
        let mut hspans = Vec::new();
        for (i, &w) in widths.iter().enumerate() {
            if i > 0 {
                hspans.push((" │ ".to_string(), border_st));
            }
            let text = header.get(i).map(String::as_str).unwrap_or("");
            hspans.push((fit(text, w), bold(st(c.text, bg))));
        }
        out.push(VisualLine { bg, spans: hspans, full_bg: false });

        // Separator row.
        let mut sep = String::new();
        for (i, &w) in widths.iter().enumerate() {
            if i > 0 {
                sep.push_str("─┼─");
            }
            for _ in 0..w {
                sep.push('─');
            }
        }
        out.push(VisualLine { bg, spans: vec![(sep, border_st)], full_bg: false });
    }

    // Data rows.
    for row in rows {
        let mut rspans = Vec::new();
        for (i, &w) in widths.iter().enumerate() {
            if i > 0 {
                rspans.push((" │ ".to_string(), border_st));
            }
            let text = row.get(i).map(String::as_str).unwrap_or("");
            rspans.push((fit(text, w), st(c.text, bg)));
        }
        out.push(VisualLine { bg, spans: rspans, full_bg: false });
    }

    out
}

fn flatten_blocks(blocks: &[MarkdownBlock], max_width: usize, limit: usize, cx: &Cx) -> (Vec<VisualLine>, usize) {
    let c = &cx.c;
    let bg = c.solid_bg;
    let mut lines: Vec<VisualLine> = Vec::new();

    for (bi, block) in blocks.iter().enumerate() {
        if lines.len() >= limit {
            let remaining = blocks.len().saturating_sub(bi);
            let total_est = lines.len().saturating_add(remaining);
            return (lines, total_est);
        }
        match block {
            MarkdownBlock::Heading { level, spans } => {
                let h_syn = syntax_style(cx.t, "markup.heading");
                let h_fg = match level {
                    1 => h_syn.fg.unwrap_or(c.accent),
                    2 => c.accent,
                    _ => c.text,
                };
                let base = bold(st(h_fg, bg));
                let prefix = if *level >= 3 {
                    let hashes = "#".repeat(usize::from((*level).min(6)));
                    vec![(format!("{hashes} "), st(c.faint, bg))]
                } else {
                    Vec::new()
                };
                let cont = if *level >= 3 {
                    vec![(" ".repeat(usize::from((*level).min(6)) + 1), st(c.faint, bg))]
                } else {
                    Vec::new()
                };
                lines.extend(wrap_md_spans(spans, base, bg, max_width, prefix, cont, cx));
                if *level == 1 {
                    let rule_w = max_width.min(60);
                    lines.push(VisualLine {
                        bg,
                        spans: vec![("─".repeat(rule_w), st(c.border, bg))],
                        full_bg: false,
                    });
                }
            }
            MarkdownBlock::Paragraph(spans) => {
                lines.extend(wrap_md_spans(
                    spans,
                    st(c.text, bg),
                    bg,
                    max_width,
                    Vec::new(),
                    Vec::new(),
                    cx,
                ));
            }
            MarkdownBlock::ListItem { depth, ordered, checked, spans } => {
                let indent = "  ".repeat((*depth).min(8));
                let list_fg = syntax_style(cx.t, "markup.list").fg.unwrap_or(c.accent);
                let (marker, marker_fg) = if let Some(done) = checked {
                    if *done {
                        (format!("[{}] ", glyphs::CHECK), c.git_added)
                    } else {
                        ("[ ] ".to_string(), c.dim)
                    }
                } else if let Some(n) = ordered {
                    (format!("{n}. "), list_fg)
                } else {
                    let bullet = match depth % 3 {
                        0 => "• ",
                        1 => "◦ ",
                        _ => "▪ ",
                    };
                    (bullet.to_string(), list_fg)
                };
                let cont_indent = " ".repeat(indent.len() + display_width(&marker, 1));
                let first_prefix = vec![
                    (indent, st(c.text, bg)),
                    (marker, st(marker_fg, bg)),
                ];
                let cont_prefix = vec![(cont_indent, st(c.text, bg))];
                lines.extend(wrap_md_spans(
                    spans,
                    st(c.text, bg),
                    bg,
                    max_width,
                    first_prefix,
                    cont_prefix,
                    cx,
                ));
            }
            MarkdownBlock::Quote(spans) => {
                let q_fg = syntax_style(cx.t, "markup.quote").fg.unwrap_or(c.dim);
                let prefix = vec![("│ ".to_string(), st(c.accent, bg))];
                lines.extend(wrap_md_spans(
                    spans,
                    italic(st(q_fg, bg)),
                    bg,
                    max_width,
                    prefix.clone(),
                    prefix,
                    cx,
                ));
            }
            MarkdownBlock::Code { lang, lines: code_lines } => {
                let cbg = c.panel_bg;
                if let Some(l) = lang.as_deref().filter(|l| !l.is_empty()) {
                    let label = format!("  {}", cut_cow(l, max_width.saturating_sub(2)));
                    lines.push(VisualLine {
                        bg: cbg,
                        spans: vec![(label, st(c.dim, cbg))],
                        full_bg: true,
                    });
                }
                if code_lines.is_empty() {
                    lines.push(VisualLine { bg: cbg, spans: Vec::new(), full_bg: true });
                } else {
                    for cl in code_lines {
                        lines.push(render_code_line(cl, max_width, cx));
                    }
                }
            }
            MarkdownBlock::Table { header, rows } => {
                lines.extend(render_table(header, rows, max_width, c));
            }
            MarkdownBlock::Rule => {
                lines.push(VisualLine {
                    bg,
                    spans: vec![("─".repeat(max_width), st(c.border, bg))],
                    full_bg: false,
                });
            }
            MarkdownBlock::Blank => {
                lines.push(VisualLine::blank(bg));
            }
        }
    }

    let total = lines.len();
    (lines, total)
}

fn draw_scrollbar(buf: &mut Buffer, body: Rect, total: usize, scroll: usize, c: &UiColors) {
    let h = usize::from(body.height);
    if total <= h || body.width == 0 || h == 0 {
        return;
    }
    let thumb = ((h * h) / total).max(1).min(h);
    let max_scroll = total.saturating_sub(h);
    let top = (scroll.min(max_scroll) * (h - thumb)).checked_div(max_scroll).unwrap_or(0);
    let sx = body.right() - 1;
    for i in 0..h {
        if i >= top && i < top + thumb {
            let y = body.y + i as u16;
            put(buf, sx, y, glyphs::SCROLL_THUMB, st(c.scrollbar, c.solid_bg), sx + 1);
        }
    }
}

pub(crate) fn render(buf: &mut Buffer, area: Rect, s: &MarkdownViewState, cx: &mut Cx) {
    let c = cx.c;
    fill(buf, area, c.solid_bg);
    if area.width == 0 || area.height == 0 {
        cx.hits.viewports.page_list = 0;
        return;
    }

    let full_hints = " rendered · Tab source · ↑↓ scroll ";
    let compact_hints = " Tab source ";
    let room = usize::from(area.width).saturating_sub(width(&s.name) as usize + 4);
    let hints = if full_hints.len() <= room {
        full_hints
    } else {
        compact_hints
    };
    let title_room = usize::from(area.width).saturating_sub(width(hints) as usize + 2);
    let title = format!(" {}", cut_cow(&s.name, title_room));
    page_bar(buf, area, &title, hints, &c);

    let body = Rect::new(area.x, area.y + 1, area.width, area.height.saturating_sub(1));
    cx.hits.viewports.page_list = body.height;
    if body.height == 0 {
        return;
    }

    if s.blocks.is_empty() {
        let pad_x = body.x.saturating_add(2).min(body.right());
        put(buf, pad_x, body.y, "Empty document", st(c.dim, c.solid_bg), body.right());
        return;
    }

    let pad: u16 = if body.width >= 10 { 2 } else if body.width >= 4 { 1 } else { 0 };
    let content_x = body.x + pad;
    // Reserve right padding + 1 col for scrollbar when wide enough.
    let right_reserve = pad + u16::from(body.width > 4);
    let content_w = body.width.saturating_sub(pad + right_reserve).max(1);
    let content_right = (content_x + content_w).min(body.right());

    let limit = s.scroll.saturating_add(usize::from(body.height)).saturating_add(1);
    let (lines, total_est) = flatten_blocks(&s.blocks, usize::from(content_w), limit, cx);
    let range = window(lines.len(), s.scroll, usize::from(body.height));
    let start = range.start;

    for (vis, idx) in range.enumerate() {
        let line = &lines[idx];
        let y = body.y + vis as u16;
        if line.full_bg {
            fill(buf, Rect::new(content_x, y, content_right.saturating_sub(content_x), 1), line.bg);
        }
        let mut x = content_x;
        for (text, style) in &line.spans {
            x = put(buf, x, y, text, *style, content_right);
        }
    }

    draw_scrollbar(buf, body, total_est, start, &c);
}
