//! Building the editor viewport: wrap, folds, scrolling, decorations → [`EditorView`].

use std::collections::HashMap;
use std::path::Path;

use unicode_width::UnicodeWidthChar;

use crate::editor::folds;
use crate::editor::textops::{char_len, is_blank, is_word_char, slice_chars};
use crate::editor::{Document, Highlighted};
use crate::types::{
    CardPart, CardTone, CursorPos, Decorations, EditorRow, EditorRowKind, EditorScroll, EditorView,
    GutterSign, LineChangeKind, Severity, SpanStyle, StyledSpan, TrackCell, ViewOptions, glyphs,
};

// ═══════════════════════════════════════════════════════════════════════════
// Public API
// ═══════════════════════════════════════════════════════════════════════════

/// Produce the visible rows for `doc` at `opts.width × opts.height`, adjusting `scroll`
/// so the caret stays visible (centring once when `scroll.center_pending`). Rows are
/// windowed: cost is O(visible rows), never O(file).
pub fn build_view(
    path: &Path,
    doc: &Document,
    highlights: Option<&Highlighted>,
    decorations: &Decorations,
    opts: &ViewOptions,
    scroll: &mut EditorScroll,
) -> EditorView {
    let tab = opts.tab_size.clamp(1, 16) as usize;
    let width = opts.width as usize;
    let height = opts.height as usize;
    let wrap = opts.wrap && width > 0;

    let fmap = FoldMap::build(doc);
    let vis_count = fmap.visible_count().max(1);

    let caret = doc.cursor();
    let caret_logical = doc.visible_anchor(caret.line);
    let caret_vis = fmap.logical_to_visible(caret_logical);

    // Clamp existing scroll into valid visible range.
    if scroll.top_line >= vis_count {
        scroll.top_line = vis_count - 1;
        scroll.top_segment = 0;
    }
    let top_seg_count = line_segment_count(doc, &fmap, scroll.top_line, width, tab, wrap);
    if scroll.top_segment >= top_seg_count {
        scroll.top_segment = top_seg_count.saturating_sub(1);
    }

    // Find which wrap segment holds the caret.
    let caret_segs = line_segments(doc.line(caret_logical), width, tab, wrap);
    let caret_seg = segment_for_col(&caret_segs, caret.col);

    // Adjust vertical scroll: explicit center_pending, or keep caret visible when focused
    // (unless detached via `scroll.free_scroll` from mouse-wheel / scrollbar dragging).
    if height > 0 {
        if scroll.center_pending {
            scroll.center_pending = false;
            scroll.free_scroll = false;
            let half = height / 2;
            let (tl, ts) = step_back_with_cards(
                doc,
                &fmap,
                decorations,
                caret_vis,
                caret_seg,
                half,
                width,
                tab,
                wrap,
            );
            scroll.top_line = tl;
            scroll.top_segment = ts;
        } else if opts.focused && !scroll.free_scroll {
            ensure_caret_visible(
                doc,
                &fmap,
                decorations,
                scroll,
                caret_vis,
                caret_seg,
                width,
                height,
                tab,
                wrap,
            );
        }

        // Clamp bottom scroll when scroll_past_end is false.
        if !opts.scroll_past_end {
            clamp_scroll_end(doc, &fmap, Some(decorations), scroll, width, height, tab, wrap);
        }
    } else {
        scroll.center_pending = false;
    }

    // Adjust horizontal scroll when wrap is off (skipped while free-scrolling).
    if wrap {
        scroll.hscroll = 0;
    } else if opts.focused && !scroll.free_scroll && width > 0 {
        let caret_cell = display_cell_column(doc.line(caret_logical), caret.col, tab);
        if caret_cell < scroll.hscroll {
            scroll.hscroll = caret_cell;
        } else if caret_cell >= scroll.hscroll + width {
            scroll.hscroll = caret_cell + 1 - width;
        }
    }

    // Pre-index lightweight per-line decoration lookups only when non-empty.
    let diag_by_line =
        (!decorations.diagnostics.is_empty()).then(|| index_diagnostics(&decorations.diagnostics));
    let git_by_line = (!decorations.git.is_empty()).then(|| index_git(&decorations.git));
    let review_by_line =
        (!decorations.reviews.is_empty()).then(|| index_reviews(&decorations.reviews));

    // Cached O(1) check — also lets us skip `folds_from` per visible line when false.
    let fold_column = !doc.folds().is_empty() || doc.has_foldable(opts.tab_size);

    // Word under cursor for same-word highlights (only when focused with no selection).
    let active_word = if opts.focused && doc.selection().is_none() {
        doc.word_at_cursor().filter(|(w, _, _)| w.chars().count() >= 2)
    } else {
        None
    };

    let selection = doc.selection().map(|s| s.ordered());

    // Build visible viewport rows: O(height).
    let mut rows = Vec::with_capacity(height);
    let mut cursor_pos: Option<(usize, usize)> = None;

    if height > 0 {
        let mut vis_idx = scroll.top_line;
        let mut start_seg = scroll.top_segment;

        while rows.len() < height && vis_idx < vis_count {
            let logical = fmap.visible_to_logical(vis_idx);
            let line_text = doc.line(logical);
            let line_char_len = char_len(line_text);
            let segs = line_segments(line_text, width, tab, wrap);
            let seg_count = segs.len();

            let is_current = logical == caret_logical;
            let hidden = doc.hidden_under(logical);
            let fold_mark = if hidden > 0 {
                Some(true)
            } else if fold_column && folds::folds_from(doc.lines(), logical, opts.tab_size) {
                Some(false)
            } else {
                None
            };
            let sign = gutter_sign_for(logical, diag_by_line.as_ref(), review_by_line.as_ref());
            let git_mark = git_by_line.as_ref().and_then(|m| m.get(&logical).copied());
            let mut guides = if opts.indent_guides {
                compute_indent_guides(doc, logical, tab)
            } else {
                Vec::new()
            };
            let mut vtext = virtual_text_for(
                logical,
                hidden,
                opts,
                diag_by_line.as_ref(),
                decorations,
            );
            let hl_line = highlights.and_then(|h| h.lines.get(logical)).map(Vec::as_slice).unwrap_or(&[]);

            for (seg_idx, &(s_col, e_col)) in segs.iter().enumerate().skip(start_seg) {
                if rows.len() >= height {
                    break;
                }
                let row_idx = rows.len();
                let seg_text = slice_chars(line_text, s_col, e_col).to_string();

                let spans = build_row_spans(
                    logical,
                    line_text,
                    line_char_len,
                    s_col,
                    e_col,
                    hl_line,
                    decorations,
                    selection,
                    active_word.as_ref(),
                    caret,
                );

                let selected_eol = seg_idx + 1 == seg_count
                    && selection.is_some_and(|(ss, se)| logical >= ss.line && logical < se.line);

                if opts.focused && is_current && seg_idx == caret_seg {
                    cursor_pos = Some((row_idx, caret.col.saturating_sub(s_col)));
                }

                rows.push(EditorRow {
                    kind: EditorRowKind::Text,
                    line: if seg_idx == 0 || row_idx == 0 { Some(logical) } else { None },
                    col_offset: s_col,
                    text: seg_text,
                    spans,
                    current_line: is_current,
                    fold: if seg_idx == 0 { fold_mark } else { None },
                    sign: if seg_idx == 0 { sign } else { None },
                    git: if seg_idx == 0 { git_mark } else { None },
                    indent_guides: if seg_idx == 0 { std::mem::take(&mut guides) } else { Vec::new() },
                    virtual_text: if seg_idx + 1 == seg_count { vtext.take() } else { None },
                    selected_eol,
                });
            }

            // Inline cards anchored after the last segment of this logical line.
            if rows.len() < height {
                push_inline_cards(logical, decorations, width, height, &mut rows);
            }

            vis_idx += 1;
            start_seg = 0;
        }

        // Fill remaining rows past EOF with Filler rows.
        while rows.len() < height {
            rows.push(filler_row());
        }
    }

    let number_width = digit_count(doc.line_count().max(1)).max(3) as u16;
    let track = build_track(doc, &fmap, decorations, scroll, height);

    EditorView {
        path: path.to_path_buf(),
        rows,
        number_width,
        fold_column,
        cursor: cursor_pos,
        cursor_style: opts.cursor_style,
        vim_mode: opts.vim_mode,
        tab_size: tab as u8,
        wrap: opts.wrap,
        hscroll: if wrap { 0 } else { scroll.hscroll },
        track,
        notice: decorations.notice.clone(),
    }
}

/// Map a click at (`row`, `cell`) of the text area (cells, after `hscroll`) to a
/// document position, using the rows of the view that was drawn.
pub fn screen_to_pos(view: &EditorView, row: usize, cell: usize) -> Option<CursorPos> {
    let r = view.rows.get(row)?;
    if r.kind != EditorRowKind::Text {
        return None;
    }
    // Find the logical line by walking back to the first segment of this wrapped line.
    let logical = (0..=row).rev().find_map(|i| {
        let candidate = &view.rows[i];
        if candidate.kind != EditorRowKind::Text {
            return None;
        }
        candidate.line
    })?;

    let tab = view.tab_size.clamp(1, 16) as usize;
    let rel_col = cell_to_char_col(&r.text, cell, tab);
    Some(CursorPos::new(logical, r.col_offset + rel_col))
}

/// Scroll by `delta` visual rows (mouse wheel: ±3), clamped. Detaches the viewport from
/// the caret (`scroll.free_scroll = true`) until the user moves the caret or edits.
pub fn scroll_by(doc: &Document, opts: &ViewOptions, scroll: &mut EditorScroll, delta: isize) {
    scroll.center_pending = false;
    scroll.free_scroll = true;
    let tab = opts.tab_size.clamp(1, 16) as usize;
    let width = opts.width as usize;
    let height = opts.height as usize;
    let wrap = opts.wrap && width > 0;
    let fmap = FoldMap::build(doc);
    let vis_count = fmap.visible_count().max(1);

    if scroll.top_line >= vis_count {
        scroll.top_line = vis_count - 1;
        scroll.top_segment = 0;
    }

    let (tl, ts) = step_visual(doc, &fmap, scroll.top_line, scroll.top_segment, delta, width, tab, wrap);
    scroll.top_line = tl;
    scroll.top_segment = ts;

    if height > 0 {
        if !opts.scroll_past_end {
            clamp_scroll_end(doc, &fmap, None, scroll, width, height, tab, wrap);
        } else {
            // Even with scroll_past_end, don't scroll a short file (<= height rows) off screen.
            if !has_more_than_height_rows(doc, &fmap, width, height, tab, wrap) {
                scroll.top_line = 0;
                scroll.top_segment = 0;
            }
        }
    }
}

/// Total visual rows of the document at this width (for the scrollbar).
pub fn total_rows(doc: &Document, opts: &ViewOptions) -> usize {
    let fmap = FoldMap::build(doc);
    let vis_count = fmap.visible_count();
    let width = opts.width as usize;
    if !opts.wrap || width == 0 {
        return vis_count;
    }
    let tab = opts.tab_size.clamp(1, 16) as usize;
    let mut sum = 0usize;
    for vis in 0..vis_count {
        let logical = fmap.visible_to_logical(vis);
        sum += wrap_segment_count(doc.line(logical), width, tab);
    }
    sum
}

// ═══════════════════════════════════════════════════════════════════════════
// Fold mapping (O(log F) visible <-> logical line translation)
// ═══════════════════════════════════════════════════════════════════════════

struct FoldMap {
    line_count: usize,
    /// Disjoint, sorted hidden intervals `[start, end]` (inclusive logical line indices).
    hidden: Vec<(usize, usize)>,
    /// Cumulative hidden lines BEFORE `hidden[i]` (length == hidden.len() + 1).
    prefix_hidden: Vec<usize>,
}

impl FoldMap {
    fn build(doc: &Document) -> Self {
        let line_count = doc.line_count();
        let folds = doc.folds();
        if folds.is_empty() || line_count == 0 {
            return FoldMap { line_count, hidden: Vec::new(), prefix_hidden: vec![0] };
        }
        let max_line = line_count - 1;
        let mut raw: Vec<(usize, usize)> = folds
            .iter()
            .filter_map(|f| {
                let s = f.start + 1;
                let e = f.end.min(max_line);
                (s <= e).then_some((s, e))
            })
            .collect();
        raw.sort_unstable();
        let mut hidden: Vec<(usize, usize)> = Vec::with_capacity(raw.len());
        for (s, e) in raw {
            if let Some(last) = hidden.last_mut()
                && s <= last.1 + 1
            {
                last.1 = last.1.max(e);
            } else {
                hidden.push((s, e));
            }
        }
        let mut prefix_hidden = Vec::with_capacity(hidden.len() + 1);
        prefix_hidden.push(0);
        let mut acc = 0usize;
        for &(s, e) in &hidden {
            acc += e - s + 1;
            prefix_hidden.push(acc);
        }
        FoldMap { line_count, hidden, prefix_hidden }
    }

    fn visible_count(&self) -> usize {
        self.line_count.saturating_sub(*self.prefix_hidden.last().unwrap_or(&0))
    }

    fn visible_to_logical(&self, vis: usize) -> usize {
        if self.hidden.is_empty() {
            return vis.min(self.line_count.saturating_sub(1));
        }
        // Interval `i` starts at visible index `hidden[i].0 - prefix_hidden[i]`.
        let mut lo = 0usize;
        let mut hi = self.hidden.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let vis_start = self.hidden[mid].0 - self.prefix_hidden[mid];
            if vis_start <= vis {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        (vis + self.prefix_hidden[lo]).min(self.line_count.saturating_sub(1))
    }

    fn logical_to_visible(&self, logical: usize) -> usize {
        if self.hidden.is_empty() {
            return logical.min(self.line_count.saturating_sub(1));
        }
        let logical = logical.min(self.line_count.saturating_sub(1));
        // Find first hidden interval with `end >= logical`.
        let idx = self.hidden.partition_point(|&(_, e)| e < logical);
        if idx < self.hidden.len() && logical >= self.hidden[idx].0 {
            // Inside hidden interval `idx`: map to its anchor line `hidden[idx].0 - 1`.
            let anchor = self.hidden[idx].0 - 1;
            anchor - self.prefix_hidden[idx]
        } else {
            logical - self.prefix_hidden[idx]
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Wrapping & cell-column helpers
// ═══════════════════════════════════════════════════════════════════════════

fn char_display_width(c: char, cur_cell: usize, tab: usize) -> usize {
    if c == '\t' {
        tab - (cur_cell % tab)
    } else {
        UnicodeWidthChar::width(c).unwrap_or(0)
    }
}

#[inline]
fn ascii_byte_width(b: u8, cur_cell: usize, tab: usize) -> usize {
    if b == b'\t' {
        tab - (cur_cell % tab)
    } else if b >= 0x20 && b != 0x7f {
        1
    } else {
        0
    }
}

fn display_cell_column(line: &str, col: usize, tab: usize) -> usize {
    if line.is_ascii() {
        let bytes = line.as_bytes();
        if !bytes.contains(&b'\t') && bytes.iter().all(|&b| b >= 0x20 && b != 0x7f) {
            return col;
        }
        let mut cells = 0usize;
        let stop = col.min(bytes.len());
        for &b in &bytes[..stop] {
            cells += ascii_byte_width(b, cells, tab);
        }
        return cells + col.saturating_sub(stop);
    }
    let mut cells = 0usize;
    let mut n = 0usize;
    for c in line.chars() {
        if n >= col {
            break;
        }
        cells += char_display_width(c, cells, tab);
        n += 1;
    }
    cells + col.saturating_sub(n)
}

fn cell_to_char_col(text: &str, target_cell: usize, tab: usize) -> usize {
    if text.is_ascii() {
        let bytes = text.as_bytes();
        if !bytes.contains(&b'\t') && bytes.iter().all(|&b| b >= 0x20 && b != 0x7f) {
            return target_cell.min(bytes.len());
        }
        let mut cells = 0usize;
        for (col, &b) in bytes.iter().enumerate() {
            let w = ascii_byte_width(b, cells, tab);
            if target_cell < cells + w {
                return col;
            }
            cells += w;
        }
        return bytes.len();
    }
    let mut cells = 0usize;
    let mut col = 0usize;
    for c in text.chars() {
        let w = char_display_width(c, cells, tab);
        if target_cell < cells + w {
            return col;
        }
        cells += w;
        col += 1;
    }
    col
}

/// Compute char-index half-open segments `[start, end)` for `line`. Always >= 1 segment.
fn line_segments(line: &str, width: usize, tab: usize, wrap: bool) -> Vec<(usize, usize)> {
    let len = char_len(line);
    if !wrap || width == 0 || len == 0 {
        return vec![(0, len)];
    }
    if line.is_ascii() {
        let bytes = line.as_bytes();
        if bytes.len() <= width && !bytes.contains(&b'\t') {
            return vec![(0, bytes.len())];
        }
        // Zero-Vec<char> ASCII byte-slice wrap pass.
        let mut segs = Vec::with_capacity((bytes.len() / width) + 1);
        let mut seg_start = 0usize;
        while seg_start < bytes.len() {
            let mut cells = 0usize;
            let mut col = seg_start;
            let mut last_break: Option<usize> = None;
            while col < bytes.len() {
                let b = bytes[col];
                let w = ascii_byte_width(b, cells, tab);
                if cells + w > width && col > seg_start {
                    break;
                }
                cells += w;
                col += 1;
                if b == b' ' || b == b'\t' {
                    last_break = Some(col);
                }
            }
            if col < bytes.len()
                && let Some(br) = last_break
                && br > seg_start
            {
                col = br;
            }
            segs.push((seg_start, col));
            seg_start = col;
        }
        if segs.is_empty() {
            segs.push((0, 0));
        }
        return segs;
    }

    let chars: Vec<char> = line.chars().collect();
    let mut segs = Vec::new();
    let mut seg_start = 0usize;

    while seg_start < chars.len() {
        let mut cells = 0usize;
        let mut col = seg_start;
        let mut last_break: Option<usize> = None;

        while col < chars.len() {
            let c = chars[col];
            let w = char_display_width(c, cells, tab);
            if cells + w > width && col > seg_start {
                break;
            }
            cells += w;
            col += 1;
            if c == ' ' || c == '\t' {
                last_break = Some(col);
            }
        }

        if col < chars.len() {
            // Prefer breaking right after whitespace if one occurred in this segment
            // (and doesn't leave an empty segment).
            if let Some(br) = last_break
                && br > seg_start
            {
                col = br;
            }
        }

        segs.push((seg_start, col));
        seg_start = col;
    }

    if segs.is_empty() {
        segs.push((0, 0));
    }
    segs
}

fn wrap_segment_count(line: &str, width: usize, tab: usize) -> usize {
    if width == 0 || line.is_empty() {
        return 1;
    }
    if line.is_ascii() {
        let bytes = line.as_bytes();
        if bytes.len() <= width && !bytes.contains(&b'\t') {
            return 1;
        }
        // Zero-allocation ASCII segment counter.
        let mut count = 0usize;
        let mut seg_start = 0usize;
        while seg_start < bytes.len() {
            let mut cells = 0usize;
            let mut col = seg_start;
            let mut last_break: Option<usize> = None;
            while col < bytes.len() {
                let b = bytes[col];
                let w = ascii_byte_width(b, cells, tab);
                if cells + w > width && col > seg_start {
                    break;
                }
                cells += w;
                col += 1;
                if b == b' ' || b == b'\t' {
                    last_break = Some(col);
                }
            }
            if col < bytes.len()
                && let Some(br) = last_break
                && br > seg_start
            {
                col = br;
            }
            count += 1;
            seg_start = col;
        }
        return count.max(1);
    }
    line_segments(line, width, tab, true).len()
}

fn line_segment_count(
    doc: &Document,
    fmap: &FoldMap,
    vis: usize,
    width: usize,
    tab: usize,
    wrap: bool,
) -> usize {
    if !wrap || width == 0 {
        return 1;
    }
    let logical = fmap.visible_to_logical(vis);
    wrap_segment_count(doc.line(logical), width, tab)
}

fn segment_for_col(segs: &[(usize, usize)], col: usize) -> usize {
    for (idx, &(s, e)) in segs.iter().enumerate() {
        if col < e || idx + 1 == segs.len() {
            let _ = s;
            return idx;
        }
    }
    0
}

// ═══════════════════════════════════════════════════════════════════════════
// Visual scrolling arithmetic
// ═══════════════════════════════════════════════════════════════════════════

/// Step `(vis_line, seg)` by `delta` visual rows, clamped to `[0, last_visual_row]`.
#[allow(clippy::too_many_arguments)]
fn step_visual(
    doc: &Document,
    fmap: &FoldMap,
    mut vis: usize,
    mut seg: usize,
    delta: isize,
    width: usize,
    tab: usize,
    wrap: bool,
) -> (usize, usize) {
    let vis_count = fmap.visible_count().max(1);
    if delta == 0 {
        return (vis.min(vis_count - 1), seg);
    }
    if delta > 0 {
        let mut rem = delta as usize;
        while rem > 0 {
            let cnt = line_segment_count(doc, fmap, vis, width, tab, wrap);
            let left_in_line = cnt.saturating_sub(seg + 1);
            if rem <= left_in_line {
                seg += rem;
                rem = 0;
            } else if vis + 1 < vis_count {
                rem -= left_in_line + 1;
                vis += 1;
                seg = 0;
            } else {
                seg = cnt.saturating_sub(1);
                break;
            }
        }
    } else {
        let mut rem = (-delta) as usize;
        while rem > 0 {
            if rem <= seg {
                seg -= rem;
                rem = 0;
            } else if vis > 0 {
                rem -= seg + 1;
                vis -= 1;
                let cnt = line_segment_count(doc, fmap, vis, width, tab, wrap);
                seg = cnt.saturating_sub(1);
            } else {
                seg = 0;
                break;
            }
        }
    }
    (vis, seg)
}

/// Step backwards from `(vis, seg)` by at most `budget` visual rows, counting any
/// inline cards anchored on preceding logical lines so the target row never gets
/// pushed off-screen.
#[allow(clippy::too_many_arguments)]
fn step_back_with_cards(
    doc: &Document,
    fmap: &FoldMap,
    decorations: &Decorations,
    mut vis: usize,
    mut seg: usize,
    mut budget: usize,
    width: usize,
    tab: usize,
    wrap: bool,
) -> (usize, usize) {
    while budget > 0 {
        if seg > 0 {
            let take = seg.min(budget);
            seg -= take;
            budget -= take;
            continue;
        }
        if vis == 0 {
            break;
        }
        let prev_vis = vis - 1;
        let prev_logical = fmap.visible_to_logical(prev_vis);
        let cards = card_row_count(prev_logical, decorations, width);
        if budget < cards + 1 {
            break;
        }
        budget -= cards + 1;
        vis = prev_vis;
        seg = line_segment_count(doc, fmap, vis, width, tab, wrap).saturating_sub(1);
    }
    (vis, seg)
}

/// Adjust `scroll` minimally so `(caret_vis, caret_seg)` is visible within `height` rows.
#[allow(clippy::too_many_arguments)]
fn ensure_caret_visible(
    doc: &Document,
    fmap: &FoldMap,
    decorations: &Decorations,
    scroll: &mut EditorScroll,
    caret_vis: usize,
    caret_seg: usize,
    width: usize,
    height: usize,
    tab: usize,
    wrap: bool,
) {
    if (caret_vis, caret_seg) < (scroll.top_line, scroll.top_segment) {
        scroll.top_line = caret_vis;
        scroll.top_segment = caret_seg;
        return;
    }

    // Count visual rows from `(top_line, top_segment)` up to `(caret_vis, caret_seg)`.
    // Stop early as soon as we exceed `height`!
    let mut dist = 0usize;
    let mut v = scroll.top_line;
    let mut s = scroll.top_segment;
    while v < caret_vis && dist < height {
        let cnt = line_segment_count(doc, fmap, v, width, tab, wrap);
        dist += cnt.saturating_sub(s);
        let logical = fmap.visible_to_logical(v);
        dist += card_row_count(logical, decorations, width);
        v += 1;
        s = 0;
    }
    if v == caret_vis {
        dist += caret_seg.saturating_sub(s);
    }

    if dist >= height {
        // Place caret on the bottom row (`height - 1`) by stepping back from caret,
        // budgeting any inline cards on preceding lines.
        let back = height.saturating_sub(1);
        let (tl, ts) =
            step_back_with_cards(doc, fmap, decorations, caret_vis, caret_seg, back, width, tab, wrap);
        scroll.top_line = tl;
        scroll.top_segment = ts;
    }
}

#[allow(clippy::too_many_arguments)]
fn clamp_scroll_end(
    doc: &Document,
    fmap: &FoldMap,
    decorations: Option<&Decorations>,
    scroll: &mut EditorScroll,
    width: usize,
    height: usize,
    tab: usize,
    wrap: bool,
) {
    let vis_count = fmap.visible_count().max(1);
    let last_vis = vis_count - 1;
    let last_seg = line_segment_count(doc, fmap, last_vis, width, tab, wrap).saturating_sub(1);
    let back = height.saturating_sub(1);
    let (max_top_line, max_top_seg) = match decorations {
        Some(dec) => step_back_with_cards(doc, fmap, dec, last_vis, last_seg, back, width, tab, wrap),
        None => step_visual(doc, fmap, last_vis, last_seg, -(back as isize), width, tab, wrap),
    };
    if (scroll.top_line, scroll.top_segment) > (max_top_line, max_top_seg) {
        scroll.top_line = max_top_line;
        scroll.top_segment = max_top_seg;
    }
}

fn has_more_than_height_rows(
    doc: &Document,
    fmap: &FoldMap,
    width: usize,
    height: usize,
    tab: usize,
    wrap: bool,
) -> bool {
    let vis_count = fmap.visible_count();
    if vis_count > height {
        return true;
    }
    if !wrap || width == 0 {
        return false;
    }
    let mut rows = 0usize;
    for v in 0..vis_count {
        rows += line_segment_count(doc, fmap, v, width, tab, true);
        if rows > height {
            return true;
        }
    }
    false
}

// ═══════════════════════════════════════════════════════════════════════════
// Row spans, indent guides, decorations, cards, tracks
// ═══════════════════════════════════════════════════════════════════════════

#[allow(clippy::too_many_arguments)]
fn build_row_spans(
    logical: usize,
    line_text: &str,
    line_char_len: usize,
    seg_start: usize,
    seg_end: usize,
    hl_line: &[crate::types::HighlightSpan],
    decorations: &Decorations,
    selection: Option<(CursorPos, CursorPos)>,
    active_word: Option<&(String, usize, usize)>,
    caret: CursorPos,
) -> Vec<StyledSpan> {
    let mut spans = Vec::with_capacity(hl_line.len());
    let clip = |s: usize, e: usize| -> Option<(usize, usize)> {
        let a = s.max(seg_start);
        let b = e.min(seg_end);
        (b > a).then(|| (a - seg_start, b - seg_start))
    };

    // 1. Syntax highlights
    for h in hl_line {
        if let Some((a, b)) = clip(h.start, h.end) {
            spans.push(StyledSpan { start: a, end: b, style: SpanStyle::Syntax, group: Some(h.group.clone()) });
        }
    }

    // 2. Merge conflicts
    for &(ours, sep, theirs) in &decorations.conflicts {
        if logical < ours || logical > theirs {
            continue;
        }
        let style = if logical == ours || logical == sep || logical == theirs {
            SpanStyle::ConflictMarker
        } else if logical < sep {
            SpanStyle::ConflictOurs
        } else {
            SpanStyle::ConflictTheirs
        };
        if seg_end > seg_start {
            spans.push(StyledSpan { start: 0, end: seg_end - seg_start, style, group: None });
        }
    }

    // 3. Word highlight (other occurrences of the word under the cursor)
    if let Some((word, w_start, w_end)) = active_word {
        for (occ_s, occ_e) in find_whole_word_occurrences(line_text, word) {
            if logical == caret.line && occ_s == *w_start && occ_e == *w_end {
                continue;
            }
            if let Some((a, b)) = clip(occ_s, occ_e) {
                spans.push(StyledSpan { start: a, end: b, style: SpanStyle::WordHighlight, group: None });
            }
        }
    }

    // 4. Search matches (current match on top of regular matches)
    for (idx, m) in decorations.search.iter().enumerate() {
        if m.line != logical {
            continue;
        }
        if let Some((a, b)) = clip(m.col, m.end_col) {
            let style = if decorations.search_current == Some(idx) {
                SpanStyle::SearchCurrent
            } else {
                SpanStyle::SearchMatch
            };
            spans.push(StyledSpan { start: a, end: b, style, group: None });
        }
    }

    // 5. Diagnostics
    for d in &decorations.diagnostics {
        if logical < d.line || logical > d.end_line {
            continue;
        }
        let ds = if logical == d.line { d.col } else { 0 };
        let mut de = if logical == d.end_line { d.end_col } else { line_char_len };
        if de <= ds && ds < line_char_len {
            de = ds + 1;
        }
        if let Some((a, b)) = clip(ds, de) {
            spans.push(StyledSpan {
                start: a,
                end: b,
                style: SpanStyle::Diagnostic(d.severity),
                group: None,
            });
        }
    }

    // 6. Selection (topmost layer)
    if let Some((ss, se)) = selection
        && logical >= ss.line
        && logical <= se.line
    {
        let s = if logical == ss.line { ss.col } else { 0 };
        let e = if logical == se.line { se.col } else { line_char_len };
        if let Some((a, b)) = clip(s, e) {
            spans.push(StyledSpan { start: a, end: b, style: SpanStyle::Selection, group: None });
        }
    }

    spans
}

fn find_whole_word_occurrences(line: &str, word: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if word.is_empty() || word.len() > line.len() || !line.contains(word) {
        return out;
    }
    if line.is_ascii() && word.is_ascii() {
        let b = line.as_bytes();
        let wlen = word.len();
        let is_ascii_word = |ch: u8| ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'$';
        let mut search_from = 0usize;
        while let Some(rel) = line[search_from..].find(word) {
            let i = search_from + rel;
            let before_ok = i == 0 || !is_ascii_word(b[i - 1]);
            let after_ok = i + wlen == b.len() || !is_ascii_word(b[i + wlen]);
            if before_ok && after_ok {
                out.push((i, i + wlen));
                search_from = i + wlen;
            } else {
                search_from = i + 1;
            }
        }
        return out;
    }
    let chars: Vec<char> = line.chars().collect();
    let wchars: Vec<char> = word.chars().collect();
    let wlen = wchars.len();
    if wlen > chars.len() {
        return out;
    }
    let mut i = 0;
    while i + wlen <= chars.len() {
        if chars[i..i + wlen] == wchars[..] {
            let before_ok = i == 0 || !is_word_char(chars[i - 1]);
            let after_ok = i + wlen == chars.len() || !is_word_char(chars[i + wlen]);
            if before_ok && after_ok {
                out.push((i, i + wlen));
                i += wlen;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn compute_indent_guides(doc: &Document, logical: usize, tab: usize) -> Vec<usize> {
    let line = doc.line(logical);
    let mut guides = Vec::new();
    if is_blank(line) {
        // Carry indent guides across blank lines between indented neighbours.
        let prev_ind = (0..logical)
            .rev()
            .find(|&l| !is_blank(doc.line(l)))
            .map(|l| leading_indent_cells(doc.line(l), tab))
            .unwrap_or(0);
        let next_ind = ((logical + 1)..doc.line_count())
            .find(|&l| !is_blank(doc.line(l)))
            .map(|l| leading_indent_cells(doc.line(l), tab))
            .unwrap_or(0);
        let target = prev_ind.min(next_ind);
        let line_spaces = line.chars().take_while(|&c| c == ' ').count();
        let mut c = 0;
        while c < target && c < line_spaces {
            guides.push(c);
            c += tab;
        }
        return guides;
    }

    let mut spaces = 0usize;
    for (col, ch) in line.chars().enumerate() {
        match ch {
            ' ' => {
                if spaces % tab == 0 {
                    guides.push(col);
                }
                spaces += 1;
            }
            '\t' => {
                guides.push(col);
                spaces = 0;
            }
            _ => break,
        }
    }
    guides
}

fn leading_indent_cells(line: &str, tab: usize) -> usize {
    let mut w = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => w += 1,
            '\t' => w += tab - (w % tab),
            _ => break,
        }
    }
    w
}

fn index_diagnostics(diags: &[crate::types::Diagnostic]) -> HashMap<usize, (Severity, usize)> {
    let mut map: HashMap<usize, (Severity, usize)> = HashMap::new();
    for (idx, d) in diags.iter().enumerate() {
        map.entry(d.line)
            .and_modify(|e| {
                if d.severity < e.0 {
                    *e = (d.severity, idx);
                }
            })
            .or_insert((d.severity, idx));
    }
    map
}

fn index_git(marks: &[crate::types::GitLineMark]) -> HashMap<usize, LineChangeKind> {
    let mut map = HashMap::with_capacity(marks.len());
    for m in marks {
        map.insert(m.line, m.kind);
    }
    map
}

fn index_reviews(reviews: &[crate::types::ReviewNote]) -> HashMap<usize, usize> {
    let mut map = HashMap::new();
    for (idx, r) in reviews.iter().enumerate() {
        if r.parent.is_some() {
            continue;
        }
        for line in r.line..=r.end_line {
            map.entry(line).or_insert(idx);
        }
    }
    map
}

fn gutter_sign_for(
    logical: usize,
    diag_by_line: Option<&HashMap<usize, (Severity, usize)>>,
    review_by_line: Option<&HashMap<usize, usize>>,
) -> Option<GutterSign> {
    if let Some(&(sev, _)) = diag_by_line.and_then(|m| m.get(&logical)) {
        return Some(GutterSign::Diagnostic(sev));
    }
    if review_by_line.is_some_and(|m| m.contains_key(&logical)) {
        return Some(GutterSign::Review);
    }
    None
}

fn virtual_text_for(
    logical: usize,
    hidden_under: usize,
    opts: &ViewOptions,
    diag_by_line: Option<&HashMap<usize, (Severity, usize)>>,
    decorations: &Decorations,
) -> Option<(String, CardTone)> {
    if hidden_under > 0 {
        let noun = if hidden_under == 1 { "line" } else { "lines" };
        return Some((format!(" {} {hidden_under} {noun}", glyphs::ELLIPSIS), CardTone::Info));
    }
    if opts.inline_problems
        && let Some(&(sev, idx)) = diag_by_line.and_then(|m| m.get(&logical))
        && let Some(d) = decorations.diagnostics.get(idx)
    {
        let first = d.message.lines().next().unwrap_or("").trim();
        if !first.is_empty() {
            return Some((format!("  {} {first}", sev.glyph()), CardTone::Diagnostic(sev)));
        }
    }
    if opts.inline_reviews
        && !decorations.reviews.is_empty()
        && let Some(note) = decorations
            .reviews
            .iter()
            .find(|r| r.parent.is_none() && r.line == logical)
    {
        let first = note.body.lines().next().unwrap_or("").trim();
        return Some((
            format!("  {} {} {first}", glyphs::REVIEW, note.kind.label()),
            CardTone::Review(note.kind),
        ));
    }
    None
}

fn card_row_count(logical: usize, decorations: &Decorations, width: usize) -> usize {
    let mut n = 0usize;
    let body_w = width.saturating_sub(4).max(16);
    if let Some(d) = &decorations.problem_card
        && d.line == logical
    {
        n += 2 + wrap_card_lines(&d.message, body_w).len();
    }
    if let Some((anchor, _, _, body)) = &decorations.review_card
        && *anchor == logical
    {
        let body_rows: usize = body.iter().map(|l| wrap_card_lines(l, body_w).len()).sum();
        n += 2 + body_rows.max(1);
    }
    n
}

fn push_inline_cards(
    logical: usize,
    decorations: &Decorations,
    width: usize,
    height: usize,
    rows: &mut Vec<EditorRow>,
) {
    let body_w = width.saturating_sub(4).max(16);

    if let Some(d) = &decorations.problem_card
        && d.line == logical
    {
        let tone = CardTone::Diagnostic(d.severity);
        let mut title = format!("{} {}", d.severity.glyph(), d.severity.label());
        if let Some(src) = &d.source {
            title.push_str(&format!(" ({src})"));
        }
        push_card_block(tone, title, &wrap_card_lines(&d.message, body_w), height, rows);
    }

    if let Some((anchor, kind, heading, body)) = &decorations.review_card
        && *anchor == logical
    {
        let tone = CardTone::Review(*kind);
        let mut lines = Vec::new();
        for b in body {
            lines.extend(wrap_card_lines(b, body_w));
        }
        if lines.is_empty() {
            lines.push(String::new());
        }
        push_card_block(tone, heading.clone(), &lines, height, rows);
    }
}

fn push_card_block(
    tone: CardTone,
    title: String,
    body: &[String],
    height: usize,
    rows: &mut Vec<EditorRow>,
) {
    if rows.len() < height {
        rows.push(card_row(tone, CardPart::Top { title }));
    }
    for line in body {
        if rows.len() >= height {
            return;
        }
        rows.push(card_row(tone, CardPart::Body(line.clone())));
    }
    if rows.len() < height {
        rows.push(card_row(tone, CardPart::Bottom));
    }
}

fn wrap_card_lines(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.lines() {
        if raw.is_empty() {
            out.push(String::new());
            continue;
        }
        for (s, e) in line_segments(raw, width, 2, true) {
            out.push(slice_chars(raw, s, e).to_string());
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn card_row(tone: CardTone, part: CardPart) -> EditorRow {
    EditorRow {
        kind: EditorRowKind::Card { tone, part },
        line: None,
        col_offset: 0,
        text: String::new(),
        spans: Vec::new(),
        current_line: false,
        fold: None,
        sign: None,
        git: None,
        indent_guides: Vec::new(),
        virtual_text: None,
        selected_eol: false,
    }
}

fn filler_row() -> EditorRow {
    EditorRow {
        kind: EditorRowKind::Filler,
        line: None,
        col_offset: 0,
        text: String::new(),
        spans: Vec::new(),
        current_line: false,
        fold: None,
        sign: None,
        git: None,
        indent_guides: Vec::new(),
        virtual_text: None,
        selected_eol: false,
    }
}

fn build_track(
    doc: &Document,
    fmap: &FoldMap,
    decorations: &Decorations,
    scroll: &EditorScroll,
    height: usize,
) -> Vec<TrackCell> {
    if height == 0 {
        return Vec::new();
    }
    let mut track = vec![TrackCell::default(); height];
    let total_lines = doc.line_count().max(1);

    for d in &decorations.diagnostics {
        let bucket = (d.line.min(total_lines - 1) * height) / total_lines;
        let cell = &mut track[bucket.min(height - 1)];
        cell.problem = match cell.problem {
            None => Some(d.severity),
            Some(prev) => Some(prev.min(d.severity)),
        };
    }

    for g in &decorations.git {
        let bucket = (g.line.min(total_lines - 1) * height) / total_lines;
        track[bucket.min(height - 1)].git = Some(g.kind);
    }

    let vis_count = fmap.visible_count().max(1);
    if vis_count > height {
        let thumb_len = ((height * height) / vis_count).clamp(1, height);
        let max_scroll = vis_count.saturating_sub(1).max(1);
        let top = scroll.top_line.min(max_scroll);
        let max_start = height.saturating_sub(thumb_len);
        let thumb_start = (top * max_start) / max_scroll;
        for cell in track.iter_mut().skip(thumb_start).take(thumb_len) {
            cell.thumb = true;
        }
    }

    track
}

fn digit_count(mut n: usize) -> usize {
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::highlight::{LanguageRegistry, highlight};
    use crate::types::{CursorStyle, Diagnostic, EditCommand, GitLineMark, NoteKind, ReviewNote};

    fn opts(width: u16, height: u16, wrap: bool) -> ViewOptions {
        ViewOptions {
            width,
            height,
            wrap,
            tab_size: 2,
            scroll_past_end: true,
            focused: true,
            cursor_style: CursorStyle::Block,
            vim_mode: None,
            inline_problems: true,
            inline_reviews: true,
            indent_guides: true,
        }
    }

    #[test]
    fn wrap_and_screen_to_pos_roundtrip() {
        let doc = Document::new("abcdefghij0123456789\nsecond");
        let mut scroll = EditorScroll::default();
        let o = opts(10, 5, true);
        let view = build_view(Path::new("a.txt"), &doc, None, &Decorations::default(), &o, &mut scroll);

        assert_eq!(view.rows[0].text, "abcdefghij");
        assert_eq!(view.rows[0].line, Some(0));
        assert_eq!(view.rows[0].col_offset, 0);

        assert_eq!(view.rows[1].text, "0123456789");
        assert_eq!(view.rows[1].line, None);
        assert_eq!(view.rows[1].col_offset, 10);

        assert_eq!(view.rows[2].text, "second");
        assert_eq!(view.rows[2].line, Some(1));
        assert_eq!(view.rows[3].kind, EditorRowKind::Filler);

        assert_eq!(screen_to_pos(&view, 0, 3), Some(CursorPos::new(0, 3)));
        assert_eq!(screen_to_pos(&view, 1, 4), Some(CursorPos::new(0, 14)));
        assert_eq!(screen_to_pos(&view, 2, 2), Some(CursorPos::new(1, 2)));
        assert_eq!(screen_to_pos(&view, 3, 0), None);
        assert_eq!(total_rows(&doc, &o), 3);
    }

    #[test]
    fn hscroll_keeps_caret_visible_when_unwrap() {
        let mut doc = Document::new("0123456789abcdefghij");
        doc.apply(EditCommand::SetCursor { pos: CursorPos::new(0, 15), extend: false });
        let mut scroll = EditorScroll::default();
        let o = opts(10, 4, false);
        let view = build_view(Path::new("a.txt"), &doc, None, &Decorations::default(), &o, &mut scroll);
        assert_eq!(scroll.hscroll, 6);
        assert_eq!(view.hscroll, 6);
        assert_eq!(view.cursor, Some((0, 15)));
        assert_eq!(screen_to_pos(&view, 0, 15), Some(CursorPos::new(0, 15)));
    }

    #[test]
    fn vertical_scroll_and_center_pending() {
        let text = (0..100).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let mut doc = Document::new(&text);
        doc.apply(EditCommand::SetCursor { pos: CursorPos::new(50, 0), extend: false });
        let mut scroll = EditorScroll { center_pending: true, ..EditorScroll::default() };
        let o = opts(40, 10, false);
        let view = build_view(Path::new("a.txt"), &doc, None, &Decorations::default(), &o, &mut scroll);
        assert!(!scroll.center_pending);
        assert_eq!(scroll.top_line, 45);
        assert_eq!(view.cursor, Some((5, 0)));
        assert_eq!(view.rows[5].line, Some(50));
        assert!(view.track.iter().any(|t| t.thumb));
    }

    #[test]
    fn folds_skip_hidden_lines_and_show_virtual_badge() {
        let mut doc = Document::new("fn a() {\n  let x = 1;\n  let y = 2;\n}\nfn b() {}");
        assert!(doc.fold_at_cursor(2));
        let mut scroll = EditorScroll::default();
        let o = opts(40, 5, false);
        let view = build_view(Path::new("a.rs"), &doc, None, &Decorations::default(), &o, &mut scroll);
        assert!(view.fold_column);
        assert_eq!(view.rows[0].line, Some(0));
        assert_eq!(view.rows[0].fold, Some(true));
        assert!(view.rows[0].virtual_text.as_ref().unwrap().0.contains("2 lines"));
        assert_eq!(view.rows[1].line, Some(3));
        assert_eq!(view.rows[2].line, Some(4));
        assert_eq!(total_rows(&doc, &o), 3);
    }

    #[test]
    fn indent_guides_decorations_and_inline_cards() {
        let reg = LanguageRegistry::builtin();
        let lang = reg.by_name("rust").unwrap();
        let src = "fn main() {\n    let x = 1;\n}";
        let doc = Document::new(src);
        let hl = highlight(&reg, &lang, src);
        let dec = Decorations {
            diagnostics: vec![Diagnostic {
                path: "main.rs".into(),
                line: 1,
                col: 4,
                end_line: 1,
                end_col: 7,
                severity: Severity::Error,
                message: "unused variable".into(),
                source: Some("rustc".into()),
                code: None,
            }],
            git: vec![GitLineMark { line: 1, kind: LineChangeKind::Added }],
            reviews: vec![ReviewNote {
                id: "1".into(),
                path: "main.rs".into(),
                line: 0,
                end_line: 0,
                kind: NoteKind::Note,
                body: "check this".into(),
                at: 0,
                parent: None,
                author: None,
            }],
            problem_card: Some(Diagnostic {
                path: "main.rs".into(),
                line: 1,
                col: 4,
                end_line: 1,
                end_col: 7,
                severity: Severity::Error,
                message: "unused variable".into(),
                source: Some("rustc".into()),
                code: None,
            }),
            ..Decorations::default()
        };
        let mut scroll = EditorScroll::default();
        let o = opts(60, 10, false);
        let view = build_view(Path::new("main.rs"), &doc, Some(&hl), &dec, &o, &mut scroll);
        assert_eq!(view.rows[0].sign, Some(GutterSign::Review));
        assert_eq!(view.rows[1].indent_guides, vec![0, 2]);
        assert_eq!(view.rows[1].git, Some(LineChangeKind::Added));
        assert_eq!(view.rows[1].sign, Some(GutterSign::Diagnostic(Severity::Error)));
        assert!(view.rows[1].spans.iter().any(|s| s.style == SpanStyle::Syntax));
        assert!(view.rows[1].spans.iter().any(|s| s.style == SpanStyle::Diagnostic(Severity::Error)));
        // Inline problem card rows follow line 1
        assert!(matches!(view.rows[2].kind, EditorRowKind::Card { part: CardPart::Top { .. }, .. }));
        assert!(matches!(view.rows[3].kind, EditorRowKind::Card { part: CardPart::Body(_), .. }));
        assert!(matches!(view.rows[4].kind, EditorRowKind::Card { part: CardPart::Bottom, .. }));
        assert_eq!(view.rows[5].line, Some(2));
    }

    #[test]
    fn scroll_by_clamps_properly() {
        let text = (0..30).map(|i| format!("row {i}")).collect::<Vec<_>>().join("\n");
        let doc = Document::new(&text);
        let mut scroll = EditorScroll::default();
        let mut o = opts(40, 10, false);
        o.scroll_past_end = false;
        scroll_by(&doc, &o, &mut scroll, 100);
        assert_eq!(scroll.top_line, 20);
        scroll_by(&doc, &o, &mut scroll, -100);
        assert_eq!(scroll.top_line, 0);
        o.scroll_past_end = true;
        scroll_by(&doc, &o, &mut scroll, 100);
        assert_eq!(scroll.top_line, 29);
    }

    #[test]
    fn tabs_and_wide_chars_screen_to_pos() {
        let doc = Document::new("\t你好a");
        let mut scroll = EditorScroll::default();
        let o = opts(20, 4, false);
        let view = build_view(Path::new("u.txt"), &doc, None, &Decorations::default(), &o, &mut scroll);
        // tab_size=2 -> '\t' occupies cells 0..2, '你' cells 2..4, '好' cells 4..6, 'a' cell 6
        assert_eq!(screen_to_pos(&view, 0, 0), Some(CursorPos::new(0, 0)));
        assert_eq!(screen_to_pos(&view, 0, 1), Some(CursorPos::new(0, 0)));
        assert_eq!(screen_to_pos(&view, 0, 2), Some(CursorPos::new(0, 1)));
        assert_eq!(screen_to_pos(&view, 0, 3), Some(CursorPos::new(0, 1)));
        assert_eq!(screen_to_pos(&view, 0, 4), Some(CursorPos::new(0, 2)));
        assert_eq!(screen_to_pos(&view, 0, 6), Some(CursorPos::new(0, 3)));
        assert_eq!(screen_to_pos(&view, 0, 9), Some(CursorPos::new(0, 4)));
    }
}
