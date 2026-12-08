//! Myers line diff + word diff, and flattening a diff document into drawable rows.

use std::path::Path;
use std::time::Duration;

use similar::{Algorithm, DiffOp, TextDiff, capture_diff_slices};

use crate::types::{
    DiffDoc, DiffFile, DiffHunk, DiffLayout, DiffLine, DiffLineKind, DiffRow, FileStatus, WordSpan,
};

/// Unchanged lines kept around each change before the rest collapse into a `Gap`.
pub const CONTEXT_LINES: usize = 3;

const WORD_DIFF_MAX_CHARS: usize = 1000;
const WORD_DIFF_SIMILARITY: f64 = 0.35;
const SCOPE_SCAN_LIMIT: usize = 4000;

/// Split text into LF-normalized lines (stripping trailing `\r` and a final empty element
/// after a trailing `\n`), matching druk's `splitLines`.
fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

/// Leading whitespace count (bytes) used for indentation-based scope detection.
fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// Returns true if a line cannot be an enclosing scope heading (blank, closing delimiter, comment).
fn is_not_a_scope(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.is_empty()
        || trimmed.starts_with(')')
        || trimmed.starts_with(']')
        || trimmed.starts_with('}')
        || trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || trimmed.starts_with('#')
        || trimmed.starts_with("--")
}

/// Find the nearest less-indented scope line above `at`, matching druk's `enclosingScope`.
fn enclosing_scope(lines: &[&str], at: usize) -> Option<String> {
    let end = lines.len().min(at.saturating_add(8));
    let mut base: Option<usize> = None;
    for line in &lines[at.min(lines.len())..end] {
        if !line.trim().is_empty() {
            base = Some(indent_of(line));
            break;
        }
    }
    let base = base?;
    if base == 0 {
        return None;
    }
    let floor = at.saturating_sub(SCOPE_SCAN_LIMIT);
    for i in (floor..at.min(lines.len())).rev() {
        let line = lines[i];
        if is_not_a_scope(line) || indent_of(line) >= base {
            continue;
        }
        return Some(line.trim().to_string());
    }
    None
}

/// Token slice for word-level diffing, tracking char indices (not byte offsets).
struct Token<'a> {
    text: &'a str,
    char_start: usize,
    char_end: usize,
    is_ws: bool,
}

/// Tokenize a line into word runs (`[\p{L}\p{N}_]+`), whitespace runs (`\s+`),
/// or single punctuation characters, recording char indices.
fn tokenize(s: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut iter = s.char_indices().enumerate().peekable();
    while let Some((char_start, (byte_start, ch))) = iter.next() {
        if ch.is_alphanumeric() || ch == '_' {
            let mut char_end = char_start + 1;
            let mut byte_end = byte_start + ch.len_utf8();
            while let Some(&(ci, (bi, c))) = iter.peek() {
                if c.is_alphanumeric() || c == '_' {
                    char_end = ci + 1;
                    byte_end = bi + c.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            tokens.push(Token {
                text: &s[byte_start..byte_end],
                char_start,
                char_end,
                is_ws: false,
            });
        } else if ch.is_whitespace() {
            let mut char_end = char_start + 1;
            let mut byte_end = byte_start + ch.len_utf8();
            while let Some(&(ci, (bi, c))) = iter.peek() {
                if c.is_whitespace() {
                    char_end = ci + 1;
                    byte_end = bi + c.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            tokens.push(Token {
                text: &s[byte_start..byte_end],
                char_start,
                char_end,
                is_ws: true,
            });
        } else {
            let byte_end = byte_start + ch.len_utf8();
            tokens.push(Token {
                text: &s[byte_start..byte_end],
                char_start,
                char_end: char_start + 1,
                is_ws: false,
            });
        }
    }
    tokens
}

fn solid_chars(s: &str) -> usize {
    s.chars().filter(|c| !c.is_whitespace()).count()
}

/// Merge adjacent changed tokens (and unchanged whitespace sandwiched between them) into spans.
fn collect_changed_spans(tokens: &[Token<'_>], changed: &[bool]) -> Vec<WordSpan> {
    let mut out: Vec<WordSpan> = Vec::new();
    let mut pending_space: Option<(usize, usize)> = None;

    for (tok, &is_changed) in tokens.iter().zip(changed.iter()) {
        if is_changed {
            if let Some(last) = out.last_mut() {
                if last.end == tok.char_start || pending_space.is_some_and(|(s, _)| s == last.end) {
                    last.end = tok.char_end;
                    pending_space = None;
                    continue;
                }
            }
            out.push(WordSpan { start: tok.char_start, end: tok.char_end });
            pending_space = None;
        } else if tok.is_ws && out.last().is_some_and(|last| last.end == tok.char_start) {
            pending_space = Some((tok.char_start, tok.char_end));
        } else {
            pending_space = None;
        }
    }
    out
}

/// Changed char ranges between a removed line and its paired added line.
pub fn word_spans(old_line: &str, new_line: &str) -> (Vec<WordSpan>, Vec<WordSpan>) {
    if old_line == new_line
        || old_line.chars().count() > WORD_DIFF_MAX_CHARS
        || new_line.chars().count() > WORD_DIFF_MAX_CHARS
    {
        return (Vec::new(), Vec::new());
    }

    let left = tokenize(old_line);
    let right = tokenize(new_line);
    let left_strs: Vec<&str> = left.iter().map(|t| t.text).collect();
    let right_strs: Vec<&str> = right.iter().map(|t| t.text).collect();

    let ops = capture_diff_slices(Algorithm::Myers, &left_strs, &right_strs);

    let mut left_changed = vec![true; left.len()];
    let mut right_changed = vec![true; right.len()];
    let mut shared = 0usize;

    for op in ops {
        if let DiffOp::Equal { old_index, new_index, len } = op {
            for k in 0..len {
                left_changed[old_index + k] = false;
                right_changed[new_index + k] = false;
                let tok = &left[old_index + k];
                if !tok.is_ws {
                    shared += tok.char_end - tok.char_start;
                }
            }
        }
    }

    let total = solid_chars(old_line).max(solid_chars(new_line));
    if total == 0 || (shared as f64) / (total as f64) < WORD_DIFF_SIMILARITY {
        return (Vec::new(), Vec::new());
    }

    (
        collect_changed_spans(&left, &left_changed),
        collect_changed_spans(&right, &right_changed),
    )
}

/// Pair contiguous `Removed` followed by `Added` runs inside a hunk and fill their `words`.
fn populate_word_spans(lines: &mut [DiffLine]) {
    let mut i = 0;
    while i < lines.len() {
        if lines[i].kind != DiffLineKind::Removed {
            i += 1;
            continue;
        }
        let del_start = i;
        while i < lines.len() && lines[i].kind == DiffLineKind::Removed {
            i += 1;
        }
        let del_end = i;
        let add_start = i;
        while i < lines.len() && lines[i].kind == DiffLineKind::Added {
            i += 1;
        }
        let add_end = i;

        let pairs = (del_end - del_start).min(add_end - add_start);
        for k in 0..pairs {
            let (old_w, new_w) = word_spans(&lines[del_start + k].text, &lines[add_start + k].text);
            lines[del_start + k].words = old_w;
            lines[add_start + k].words = new_w;
        }
    }
}

/// Diff two texts into one file entry (hunks with `CONTEXT_LINES` context, word spans
/// on paired removed/added lines, added/removed counts).
pub fn diff_texts(path: &Path, rel: &str, status: FileStatus, old: &str, new: &str) -> DiffFile {
    let old_lines = split_lines(old);
    let new_lines = split_lines(new);

    let mut cfg = TextDiff::configure();
    cfg.algorithm(Algorithm::Myers).timeout(Duration::from_secs(2));
    let diff = cfg.diff_slices(&old_lines, &new_lines);

    let mut hunks = Vec::new();
    let mut added = 0usize;
    let mut removed = 0usize;

    for group in diff.grouped_ops(CONTEXT_LINES) {
        if group.is_empty() {
            continue;
        }
        let first_old = group[0].old_range().start;
        let last_old = group[group.len() - 1].old_range().end;
        let first_new = group[0].new_range().start;
        let last_new = group[group.len() - 1].new_range().end;

        let old_len = last_old - first_old;
        let new_len = last_new - first_new;
        let old_start = if old_len == 0 { first_old } else { first_old + 1 };
        let new_start = if new_len == 0 { first_new } else { first_new + 1 };

        let mut lines = Vec::new();
        let mut first_change_new: Option<usize> = None;

        for op in &group {
            match *op {
                DiffOp::Equal { old_index, new_index, len } => {
                    for k in 0..len {
                        lines.push(DiffLine {
                            kind: DiffLineKind::Context,
                            old_no: Some(old_index + k + 1),
                            new_no: Some(new_index + k + 1),
                            text: old_lines[old_index + k].to_string(),
                            words: Vec::new(),
                        });
                    }
                }
                DiffOp::Delete { old_index, old_len: dlen, new_index } => {
                    if first_change_new.is_none() {
                        first_change_new = Some(new_index);
                    }
                    for k in 0..dlen {
                        lines.push(DiffLine {
                            kind: DiffLineKind::Removed,
                            old_no: Some(old_index + k + 1),
                            new_no: None,
                            text: old_lines[old_index + k].to_string(),
                            words: Vec::new(),
                        });
                        removed += 1;
                    }
                }
                DiffOp::Insert { new_index, new_len: alen, .. } => {
                    if first_change_new.is_none() {
                        first_change_new = Some(new_index);
                    }
                    for k in 0..alen {
                        lines.push(DiffLine {
                            kind: DiffLineKind::Added,
                            old_no: None,
                            new_no: Some(new_index + k + 1),
                            text: new_lines[new_index + k].to_string(),
                            words: Vec::new(),
                        });
                        added += 1;
                    }
                }
                DiffOp::Replace { old_index, old_len: dlen, new_index, new_len: alen } => {
                    if first_change_new.is_none() {
                        first_change_new = Some(new_index);
                    }
                    for k in 0..dlen {
                        lines.push(DiffLine {
                            kind: DiffLineKind::Removed,
                            old_no: Some(old_index + k + 1),
                            new_no: None,
                            text: old_lines[old_index + k].to_string(),
                            words: Vec::new(),
                        });
                        removed += 1;
                    }
                    for k in 0..alen {
                        lines.push(DiffLine {
                            kind: DiffLineKind::Added,
                            old_no: None,
                            new_no: Some(new_index + k + 1),
                            text: new_lines[new_index + k].to_string(),
                            words: Vec::new(),
                        });
                        added += 1;
                    }
                }
            }
        }

        populate_word_spans(&mut lines);
        let scope = if !new_lines.is_empty() {
            enclosing_scope(&new_lines, first_change_new.unwrap_or(first_new))
        } else {
            enclosing_scope(&old_lines, first_old)
        };

        hunks.push(DiffHunk { old_start, old_len, new_start, new_len, scope, lines });
    }

    DiffFile {
        path: path.to_path_buf(),
        rel: rel.to_string(),
        old_rel: None,
        status,
        area: None,
        binary: false,
        hunks,
        added,
        removed,
        folded: false,
        viewed: None,
    }
}

/// Unquote a git C-quoted path (`"..."` with octal escapes `\NNN` and standard escapes).
fn unquote_git_path(raw: &str) -> String {
    let trimmed = raw.trim_end_matches('\r');
    let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return trimmed.to_string();
    };
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'n' => {
                    out.push(b'\n');
                    i += 1;
                }
                b'r' => {
                    out.push(b'\r');
                    i += 1;
                }
                b't' => {
                    out.push(b'\t');
                    i += 1;
                }
                b'\\' => {
                    out.push(b'\\');
                    i += 1;
                }
                b'"' => {
                    out.push(b'"');
                    i += 1;
                }
                b'0'..=b'7' => {
                    let mut val = 0u8;
                    let mut count = 0;
                    while count < 3 && i < bytes.len() && (b'0'..=b'7').contains(&bytes[i]) {
                        val = val.wrapping_mul(8).wrapping_add(bytes[i] - b'0');
                        i += 1;
                        count += 1;
                    }
                    out.push(val);
                }
                other => {
                    out.push(other);
                    i += 1;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Strip `a/` or `b/` (or `/dev/null`) from a unified diff header path (`--- ` / `+++ `).
fn parse_header_path(raw: &str, prefix: &str) -> Option<String> {
    // Unified diffs can include a trailing tab + timestamp after the path.
    let path_part = raw.split('\t').next().unwrap_or(raw).trim_end_matches('\r');
    if path_part == "/dev/null" {
        return None;
    }
    let unquoted = unquote_git_path(path_part);
    Some(unquoted.strip_prefix(prefix).unwrap_or(&unquoted).to_string())
}

/// Extract `(old_rel, new_rel)` from `diff --git a/... b/...`.
fn parse_diff_git_line(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("diff --git ")?.trim_end_matches('\r');
    if rest.starts_with('"') {
        // Parse quoted first token, space, then second token (quoted or unquoted).
        let bytes = rest.as_bytes();
        let mut i = 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                i += 1;
                break;
            }
            i += 1;
        }
        let first = unquote_git_path(&rest[..i]);
        let second = unquote_git_path(rest[i..].trim_start());
        let a = first.strip_prefix("a/").unwrap_or(&first).to_string();
        let b = second.strip_prefix("b/").unwrap_or(&second).to_string();
        return Some((a, b));
    }
    // Find the ` b/` delimiter (or ` "b/` if only the second path is quoted).
    if let Some(idx) = rest.find(" \"b/") {
        let first = &rest[..idx];
        let second = unquote_git_path(rest[idx + 1..].trim());
        let a = first.strip_prefix("a/").unwrap_or(first).to_string();
        let b = second.strip_prefix("b/").unwrap_or(&second).to_string();
        return Some((a, b));
    }
    // Common case: unquoted `a/<path> b/<path>`. If the path has spaces and old == new,
    // split at the midpoint; otherwise split on ` b/`.
    if let Some(stripped) = rest.strip_prefix("a/") {
        if let Some((a, b)) = split_git_ab_paths(stripped) {
            return Some((a.to_string(), b.to_string()));
        }
    }
    let (first, second) = rest.split_once(' ')?;
    Some((
        first.strip_prefix("a/").unwrap_or(first).to_string(),
        second.strip_prefix("b/").unwrap_or(second).to_string(),
    ))
}

fn split_git_ab_paths(after_a: &str) -> Option<(&str, &str)> {
    // Check if the two halves around ` b/` are identical (handles filenames containing " b/").
    let bytes = after_a.as_bytes();
    let mid = bytes.len().checked_sub(3)? / 2;
    if bytes.len() >= 3 && (bytes.len() - 3) % 2 == 0 && &bytes[mid..mid + 3] == b" b/" {
        let left = &after_a[..mid];
        let right = &after_a[mid + 3..];
        if left == right {
            return Some((left, right));
        }
    }
    after_a.split_once(" b/")
}

/// Parse `@@ -old_start[,old_len] +new_start[,new_len] @@[ scope]`.
fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize, usize, Option<String>)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, after) = rest.split_once(" @@")?;
    let (old_part, new_part) = ranges.split_once(" +")?;

    let (old_start, old_len) = parse_range(old_part)?;
    let (new_start, new_len) = parse_range(new_part)?;
    let scope_raw = after.trim_end_matches('\r').trim();
    let scope = if scope_raw.is_empty() { None } else { Some(scope_raw.to_string()) };
    Some((old_start, old_len, new_start, new_len, scope))
}

fn parse_range(part: &str) -> Option<(usize, usize)> {
    if let Some((start_s, len_s)) = part.split_once(',') {
        Some((start_s.parse().ok()?, len_s.parse().ok()?))
    } else {
        Some((part.parse().ok()?, 1))
    }
}

struct PendingFile {
    old_path: Option<String>,
    new_path: Option<String>,
    rename_from: Option<String>,
    rename_to: Option<String>,
    is_new: bool,
    is_deleted: bool,
    binary: bool,
    hunks: Vec<DiffHunk>,
    added: usize,
    removed: usize,
}

impl PendingFile {
    fn new() -> Self {
        Self {
            old_path: None,
            new_path: None,
            rename_from: None,
            rename_to: None,
            is_new: false,
            is_deleted: false,
            binary: false,
            hunks: Vec::new(),
            added: 0,
            removed: 0,
        }
    }

    fn finish(mut self, root: &Path) -> Option<DiffFile> {
        for hunk in &mut self.hunks {
            populate_word_spans(&mut hunk.lines);
        }
        let rel = if self.is_deleted {
            self.rename_from.clone().or(self.old_path.clone()).or(self.new_path.clone())?
        } else {
            self.rename_to.clone().or(self.new_path.clone()).or(self.old_path.clone())?
        };
        if rel.is_empty() {
            return None;
        }
        let old_rel = self.rename_from.filter(|old| old != &rel).or_else(|| {
            if !self.is_new && !self.is_deleted {
                self.old_path.as_ref().filter(|old| *old != &rel).cloned()
            } else {
                None
            }
        });
        let status = if self.is_new {
            FileStatus::Added
        } else if self.is_deleted {
            FileStatus::Deleted
        } else {
            FileStatus::Modified
        };
        Some(DiffFile {
            path: root.join(&rel),
            rel,
            old_rel,
            status,
            area: None,
            binary: self.binary,
            hunks: self.hunks,
            added: self.added,
            removed: self.removed,
            folded: false,
            viewed: None,
        })
    }
}

/// Parse `git diff` unified output into files (used by core::git; public for tests).
pub fn parse_unified(root: &Path, patch: &str) -> Vec<DiffFile> {
    let mut files: Vec<DiffFile> = Vec::new();
    let mut current: Option<PendingFile> = None;
    let mut cur_hunk: Option<DiffHunk> = None;
    let mut old_cur = 0usize;
    let mut new_cur = 0usize;
    let mut old_rem = 0usize;
    let mut new_rem = 0usize;

    let flush_hunk = |file: &mut Option<PendingFile>, hunk: &mut Option<DiffHunk>| {
        if let (Some(f), Some(h)) = (file.as_mut(), hunk.take()) {
            f.hunks.push(h);
        }
    };

    let flush_file = |files: &mut Vec<DiffFile>,
                      file: &mut Option<PendingFile>,
                      hunk: &mut Option<DiffHunk>| {
        flush_hunk(file, hunk);
        if let Some(f) = file.take() {
            if let Some(done) = f.finish(root) {
                files.push(done);
            }
        }
    };

    for raw_line in patch.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if line.starts_with("diff --git ") {
            flush_file(&mut files, &mut current, &mut cur_hunk);
            let mut pf = PendingFile::new();
            if let Some((a, b)) = parse_diff_git_line(line) {
                pf.old_path = Some(a);
                pf.new_path = Some(b);
            }
            current = Some(pf);
            old_rem = 0;
            new_rem = 0;
            continue;
        }

        // Bare unified diff without `diff --git ` (e.g. `diff -u` output).
        if cur_hunk.is_none() {
            if let Some(rest) = line.strip_prefix("--- ") {
                if current.as_ref().is_some_and(|f| !f.hunks.is_empty()) {
                    flush_file(&mut files, &mut current, &mut cur_hunk);
                }
                let pf = current.get_or_insert_with(PendingFile::new);
                match parse_header_path(rest, "a/") {
                    Some(p) => pf.old_path = Some(p),
                    None => pf.is_new = true,
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("+++ ") {
                let pf = current.get_or_insert_with(PendingFile::new);
                match parse_header_path(rest, "b/") {
                    Some(p) => pf.new_path = Some(p),
                    None => pf.is_deleted = true,
                }
                continue;
            }
        }

        if let Some((old_start, old_len, new_start, new_len, scope)) = parse_hunk_header(line) {
            flush_hunk(&mut current, &mut cur_hunk);
            let _ = current.get_or_insert_with(PendingFile::new);
            old_cur = old_start;
            new_cur = new_start;
            old_rem = old_len;
            new_rem = new_len;
            cur_hunk = Some(DiffHunk {
                old_start,
                old_len,
                new_start,
                new_len,
                scope,
                lines: Vec::new(),
            });
            continue;
        }

        if let (Some(pf), Some(hunk)) = (current.as_mut(), cur_hunk.as_mut()) {
            if line.starts_with('\\') {
                // `\ No newline at end of file`
                continue;
            }
            if old_rem > 0 || new_rem > 0 {
                if let Some(rest) = line.strip_prefix(' ') {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Context,
                        old_no: Some(old_cur),
                        new_no: Some(new_cur),
                        text: rest.to_string(),
                        words: Vec::new(),
                    });
                    old_cur += 1;
                    new_cur += 1;
                    old_rem = old_rem.saturating_sub(1);
                    new_rem = new_rem.saturating_sub(1);
                    continue;
                }
                if let Some(rest) = line.strip_prefix('-') {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Removed,
                        old_no: Some(old_cur),
                        new_no: None,
                        text: rest.to_string(),
                        words: Vec::new(),
                    });
                    old_cur += 1;
                    old_rem = old_rem.saturating_sub(1);
                    pf.removed += 1;
                    continue;
                }
                if let Some(rest) = line.strip_prefix('+') {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Added,
                        old_no: None,
                        new_no: Some(new_cur),
                        text: rest.to_string(),
                        words: Vec::new(),
                    });
                    new_cur += 1;
                    new_rem = new_rem.saturating_sub(1);
                    pf.added += 1;
                    continue;
                }
                if line.is_empty() && old_rem > 0 && new_rem > 0 {
                    // Some diff producers strip the leading space on blank context lines.
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Context,
                        old_no: Some(old_cur),
                        new_no: Some(new_cur),
                        text: String::new(),
                        words: Vec::new(),
                    });
                    old_cur += 1;
                    new_cur += 1;
                    old_rem = old_rem.saturating_sub(1);
                    new_rem = new_rem.saturating_sub(1);
                    continue;
                }
            }
            // Past the end of this hunk; fall through to check header metadata.
            flush_hunk(&mut current, &mut cur_hunk);
            if let Some(rest) = line.strip_prefix("--- ") {
                flush_file(&mut files, &mut current, &mut cur_hunk);
                let mut next = PendingFile::new();
                match parse_header_path(rest, "a/") {
                    Some(p) => next.old_path = Some(p),
                    None => next.is_new = true,
                }
                current = Some(next);
                continue;
            }
        }

        if let Some(pf) = current.as_mut() {
            if line.starts_with("new file mode ") {
                pf.is_new = true;
            } else if line.starts_with("deleted file mode ") {
                pf.is_deleted = true;
            } else if let Some(from) = line.strip_prefix("rename from ") {
                pf.rename_from = Some(unquote_git_path(from));
            } else if let Some(to) = line.strip_prefix("rename to ") {
                pf.rename_to = Some(unquote_git_path(to));
            } else if let Some(from) = line.strip_prefix("copy from ") {
                pf.rename_from = Some(unquote_git_path(from));
            } else if let Some(to) = line.strip_prefix("copy to ") {
                pf.rename_to = Some(unquote_git_path(to));
            } else if (line.starts_with("Binary files ") && line.ends_with(" differ"))
                || line == "GIT binary patch"
            {
                pf.binary = true;
            }
        }
    }

    flush_file(&mut files, &mut current, &mut cur_hunk);
    files
}

fn hunk_start_zero(start: usize, len: usize) -> usize {
    if len == 0 { start } else { start.saturating_sub(1) }
}

fn hunk_header_text(hunk: &DiffHunk) -> String {
    match hunk.scope.as_deref().filter(|s| !s.is_empty()) {
        Some(scope) => format!(
            "@@ -{},{} +{},{} @@ {}",
            hunk.old_start, hunk.old_len, hunk.new_start, hunk.new_len, scope
        ),
        None => format!(
            "@@ -{},{} +{},{} @@",
            hunk.old_start, hunk.old_len, hunk.new_start, hunk.new_len
        ),
    }
}

fn flush_split_block(
    rows: &mut Vec<DiffRow>,
    file: usize,
    dels: &mut Vec<DiffLine>,
    adds: &mut Vec<DiffLine>,
) {
    let n = dels.len().max(adds.len());
    for i in 0..n {
        rows.push(DiffRow::Split {
            file,
            left: dels.get(i).cloned(),
            right: adds.get(i).cloned(),
        });
    }
    dels.clear();
    adds.clear();
}

/// Rows for a page: per file a `FileHeader`; unless folded, per hunk a `HunkHeader`,
/// its lines (`Line` inline / `Split` paired), `Gap` between hunks, `Binary` for
/// binary files; `Blank` between files.
pub fn diff_rows(doc: &DiffDoc, layout: DiffLayout) -> Vec<DiffRow> {
    let mut rows = Vec::new();

    for (file_idx, file) in doc.files.iter().enumerate() {
        if file_idx > 0 {
            rows.push(DiffRow::Blank);
        }

        rows.push(DiffRow::FileHeader {
            file: file_idx,
            rel: file.rel.clone(),
            old_rel: file.old_rel.clone(),
            status: file.status,
            added: file.added,
            removed: file.removed,
            folded: file.folded,
            viewed: file.viewed,
        });

        if file.folded {
            continue;
        }

        if file.binary {
            rows.push(DiffRow::Binary { file: file_idx });
            continue;
        }

        let mut prev_old_end = 0usize;
        let mut prev_new_end = 0usize;

        for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
            let old_s = hunk_start_zero(hunk.old_start, hunk.old_len);
            let new_s = hunk_start_zero(hunk.new_start, hunk.new_len);

            if hunk_idx > 0 {
                let old_gap = old_s.saturating_sub(prev_old_end);
                let new_gap = new_s.saturating_sub(prev_new_end);
                let hidden = old_gap.min(new_gap);
                if hidden > 0 {
                    rows.push(DiffRow::Gap { file: file_idx, hidden });
                }
            }

            rows.push(DiffRow::HunkHeader { file: file_idx, text: hunk_header_text(hunk) });

            match layout {
                DiffLayout::Inline => {
                    for line in &hunk.lines {
                        rows.push(DiffRow::Line { file: file_idx, line: line.clone() });
                    }
                }
                DiffLayout::Split => {
                    let mut dels: Vec<DiffLine> = Vec::new();
                    let mut adds: Vec<DiffLine> = Vec::new();
                    for line in &hunk.lines {
                        match line.kind {
                            DiffLineKind::Context => {
                                flush_split_block(&mut rows, file_idx, &mut dels, &mut adds);
                                rows.push(DiffRow::Split {
                                    file: file_idx,
                                    left: Some(line.clone()),
                                    right: Some(line.clone()),
                                });
                            }
                            DiffLineKind::Removed => {
                                if !adds.is_empty() {
                                    flush_split_block(&mut rows, file_idx, &mut dels, &mut adds);
                                }
                                dels.push(line.clone());
                            }
                            DiffLineKind::Added => {
                                adds.push(line.clone());
                            }
                        }
                    }
                    flush_split_block(&mut rows, file_idx, &mut dels, &mut adds);
                }
            }

            prev_old_end = old_s + hunk.old_len;
            prev_new_end = new_s + hunk.new_len;
        }
    }

    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::PageKind;
    use std::path::PathBuf;

    #[test]
    fn word_spans_highlights_changed_tokens_in_char_indices() {
        let (old, new) = word_spans("let héllo = 1;", "let héllo = 2;");
        assert_eq!(old, vec![WordSpan { start: 12, end: 13 }]);
        assert_eq!(new, vec![WordSpan { start: 12, end: 13 }]);
    }

    #[test]
    fn word_spans_merges_across_whitespace_and_rejects_unrelated() {
        let (old, new) = word_spans("const a = foo bar baz;", "const a = qux quux baz;");
        assert_eq!(old, vec![WordSpan { start: 10, end: 17 }]);
        assert_eq!(new, vec![WordSpan { start: 10, end: 18 }]);

        let (u_old, u_new) = word_spans("completely different line", "xyz1234567890");
        assert!(u_old.is_empty());
        assert!(u_new.is_empty());
    }

    #[test]
    fn diff_texts_builds_hunks_with_context_scope_and_word_spans() {
        let old = "\
fn demo() {
    let a = 1;
    let b = 2;
    let c = 3;
    let d = 4;
    let e = 5;
    let f = 6;
    let g = 7;
    let h = 8;
    let i = 9;
}
";
        let new = "\
fn demo() {
    let a = 10;
    let b = 2;
    let c = 3;
    let d = 4;
    let e = 5;
    let f = 6;
    let g = 7;
    let h = 8;
    let i = 90;
}
";
        let file = diff_texts(Path::new("/repo/a.rs"), "a.rs", FileStatus::Modified, old, new);
        assert_eq!(file.added, 2);
        assert_eq!(file.removed, 2);
        assert_eq!(file.hunks.len(), 2);
        assert_eq!(file.hunks[0].scope.as_deref(), Some("fn demo() {"));
        assert_eq!(file.hunks[1].scope.as_deref(), Some("fn demo() {"));

        let rem = file.hunks[0]
            .lines
            .iter()
            .find(|l| l.kind == DiffLineKind::Removed)
            .expect("removed line");
        assert_eq!(rem.old_no, Some(2));
        assert!(!rem.words.is_empty());
    }

    #[test]
    fn parse_unified_handles_modify_add_delete_rename_and_binary() {
        let patch = "\
diff --git a/src/old.rs b/src/new.rs
similarity index 90%
rename from src/old.rs
rename to src/new.rs
--- a/src/old.rs
+++ b/src/new.rs
@@ -1,3 +1,3 @@ fn main()
 fn main() {
-    println!(\"old\");
+    println!(\"new\");
 }
diff --git a/added.txt b/added.txt
new file mode 100644
--- /dev/null
+++ b/added.txt
@@ -0,0 +1,2 @@
+hello
+world
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
--- a/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
diff --git a/img.png b/img.png
new file mode 100644
Binary files /dev/null and b/img.png differ
";
        let files = parse_unified(Path::new("/repo"), patch);
        assert_eq!(files.len(), 4);

        assert_eq!(files[0].rel, "src/new.rs");
        assert_eq!(files[0].old_rel.as_deref(), Some("src/old.rs"));
        assert_eq!(files[0].status, FileStatus::Modified);
        assert_eq!(files[0].added, 1);
        assert_eq!(files[0].removed, 1);
        assert_eq!(files[0].hunks[0].scope.as_deref(), Some("fn main()"));
        assert!(!files[0].hunks[0].lines[1].words.is_empty());

        assert_eq!(files[1].rel, "added.txt");
        assert_eq!(files[1].status, FileStatus::Added);
        assert_eq!(files[1].added, 2);
        assert_eq!(files[1].removed, 0);

        assert_eq!(files[2].rel, "gone.txt");
        assert_eq!(files[2].status, FileStatus::Deleted);
        assert_eq!(files[2].added, 0);
        assert_eq!(files[2].removed, 1);

        assert_eq!(files[3].rel, "img.png");
        assert!(files[3].binary);
        assert_eq!(files[3].status, FileStatus::Added);
    }

    #[test]
    fn diff_rows_inline_and_split_with_gap_fold_binary_and_blank() {
        let old = (1..=20).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n") + "\n";
        let new = (1..=20)
            .map(|i| match i {
                2 => "line 2 edited".into(),
                19 => "line 19 edited".into(),
                _ => format!("line {i}"),
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let f1 = diff_texts(&PathBuf::from("/r/a.txt"), "a.txt", FileStatus::Modified, &old, &new);
        let mut f2 = diff_texts(&PathBuf::from("/r/b.txt"), "b.txt", FileStatus::Added, "", "hi\n");
        f2.folded = true;
        let f3 = DiffFile {
            path: PathBuf::from("/r/c.bin"),
            rel: "c.bin".into(),
            old_rel: None,
            status: FileStatus::Modified,
            area: None,
            binary: true,
            hunks: Vec::new(),
            added: 0,
            removed: 0,
            folded: false,
            viewed: None,
        };
        let doc = DiffDoc {
            kind: PageKind::AllChanges,
            title: "Uncommitted changes".into(),
            subtitle: None,
            files: vec![f1, f2, f3],
            empty: "No file changes.".into(),
        };

        let inline = diff_rows(&doc, DiffLayout::Inline);
        assert!(inline.iter().any(|r| matches!(r, DiffRow::Gap { file: 0, hidden } if *hidden > 0)));
        assert!(inline.iter().any(|r| matches!(r, DiffRow::Binary { file: 2 })));
        assert_eq!(inline.iter().filter(|r| matches!(r, DiffRow::Blank)).count(), 2);
        // Folded file 1 only produces its FileHeader (no HunkHeader/Line).
        assert!(!inline.iter().any(|r| matches!(r, DiffRow::HunkHeader { file: 1, .. })));

        let split = diff_rows(&doc, DiffLayout::Split);
        let paired = split
            .iter()
            .filter(|r| matches!(r, DiffRow::Split { file: 0, left: Some(l), right: Some(ri) } if l.kind == DiffLineKind::Removed && ri.kind == DiffLineKind::Added))
            .count();
        assert_eq!(paired, 2);
    }
}
