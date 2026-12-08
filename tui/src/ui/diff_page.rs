//! Diff page (inline & side-by-side diffs, file headers, hunks, word highlights, gaps).
//!
//! Ported from druk's `DiffPage.tsx`, `DiffBody.tsx`, `DiffHeading.tsx`, `diffRows.ts`.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use crate::types::{
    DiffLayout, DiffLine, DiffLineKind, DiffPageState, DiffRow, FileStatus, HitTarget, UiColors,
    WordSpan,
};

use super::draw::{Cx, bold, fill, follow, put, put_right, put_spans, st, width, window};
use super::text::{char_width, cut_cow, cut_left};
use super::theme::blend;

/// Hatch glyph used for empty split-diff cells (druk's `HATCH`).
const HATCH: &str = "╱";
const KEY_GAP: &str = "   ";

/// Key hint entry for the diff heading row.
#[derive(Clone)]
struct DiffKey {
    key: String,
    label: String,
    value: Option<String>,
    rank: usize,
}

impl DiffKey {
    fn display_len(&self) -> usize {
        width(&self.key) as usize
            + if self.label.is_empty() { 0 } else { width(&self.label) as usize + 1 }
            + self.value.as_ref().map_or(0, |v| width(v) as usize + 1)
    }
}

fn row_keys_width(items: &[DiffKey]) -> usize {
    if items.is_empty() {
        return 0;
    }
    let gap = KEY_GAP.len();
    items.iter().map(DiffKey::display_len).sum::<usize>() + gap * (items.len() - 1)
}

/// druk's `fitKeys`: keys with a value drop their label first, then highest-rank keys drop
/// until the row fits `room` (never dropping the lowest-rank key).
fn fit_keys(items: Vec<DiffKey>, room: usize) -> Vec<DiffKey> {
    if row_keys_width(&items) <= room {
        return items;
    }
    let compact: Vec<DiffKey> = items
        .into_iter()
        .map(|mut item| {
            if item.value.is_some() {
                item.label.clear();
            }
            item
        })
        .collect();
    let mut total = row_keys_width(&compact);
    let mut dropped = vec![false; compact.len()];
    let mut order: Vec<usize> = (0..compact.len()).collect();
    order.sort_by(|&a, &b| compact[b].rank.cmp(&compact[a].rank));
    for (dropped_count, idx) in order.into_iter().enumerate() {
        if total <= room || dropped_count + 1 >= compact.len() {
            break;
        }
        dropped[idx] = true;
        total = total.saturating_sub(compact[idx].display_len() + KEY_GAP.len());
    }
    compact
        .into_iter()
        .enumerate()
        .filter_map(|(i, item)| (!dropped[i]).then_some(item))
        .collect()
}

fn build_keys(s: &DiffPageState) -> Vec<DiffKey> {
    let mut items = vec![
        DiffKey { key: "Tab".into(), label: "next file".into(), value: None, rank: 1 },
        DiffKey { key: "Enter".into(), label: "open".into(), value: None, rank: 2 },
        DiffKey { key: "←→".into(), label: "fold".into(), value: None, rank: 9 },
        DiffKey { key: "][".into(), label: "hunk".into(), value: None, rank: 4 },
        DiffKey {
            key: "w".into(),
            label: "wrap".into(),
            value: Some(if s.wrap { "on".into() } else { "off".into() }),
            rank: 12,
        },
    ];
    for (i, (k, l)) in s.keys.iter().enumerate() {
        items.push(DiffKey { key: k.clone(), label: l.clone(), value: None, rank: 5 + i });
    }
    items.push(DiffKey {
        key: "s".into(),
        label: "layout".into(),
        value: Some(match s.layout {
            DiffLayout::Inline => "inline".into(),
            DiffLayout::Split => "side-by-side".into(),
        }),
        rank: 3,
    });
    let esc_label = if s.esc_label.is_empty() { "close" } else { &s.esc_label };
    items.push(DiffKey { key: "Esc".into(), label: esc_label.into(), value: None, rank: 0 });
    items
}

fn status_color(status: FileStatus, c: &UiColors) -> Color {
    match status {
        FileStatus::Added | FileStatus::Untracked => c.git_added,
        FileStatus::Deleted => c.git_deleted,
        FileStatus::Modified => c.git_modified,
    }
}

fn status_label(status: FileStatus) -> Option<&'static str> {
    match status {
        FileStatus::Added | FileStatus::Untracked => Some("new"),
        FileStatus::Deleted => Some("deleted"),
        FileStatus::Modified => None,
    }
}

/// druk's `tint(color, amount)` = `blend(solid_bg, color, amount)`.
fn tint(c: &UiColors, color: Color, amount: f32) -> Color {
    blend(c.solid_bg, color, amount)
}

/// Compute aggregate (file_count, added, removed) from `FileHeader` rows.
fn aggregate_stats(rows: &[DiffRow]) -> (usize, usize, usize) {
    let mut files = 0;
    let mut adds = 0;
    let mut dels = 0;
    for r in rows {
        if let DiffRow::FileHeader { added, removed, .. } = r {
            files += 1;
            adds += added;
            dels += removed;
        }
    }
    (files, adds, dels)
}

/// Compute digit width for line-number gutters (clamped to 3..=6).
fn number_width(rows: &[DiffRow]) -> usize {
    let mut max_no = 0usize;
    let mut check = |line: &DiffLine| {
        if let Some(n) = line.old_no {
            max_no = max_no.max(n);
        }
        if let Some(n) = line.new_no {
            max_no = max_no.max(n);
        }
    };
    for r in rows {
        match r {
            DiffRow::Line { line, .. } => check(line),
            DiffRow::Split { left, right, .. } => {
                if let Some(l) = left {
                    check(l);
                }
                if let Some(r) = right {
                    check(r);
                }
            }
            _ => {}
        }
    }
    let digits = if max_no == 0 { 1 } else { max_no.ilog10() as usize + 1 };
    digits.clamp(3, 6)
}

/// A wrapped visual slice of a diff line, carrying starting char index so `WordSpan` matches.
struct WrapSlice {
    text: String,
    char_start: usize,
}

/// Fast zero-allocation count of visual wrapped rows for `text` in `max_cols`.
fn wrap_row_count(text: &str, max_cols: usize) -> usize {
    if max_cols == 0 || text.is_empty() {
        return 1;
    }
    if text.is_ascii() {
        let len = text.len();
        return len.div_ceil(max_cols).max(1);
    }
    let mut rows = 1usize;
    let mut used = 0usize;
    for ch in text.chars() {
        let w = if ch == '\t' { 1 } else { char_width(ch).max(1) };
        if used + w > max_cols && used > 0 {
            rows += 1;
            used = w;
        } else {
            used += w;
        }
    }
    rows
}

fn wrap_line_chars(text: &str, max_cols: usize) -> Vec<WrapSlice> {
    if max_cols == 0 {
        return vec![WrapSlice { text: text.to_string(), char_start: 0 }];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_start = 0usize;
    let mut used = 0usize;
    for (ci, ch) in text.chars().enumerate() {
        let ch = if ch == '\t' { ' ' } else { ch };
        let w = char_width(ch).max(1);
        if used + w > max_cols && !cur.is_empty() {
            out.push(WrapSlice { text: std::mem::take(&mut cur), char_start: cur_start });
            cur_start = ci;
            used = 0;
        }
        cur.push(ch);
        used += w;
    }
    out.push(WrapSlice { text: cur, char_start: cur_start });
    out
}

fn in_word_spans(char_idx: usize, words: &[WordSpan]) -> bool {
    words.iter().any(|w| char_idx >= w.start && char_idx < w.end)
}

/// Draw a single visual slice of diff text with base `content_bg` and stronger `word_bg` for `words`.
#[allow(clippy::too_many_arguments)]
fn draw_diff_text_raw(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    max_x: u16,
    text: &str,
    char_start: usize,
    words: &[WordSpan],
    fg: Color,
    content_bg: Color,
    word_bg: Color,
) {
    if x >= max_x || y < buf.area.top() || y >= buf.area.bottom() {
        return;
    }
    if words.is_empty() {
        put(buf, x, y, text, st(fg, content_bg), max_x);
        return;
    }
    let mut cx = x;
    for (offset, ch) in text.chars().enumerate() {
        let ch = if ch == '\t' { ' ' } else { ch };
        let w = char_width(ch) as u16;
        if w == 0 {
            continue;
        }
        if cx + w > max_x {
            break;
        }
        let bg = if in_word_spans(char_start + offset, words) { word_bg } else { content_bg };
        let mut tmp = [0u8; 4];
        cx = put(buf, cx, y, ch.encode_utf8(&mut tmp), st(fg, bg), max_x);
    }
}

fn line_colors(kind: DiffLineKind, selected: bool, c: &UiColors) -> (Color, Color, Color, &'static str, Color) {
    match kind {
        DiffLineKind::Context => {
            let bg = if selected { c.tree_selected_bg } else { c.solid_bg };
            (bg, bg, bg, " ", c.gutter)
        }
        DiffLineKind::Added => {
            let gbg = tint(c, c.git_added, 0.28);
            let cbg = tint(c, c.git_added, 0.14);
            let wbg = tint(c, c.git_added, 0.36);
            let (gbg, cbg) = if selected {
                (blend(gbg, c.tree_selected_bg, 0.5), blend(cbg, c.tree_selected_bg, 0.35))
            } else {
                (gbg, cbg)
            };
            (gbg, cbg, wbg, "+", c.git_added)
        }
        DiffLineKind::Removed => {
            let gbg = tint(c, c.git_deleted, 0.28);
            let cbg = tint(c, c.git_deleted, 0.14);
            let wbg = tint(c, c.git_deleted, 0.36);
            let (gbg, cbg) = if selected {
                (blend(gbg, c.tree_selected_bg, 0.5), blend(cbg, c.tree_selected_bg, 0.35))
            } else {
                (gbg, cbg)
            };
            (gbg, cbg, wbg, "-", c.git_deleted)
        }
    }
}

fn render_heading(buf: &mut Buffer, area: Rect, s: &DiffPageState, c: &UiColors) -> u16 {
    let has_sub = s.subtitle.as_deref().is_some_and(|sub| !sub.is_empty());
    let desired_h: u16 = if has_sub { 3 } else { 2 };
    let h = desired_h.min(area.height);
    if h == 0 || area.width == 0 {
        return 0;
    }

    let bg = c.solid_bg;
    let left = area.x.saturating_add(1).min(area.right());
    let right = area.right().saturating_sub(1).max(left);
    let room = usize::from(right.saturating_sub(left));

    // Row 0: title (bold) + right-aligned aggregate stats or loading spinner.
    let y0 = area.y;
    let title_end = if s.loading {
        let spinner = "⠋ Loading…";
        put_right(buf, right, y0, spinner, st(c.dim, bg), left)
    } else {
        let (files, adds, dels) = aggregate_stats(&s.rows);
        if files > 0 || !s.rows.is_empty() {
            let del_s = format!("  −{dels}");
            let add_s = format!("  +{adds}");
            let file_s = format!("  {} {}", files, if files == 1 { "file" } else { "files" });
            let mut rx = put_right(buf, right, y0, &del_s, st(c.git_deleted, bg), left);
            rx = put_right(buf, rx, y0, &add_s, st(c.git_added, bg), left);
            put_right(buf, rx, y0, &file_s, st(c.dim, bg), left)
        } else {
            right
        }
    };
    let title_room = usize::from(title_end.saturating_sub(left));
    if title_room > 0 {
        let title_text = cut_cow(&s.title, title_room);
        put(buf, left, y0, &title_text, bold(st(c.text, bg)), title_end);
    }

    // Optional Row 1: subtitle (byline).
    let mut keys_y = y0 + 1;
    if has_sub && h >= 2 {
        if let Some(sub) = s.subtitle.as_deref() {
            let sub_text = cut_cow(sub, room);
            put(buf, left, y0 + 1, &sub_text, st(c.dim, bg), right);
        }
        keys_y = y0 + 2;
    }

    // Keys row (only if within allocated heading height).
    if keys_y < area.y + h {
        let fitted = fit_keys(build_keys(s), room);
        let mut x = left;
        for (i, item) in fitted.iter().enumerate() {
            if i > 0 {
                x = put(buf, x, keys_y, KEY_GAP, st(c.dim, bg), right);
            }
            x = put(buf, x, keys_y, &item.key, st(c.accent, bg), right);
            if !item.label.is_empty() {
                x = put(buf, x, keys_y, " ", st(c.faint, bg), right);
                x = put(buf, x, keys_y, &item.label, st(c.faint, bg), right);
            }
            if let Some(val) = &item.value {
                x = put(buf, x, keys_y, " ", st(c.dim, bg), right);
                x = put(buf, x, keys_y, val, st(c.dim, bg), right);
            }
        }
    }

    h
}

fn row_visual_height(row: &DiffRow, area_w: u16, nw: usize, wrap: bool) -> u16 {
    if !wrap || area_w == 0 {
        return 1;
    }
    match row {
        DiffRow::Line { line, .. } => {
            // Gutter: old_no + ' ' + new_no + ' ' + sign + ' '
            let gutter_w = (nw * 2 + 4) as u16;
            let content_w = usize::from(area_w.saturating_sub(gutter_w));
            wrap_row_count(&line.text, content_w).max(1) as u16
        }
        DiffRow::Split { left, right, .. } => {
            if area_w < 3 {
                return 1;
            }
            let left_w = (area_w - 1) / 2;
            let right_w = area_w - 1 - left_w;
            let gutter_w = (nw + 3) as u16;
            let lh = left
                .as_ref()
                .map_or(1, |l| wrap_row_count(&l.text, usize::from(left_w.saturating_sub(gutter_w))));
            let rh = right
                .as_ref()
                .map_or(1, |r| wrap_row_count(&r.text, usize::from(right_w.saturating_sub(gutter_w))));
            lh.max(rh).max(1) as u16
        }
        _ => 1,
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_file_header(
    buf: &mut Buffer,
    row_rect: Rect,
    rel: &str,
    old_rel: Option<&str>,
    status: FileStatus,
    added: usize,
    removed: usize,
    folded: bool,
    viewed: Option<bool>,
    selected: bool,
    cx: &Cx,
) {
    let c = &cx.c;
    let bg = if selected {
        c.tree_selected_bg
    } else if cx.hovered(row_rect) {
        c.hover_bg
    } else {
        c.solid_bar_bg
    };
    fill(buf, row_rect, bg);

    let y = row_rect.y;
    let right = row_rect.right();
    let mark_bg = if selected { c.accent } else { bg };
    let mut x = put(buf, row_rect.x, y, " ", st(mark_bg, mark_bg), right);

    let chevron = if folded { " ▸ " } else { " ▾ " };
    let sc = status_color(status, c);
    let mark_s = format!("{} ", status.mark());
    x = put_spans(buf, x, y, &[(chevron, st(c.dim, bg)), (&mark_s, st(sc, bg))], right);

    // Right side: optional viewed checkbox, optional status label, +N −M stats.
    let mut rx = right;
    if let Some(is_viewed) = viewed {
        let (vtext, vcol) = if is_viewed {
            (" [✓] viewed ", c.git_added)
        } else {
            (" [ ] viewed ", c.accent)
        };
        rx = put_right(buf, rx, y, vtext, st(vcol, bg), x);
    }
    if let Some(word) = status_label(status) {
        let lbl = format!(" {word} ");
        rx = put_right(buf, rx, y, &lbl, st(sc, bg), x);
    }
    let del_s = format!(" −{removed} ");
    let add_s = format!(" +{added}");
    rx = put_right(buf, rx, y, &del_s, st(c.git_deleted, bg), x);
    rx = put_right(buf, rx, y, &add_s, st(c.git_added, bg), x);

    // Path in the remaining room (left-truncated so filename stays visible).
    let path_room = usize::from(rx.saturating_sub(x));
    if path_room > 0 {
        let display = match old_rel {
            Some(old) if old != rel => format!("{old} → {rel}"),
            _ => rel.to_string(),
        };
        let shown = cut_left(&display, path_room);
        put(buf, x, y, &shown, st(c.text, bg), rx);
    }
}

fn draw_hunk_header(buf: &mut Buffer, row_rect: Rect, text: &str, selected: bool, c: &UiColors) {
    let bg = if selected { c.tree_selected_bg } else { tint(c, c.accent, 0.07) };
    fill(buf, row_rect, bg);
    let y = row_rect.y;
    let right = row_rect.right();
    // Split `@@ ... @@ scope` so the hunk range is dim and trailing scope is bright text.
    if let Some(rest) = text.strip_prefix("@@") {
        if let Some(end_at) = rest.find("@@") {
            let range_part = &text[..end_at + 4];
            let scope_part = &text[end_at + 4..];
            let x = put(buf, row_rect.x, y, "  ", st(c.dim, bg), right);
            let x = put(buf, x, y, range_part, st(c.dim, bg), right);
            if !scope_part.is_empty() {
                put(buf, x, y, scope_part, st(c.text, bg), right);
            }
            return;
        }
    }
    let x = put(buf, row_rect.x, y, "  ", st(c.dim, bg), right);
    put(buf, x, y, text, st(c.dim, bg), right);
}

#[allow(clippy::too_many_arguments)]
fn draw_inline_line(
    buf: &mut Buffer,
    area: Rect,
    y_start: u16,
    max_y: u16,
    line: &DiffLine,
    nw: usize,
    wrap: bool,
    selected: bool,
    c: &UiColors,
) -> u16 {
    if y_start >= max_y {
        return 1;
    }
    let (gbg, cbg, wbg, sign, sign_fg) = line_colors(line.kind, selected, c);
    let gutter_w = ((nw * 2 + 4) as u16).min(area.width);
    let content_x = area.x + gutter_w;
    let content_w = usize::from(area.right().saturating_sub(content_x));

    let draw_gutter = |buf: &mut Buffer, y: u16| {
        let old_s = line.old_no.map_or_else(|| " ".repeat(nw), |n| format!("{n:>nw$}"));
        let new_s = line.new_no.map_or_else(|| " ".repeat(nw), |n| format!("{n:>nw$}"));
        let gx = put(buf, area.x, y, &old_s, st(c.gutter, gbg), content_x);
        let gx = put(buf, gx, y, " ", st(c.gutter, gbg), content_x);
        let gx = put(buf, gx, y, &new_s, st(c.gutter, gbg), content_x);
        let gx = put(buf, gx, y, " ", st(c.gutter, gbg), content_x);
        put(buf, gx, y, sign, st(sign_fg, gbg), content_x);
    };

    if !wrap {
        fill(buf, Rect::new(area.x, y_start, gutter_w, 1), gbg);
        fill(buf, Rect::new(content_x, y_start, area.width - gutter_w, 1), cbg);
        draw_gutter(buf, y_start);
        draw_diff_text_raw(buf, content_x, y_start, area.right(), &line.text, 0, &line.words, c.text, cbg, wbg);
        return 1;
    }

    let slices = wrap_line_chars(&line.text, content_w);
    let mut drawn = 0u16;
    for (idx, slice) in slices.iter().enumerate() {
        let y = y_start + drawn;
        if y >= max_y {
            break;
        }
        fill(buf, Rect::new(area.x, y, gutter_w, 1), gbg);
        fill(buf, Rect::new(content_x, y, area.width - gutter_w, 1), cbg);
        if idx == 0 {
            draw_gutter(buf, y);
        }
        draw_diff_text_raw(buf, content_x, y, area.right(), &slice.text, slice.char_start, &line.words, c.text, cbg, wbg);
        drawn += 1;
    }
    drawn.max(1)
}

#[allow(clippy::too_many_arguments)]
fn draw_split_half(
    buf: &mut Buffer,
    x: u16,
    w: u16,
    y: u16,
    line: Option<&DiffLine>,
    slice_text: Option<(&str, usize)>,
    is_first: bool,
    is_left: bool,
    nw: usize,
    selected: bool,
    c: &UiColors,
) {
    if w == 0 || y < buf.area.top() || y >= buf.area.bottom() {
        return;
    }
    let right = x + w;
    let gutter_w = ((nw + 3) as u16).min(w);
    let content_x = x + gutter_w;

    let Some(line) = line else {
        let bg = if selected { c.tree_selected_bg } else { c.solid_bg };
        fill(buf, Rect::new(x, y, w, 1), bg);
        let hatch_fg = tint(c, c.dim, 0.35);
        let hs = st(hatch_fg, bg);
        for hx in content_x..right {
            put(buf, hx, y, HATCH, hs, hx + 1);
        }
        return;
    };

    let (gbg, cbg, wbg, sign, sign_fg) = line_colors(line.kind, selected, c);
    fill(buf, Rect::new(x, y, gutter_w, 1), gbg);
    fill(buf, Rect::new(content_x, y, w - gutter_w, 1), cbg);

    let Some((text, char_start)) = slice_text else {
        // Shorter half padding under a wrapped counterpart.
        let hatch_fg = tint(c, c.dim, 0.35);
        for hx in content_x..right {
            put(buf, hx, y, HATCH, st(hatch_fg, cbg), hx + 1);
        }
        return;
    };

    if is_first {
        let no = if is_left { line.old_no.or(line.new_no) } else { line.new_no.or(line.old_no) };
        let no_s = no.map_or_else(|| " ".repeat(nw), |n| format!("{n:>nw$}"));
        let gx = put(buf, x, y, &no_s, st(c.gutter, gbg), content_x);
        let gx = put(buf, gx, y, " ", st(c.gutter, gbg), content_x);
        put(buf, gx, y, sign, st(sign_fg, gbg), content_x);
    }

    draw_diff_text_raw(buf, content_x, y, right, text, char_start, &line.words, c.text, cbg, wbg);
}

#[allow(clippy::too_many_arguments)]
fn draw_split_line(
    buf: &mut Buffer,
    area: Rect,
    y_start: u16,
    max_y: u16,
    left: Option<&DiffLine>,
    right: Option<&DiffLine>,
    nw: usize,
    wrap: bool,
    selected: bool,
    c: &UiColors,
) -> u16 {
    if area.width < 3 || y_start >= max_y {
        let bg = if selected { c.tree_selected_bg } else { c.solid_bg };
        fill(buf, Rect::new(area.x, y_start, area.width, 1), bg);
        return 1;
    }
    let left_w = (area.width - 1) / 2;
    let div_x = area.x + left_w;
    let right_x = div_x + 1;
    let right_w = area.width - 1 - left_w;
    let gutter_w = (nw + 3) as u16;
    let div_style: Style = st(c.border, c.solid_bg);

    if !wrap {
        draw_split_half(
            buf,
            area.x,
            left_w,
            y_start,
            left,
            left.map(|l| (l.text.as_str(), 0)),
            true,
            true,
            nw,
            selected,
            c,
        );
        put(buf, div_x, y_start, "│", div_style, div_x + 1);
        draw_split_half(
            buf,
            right_x,
            right_w,
            y_start,
            right,
            right.map(|r| (r.text.as_str(), 0)),
            true,
            false,
            nw,
            selected,
            c,
        );
        return 1;
    }

    let left_slices = left.map(|l| wrap_line_chars(&l.text, usize::from(left_w.saturating_sub(gutter_w))));
    let right_slices = right.map(|r| wrap_line_chars(&r.text, usize::from(right_w.saturating_sub(gutter_w))));
    let total = left_slices.as_ref().map_or(1, Vec::len).max(right_slices.as_ref().map_or(1, Vec::len)).max(1);

    let mut drawn = 0u16;
    for idx in 0..total {
        let y = y_start + drawn;
        if y >= max_y {
            break;
        }
        draw_split_half(
            buf,
            area.x,
            left_w,
            y,
            left,
            left_slices.as_ref().and_then(|v| v.get(idx)).map(|s| (s.text.as_str(), s.char_start)),
            idx == 0,
            true,
            nw,
            selected,
            c,
        );
        put(buf, div_x, y, "│", div_style, div_x + 1);
        draw_split_half(
            buf,
            right_x,
            right_w,
            y,
            right,
            right_slices.as_ref().and_then(|v| v.get(idx)).map(|s| (s.text.as_str(), s.char_start)),
            idx == 0,
            false,
            nw,
            selected,
            c,
        );
        drawn += 1;
    }
    drawn.max(1)
}

pub(crate) fn render(buf: &mut Buffer, area: Rect, s: &DiffPageState, cx: &mut Cx) {
    let c = cx.c;
    fill(buf, area, c.solid_bg);
    if area.width == 0 || area.height == 0 {
        cx.hits.viewports.page_list = 0;
        return;
    }

    let heading_h = render_heading(buf, area, s, &c);
    let body = Rect::new(area.x, area.y + heading_h, area.width, area.height.saturating_sub(heading_h));
    cx.hits.viewports.page_list = body.height;
    if body.height == 0 {
        return;
    }

    if s.rows.is_empty() {
        let msg = if s.loading {
            "⠋ Loading…"
        } else if s.empty.is_empty() {
            "No file changes."
        } else {
            &s.empty
        };
        let y = if body.height > 1 { body.y + 1 } else { body.y };
        let x = body.x.saturating_add(2).min(body.right());
        put(buf, x, y, msg, st(c.dim, c.solid_bg), body.right());
        return;
    }

    let len = s.rows.len();
    let cur = s.cursor.min(len - 1);
    let mut start = follow(len, s.scroll, usize::from(body.height), cur);

    // Measure gutter digit width over the visible window (O(height) on huge diffs).
    let win_end = (start + usize::from(body.height) + 16).min(len);
    let nw = number_width(&s.rows[start..win_end]);

    if s.wrap && start < cur {
        // Single linear pass backwards from `cur` to keep `cur` visible within `body.height`.
        let mut used = row_visual_height(&s.rows[cur], body.width, nw, true);
        let mut best = cur;
        while best > start {
            let prev_h = row_visual_height(&s.rows[best - 1], body.width, nw, true);
            if used.saturating_add(prev_h) > body.height {
                break;
            }
            used += prev_h;
            best -= 1;
        }
        start = best;
    }

    let mut y = body.y;
    let range = if s.wrap { start..len } else { window(len, start, usize::from(body.height)) };

    for idx in range {
        if y >= body.bottom() {
            break;
        }
        let selected = idx == cur;
        let drawn = match &s.rows[idx] {
            DiffRow::FileHeader { rel, old_rel, status, added, removed, folded, viewed, .. } => {
                draw_file_header(
                    buf,
                    Rect::new(body.x, y, body.width, 1),
                    rel,
                    old_rel.as_deref(),
                    *status,
                    *added,
                    *removed,
                    *folded,
                    *viewed,
                    selected,
                    cx,
                );
                1
            }
            DiffRow::HunkHeader { text, .. } => {
                draw_hunk_header(buf, Rect::new(body.x, y, body.width, 1), text, selected, &c);
                1
            }
            DiffRow::Line { line, .. } => {
                draw_inline_line(buf, body, y, body.bottom(), line, nw, s.wrap, selected, &c)
            }
            DiffRow::Split { left, right, .. } => draw_split_line(
                buf,
                body,
                y,
                body.bottom(),
                left.as_ref(),
                right.as_ref(),
                nw,
                s.wrap,
                selected,
                &c,
            ),
            DiffRow::Gap { hidden, .. } => {
                let row_rect = Rect::new(body.x, y, body.width, 1);
                let bg = if selected { c.tree_selected_bg } else { tint(&c, c.accent, 0.07) };
                fill(buf, row_rect, bg);
                let label = format!(
                    "  ⋯ {} unchanged {}",
                    hidden,
                    if *hidden == 1 { "line" } else { "lines" }
                );
                put(buf, body.x, y, &label, st(c.dim, bg), body.right());
                1
            }
            DiffRow::Binary { .. } => {
                let row_rect = Rect::new(body.x, y, body.width, 1);
                let bg = if selected { c.tree_selected_bg } else { c.solid_bg };
                fill(buf, row_rect, bg);
                put(buf, body.x, y, "  Binary file not shown", st(c.dim, bg), body.right());
                1
            }
            DiffRow::Blank => {
                let row_rect = Rect::new(body.x, y, body.width, 1);
                let bg = if selected { c.tree_selected_bg } else { c.solid_bg };
                fill(buf, row_rect, bg);
                1
            }
        };
        cx.hit(Rect::new(body.x, y, body.width, drawn), HitTarget::PageRow(idx));
        y = y.saturating_add(drawn);
    }
}
