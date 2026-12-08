//! Commit graph page (git graph lanes, short OID, ref badges, subject, author, date).
//!
//! Ported from druk's `CommitGraphView.tsx` and `graphLanes.ts`.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::types::{CommitGraphState, HitTarget, UiColors};

use super::draw::{Cx, bold, fill, follow, page_bar, put, put_right, st, width, window};
use super::text::cut;

/// Minimum width to show author + date columns (druk's `WIDE`).
const WIDE: u16 = 64;
/// Author column cap (druk's `AUTHOR`).
const AUTHOR: usize = 14;
/// Columns reserved for the commit subject before ref badges may claim them.
const MIN_SUBJECT: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefKind {
    Head,
    Local,
    Remote,
    Tag,
}

struct RefChip {
    label: String,
    kind: RefKind,
}

fn lane_palette(c: &UiColors) -> [Color; 5] {
    [c.accent, c.git_added, c.dirty, c.git_deleted, c.dim]
}

fn glyph_for(ch: char) -> char {
    match ch {
        '*' => '●',
        '-' | '_' => '─',
        '/' => '╱',
        '\\' => '╲',
        '|' => '│',
        other => other,
    }
}

fn lane_at(column: usize, ch: char) -> usize {
    if matches!(ch, '/' | '\\' | '╱' | '╲') {
        column.div_ceil(2)
    } else {
        column / 2
    }
}

/// Colour each character of `graph` by its lane in `palette`, coalescing runs (druk's `laneSpans`).
fn lane_spans(graph: &str, palette: &[Color]) -> Vec<(String, Color)> {
    let mut spans: Vec<(String, Color)> = Vec::new();
    for (col, ch) in graph.chars().enumerate() {
        let color = palette[lane_at(col, ch) % palette.len()];
        let mapped = glyph_for(ch);
        if let Some(last) = spans.last_mut() {
            if ch == ' ' || last.1 == color {
                last.0.push(mapped);
                continue;
            }
        }
        spans.push((mapped.to_string(), color));
    }
    spans
}

fn chip_for(reference: &str, kind: Option<RefKind>) -> RefChip {
    const PREFIXES: &[(&str, RefKind)] = &[
        ("refs/heads/", RefKind::Local),
        ("refs/remotes/", RefKind::Remote),
        ("refs/tags/", RefKind::Tag),
    ];
    for &(prefix, named) in PREFIXES {
        if let Some(rest) = reference.strip_prefix(prefix) {
            return RefChip { label: rest.to_string(), kind: kind.unwrap_or(named) };
        }
    }
    let inferred = if reference.contains('/') { RefKind::Remote } else { RefKind::Local };
    RefChip { label: reference.to_string(), kind: kind.unwrap_or(inferred) }
}

/// Parse git decoration strings into typed ref chips (druk's `refChips`).
fn ref_chips(refs: &[String]) -> Vec<RefChip> {
    let mut chips = Vec::new();
    for r in refs {
        if r.ends_with("/HEAD") {
            continue;
        }
        if let Some(tag) = r.strip_prefix("tag: ") {
            chips.push(chip_for(tag, Some(RefKind::Tag)));
        } else if let Some(head) = r.strip_prefix("HEAD -> ") {
            chips.push(chip_for(head, Some(RefKind::Head)));
        } else if r == "HEAD" {
            chips.push(RefChip { label: "HEAD".into(), kind: RefKind::Head });
        } else {
            chips.push(chip_for(r, None));
        }
    }
    chips
}

fn ref_color(kind: RefKind, c: &UiColors) -> Color {
    match kind {
        RefKind::Head | RefKind::Local => c.git_added,
        RefKind::Remote => c.accent,
        RefKind::Tag => c.dirty,
    }
}

pub(crate) fn render(buf: &mut Buffer, area: Rect, s: &CommitGraphState, cx: &mut Cx) {
    let c = cx.c;
    fill(buf, area, c.solid_bg);
    if area.width == 0 || area.height == 0 {
        cx.hits.viewports.page_list = 0;
        return;
    }

    // Page title & hints bar.
    let esc_word = if s.esc_label.is_empty() { "close" } else { &s.esc_label };
    let esc = format!("Esc {esc_word}");
    let full = format!(" ↑↓ commit · Enter details · o remote · {esc} ");
    let short = format!(" Enter details · o remote · {esc} ");
    let tiny = format!(" Enter details · {esc} ");
    let commit_count = s.rows.iter().filter(|r| !r.oid.is_empty() || !r.short.is_empty()).count();
    let summary = if s.loading {
        "Loading the graph…".to_string()
    } else {
        format!("Commit graph · {commit_count} {}", if commit_count == 1 { "commit" } else { "commits" })
    };
    let min_title = width(&summary).max(20) + 2;
    let hints = if width(&full) + min_title <= area.width {
        full
    } else if width(&short) + min_title <= area.width {
        short
    } else if width(&tiny) + min_title <= area.width {
        tiny
    } else {
        String::new()
    };

    let title_room = usize::from(area.width.saturating_sub(width(&hints) + 1)).max(1);
    let title = format!(" {}", cut(&summary, title_room));
    page_bar(buf, area, &title, &hints, &c);

    let body = Rect::new(area.x, area.y + 1, area.width, area.height.saturating_sub(1));
    cx.hits.viewports.page_list = body.height;
    if body.height == 0 {
        return;
    }

    if s.rows.is_empty() {
        let msg = if s.loading { "Reading the history…" } else { "No commits in this repository." };
        let y = if body.height > 1 { body.y + 1 } else { body.y };
        let x = body.x.saturating_add(2).min(body.right());
        put(buf, x, y, msg, st(c.dim, c.solid_bg), body.right());
        return;
    }

    let palette = lane_palette(&c);
    let len = s.rows.len();
    let cur = s.cursor.min(len - 1);
    let start = follow(len, s.scroll, usize::from(body.height), cur);
    let range = window(len, start, usize::from(body.height));
    let wide = body.width >= WIDE;

    for (vis, idx) in range.enumerate() {
        let y = body.y + vis as u16;
        let row_rect = Rect::new(body.x, y, body.width, 1);
        let row = &s.rows[idx];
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

        let right = row_rect.right();
        let mut x = put(buf, row_rect.x, y, " ", st(c.dim, bg), right);

        for (span_text, color) in lane_spans(&row.graph, &palette) {
            x = put(buf, x, y, &span_text, st(color, bg), right);
        }

        let has_commit = !row.oid.is_empty() || !row.short.is_empty() || !row.subject.is_empty();
        if !has_commit {
            continue;
        }
        if !row.graph.is_empty() && !row.graph.ends_with(' ') {
            x = put(buf, x, y, " ", st(c.dim, bg), right);
        }

        if !row.short.is_empty() {
            x = put(buf, x, y, &row.short, st(c.faint, bg), right);
            x = put(buf, x, y, " ", st(c.faint, bg), right);
        }

        // Right-aligned author + date on wide panes.
        let subject_end = if wide && (!row.author.is_empty() || !row.date.is_empty()) {
            let meta = format!(" {} {} ", cut(&row.author, AUTHOR), row.date);
            put_right(buf, right, y, &meta, st(c.dim, bg), x)
        } else {
            right.saturating_sub(1).max(x)
        };

        let room = usize::from(subject_end.saturating_sub(x));
        let mut chip_budget = room.saturating_sub(MIN_SUBJECT);
        for chip in ref_chips(&row.refs) {
            let cw = width(&chip.label) as usize + 1;
            if cw > chip_budget {
                continue;
            }
            chip_budget -= cw;
            let mut style = st(ref_color(chip.kind, &c), bg);
            if chip.kind == RefKind::Head {
                style = bold(style);
            }
            x = put(buf, x, y, &chip.label, style, subject_end);
            x = put(buf, x, y, " ", st(c.dim, bg), subject_end);
        }

        let subj_room = usize::from(subject_end.saturating_sub(x));
        if subj_room > 0 {
            let subj = cut(&row.subject, subj_room);
            put(buf, x, y, &subj, st(c.text, bg), subject_end);
        }
    }
}
