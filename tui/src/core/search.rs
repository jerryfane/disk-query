//! Fuzzy matching, in-file and project search, replace.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::types::{SearchFileGroup, SearchMatch, SearchOptions};

/// Queries shorter than this do not scan the project.
pub const MIN_QUERY: usize = 2;

const SCORE_MATCH: i64 = 10;
const BONUS_CONSECUTIVE: i64 = 16;
const BONUS_BOUNDARY: i64 = 14;
const BONUS_CAMEL: i64 = 10;
const BONUS_BASENAME: i64 = 18;
const BONUS_BASENAME_START: i64 = 24;
const BONUS_EXACT_CASE: i64 = 2;
const PENALTY_GAP: i64 = 2;

fn lower_char(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn is_separator(c: char) -> bool {
    matches!(c, '/' | '\\' | '_' | '-' | '.' | ' ' | ':')
}

/// Subsequence fuzzy score (higher is better) and the matched char indices of
/// `candidate`; None when `query` is not a subsequence. Case-insensitive; rewards
/// consecutive runs, word/path-segment starts and basename hits.
pub fn fuzzy_match(query: &str, candidate: &str) -> Option<(i64, Vec<usize>)> {
    if query.is_empty() {
        return Some((0, Vec::new()));
    }
    let q_orig: Vec<char> = query.chars().collect();
    let c_orig: Vec<char> = candidate.chars().collect();
    let q_len = q_orig.len();
    let c_len = c_orig.len();
    if q_len > c_len {
        return None;
    }

    let q_low: Vec<char> = q_orig.iter().copied().map(lower_char).collect();
    let c_low: Vec<char> = c_orig.iter().copied().map(lower_char).collect();

    // Quick subsequence check before allocating DP tables.
    {
        let mut qi = 0;
        for &ch in &c_low {
            if ch == q_low[qi] {
                qi += 1;
                if qi == q_len {
                    break;
                }
            }
        }
        if qi < q_len {
            return None;
        }
    }

    let base_start = c_orig
        .iter()
        .rposition(|&c| c == '/' || c == '\\')
        .map(|i| i + 1)
        .unwrap_or(0);

    let pos_bonus = |ci: usize, qi: usize| -> i64 {
        let mut bonus = SCORE_MATCH;
        if ci == 0 {
            bonus += BONUS_BOUNDARY;
        } else {
            let prev = c_orig[ci - 1];
            let cur = c_orig[ci];
            if is_separator(prev) {
                bonus += BONUS_BOUNDARY;
            } else if prev.is_lowercase() && cur.is_uppercase() {
                bonus += BONUS_CAMEL;
            }
        }
        if ci >= base_start {
            bonus += BONUS_BASENAME;
            if ci == base_start {
                bonus += BONUS_BASENAME_START;
            }
        }
        if c_orig[ci] == q_orig[qi] {
            bonus += BONUS_EXACT_CASE;
        }
        bonus
    };

    // Fallback to greedy if DP matrix would be huge.
    if q_len * c_len > 20_000 {
        let mut indices = Vec::with_capacity(q_len);
        let mut score = 0i64;
        let mut prev: Option<usize> = None;
        let mut ci = 0;
        for (qi, &qc) in q_low.iter().enumerate() {
            while c_low[ci] != qc {
                ci += 1;
            }
            score += pos_bonus(ci, qi);
            if let Some(p) = prev {
                if ci == p + 1 {
                    score += BONUS_CONSECUTIVE;
                } else {
                    score -= ((ci - p - 1) as i64) * PENALTY_GAP;
                }
            }
            indices.push(ci);
            prev = Some(ci);
            ci += 1;
        }
        score -= c_len as i64;
        return Some((score, indices));
    }

    // DP:
    // match_score[qi][ci] = best score matching q[0..=qi] ending at c[ci]
    // best_score[qi][ci] = best score matching q[0..=qi] ending at <= ci
    const NEG_INF: i64 = i64::MIN / 4;
    let mut match_score = vec![NEG_INF; q_len * c_len];
    let mut best_score = vec![NEG_INF; q_len * c_len];
    let mut best_idx = vec![0usize; q_len * c_len];
    let mut prev_pos = vec![0usize; q_len * c_len];

    for (qi, &qc) in q_low.iter().enumerate() {
        let row = qi * c_len;
        let prev_row = qi.saturating_sub(1) * c_len;
        let mut running_best = NEG_INF;
        let mut running_idx = 0usize;

        for ci in qi..c_len {
            if c_low[ci] == qc {
                let pb = pos_bonus(ci, qi);
                let (score, parent) = if qi == 0 {
                    // Slight preference for earlier start (smaller leading gap).
                    (pb - (ci as i64), 0)
                } else {
                    // Option 1: consecutive from ci - 1
                    let consec = match_score[prev_row + ci - 1];
                    let cand_consec = if consec > NEG_INF / 2 {
                        consec + pb + BONUS_CONSECUTIVE
                    } else {
                        NEG_INF
                    };
                    // Option 2: non-consecutive from best ending at <= ci - 1
                    let prev_b = best_score[prev_row + ci - 1];
                    let prev_i = best_idx[prev_row + ci - 1];
                    let cand_gap = if prev_b > NEG_INF / 2 {
                        let gap = (ci - prev_i - 1) as i64;
                        let extra = if gap == 0 { BONUS_CONSECUTIVE } else { -gap * PENALTY_GAP };
                        prev_b + pb + extra
                    } else {
                        NEG_INF
                    };
                    if cand_consec >= cand_gap {
                        (cand_consec, ci - 1)
                    } else {
                        (cand_gap, prev_i)
                    }
                };
                match_score[row + ci] = score;
                prev_pos[row + ci] = parent;
                if score > running_best {
                    running_best = score;
                    running_idx = ci;
                }
            }
            best_score[row + ci] = running_best;
            best_idx[row + ci] = running_idx;
        }
    }

    let last_row = (q_len - 1) * c_len;
    let best_end_score = best_score[last_row + c_len - 1];
    if best_end_score <= NEG_INF / 2 {
        return None;
    }

    let mut indices = vec![0usize; q_len];
    let mut cur = best_idx[last_row + c_len - 1];
    for qi in (0..q_len).rev() {
        indices[qi] = cur;
        if qi > 0 {
            cur = prev_pos[qi * c_len + cur];
        }
    }

    // Prefer tighter / shallower candidates when match quality ties.
    let final_score = best_end_score - (c_len as i64);
    Some((final_score, indices))
}

/// Rank `candidates` by `fuzzy_match`, best first, at most `limit`: (index, score, matched).
pub fn fuzzy_filter(query: &str, candidates: &[String], limit: usize) -> Vec<(usize, i64, Vec<usize>)> {
    if limit == 0 {
        return Vec::new();
    }
    let mut scored: Vec<(usize, i64, Vec<usize>)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, cand)| {
            let (score, matched) = fuzzy_match(query, cand)?;
            Some((idx, score, matched))
        })
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(limit);
    scored
}

/// VS Code-style file path matcher: exact path-by-path tiers first, falling back to DP
/// fuzzy subsequence matching. Normalizes `/` and `\`, matches case-insensitively (with
/// small exact-case bonus), and returns `(score, matched_char_indices)`.
///
/// Priority tiers (higher score wins):
/// 1. Exact full path match (`+100_000`)
/// 2. Exact basename match (`+60_000`)
/// 3. Exact path prefix from start (`+45_000`, extra bonus on segment/`/` boundary)
/// 4. Contiguous path-segment substring starting at a `/` boundary (`+30_000`)
/// 5. Basename prefix match (`+20_000`)
/// 6. Contiguous substring in basename (`+10_000`) or anywhere in path (`+5_000`)
/// 7. Fallback to DP `fuzzy_match` (clamped below contiguous tiers)
pub fn fuzzy_match_path(query: &str, path: &str) -> Option<(i32, Vec<usize>)> {
    if query.is_empty() {
        return Some((0, Vec::new()));
    }
    let norm = |c: char| if c == '\\' { '/' } else { c };
    let q_orig: Vec<char> = query.chars().map(norm).collect();
    let p_orig: Vec<char> = path.chars().map(norm).collect();
    let q_len = q_orig.len();
    let p_len = p_orig.len();
    if q_len > p_len {
        return None;
    }

    let q_low: Vec<char> = q_orig.iter().copied().map(lower_char).collect();
    let p_low: Vec<char> = p_orig.iter().copied().map(lower_char).collect();

    let base_start = p_orig.iter().rposition(|&c| c == '/').map(|i| i + 1).unwrap_or(0);
    let base_len = p_len - base_start;
    let depth = p_orig.iter().filter(|&&c| c == '/').count() as i32;
    let len_penalty = (p_len as i32).min(1_500) + depth * 8;
    let query_has_slash = q_orig.contains(&'/');

    let exact_case_bonus = |start: usize| -> i32 {
        let mut exact = 0i32;
        for i in 0..q_len {
            if p_orig[start + i] == q_orig[i] {
                exact += 1;
            }
        }
        exact.min(50) * 2
    };
    let slice_eq = |start: usize| -> bool { p_low[start..start + q_len] == q_low[..] };
    let ends_on_boundary = |start: usize| -> bool {
        let end = start + q_len;
        end == p_len || p_orig[end] == '/' || q_orig.last() == Some(&'/')
    };

    // Tier 1: Exact full path match
    if q_len == p_len && slice_eq(0) {
        return Some((100_000 + exact_case_bonus(0), (0..q_len).collect()));
    }

    // Tier 2: Exact basename match
    if q_len == base_len && slice_eq(base_start) {
        return Some((
            60_000 + exact_case_bonus(base_start) - len_penalty,
            (base_start..p_len).collect(),
        ));
    }

    // Tier 3: Exact path prefix from start (e.g. `src/app/` -> `src/app/mod.rs`)
    if slice_eq(0) {
        let seg_bonus = if ends_on_boundary(0) { 1_000 } else { 0 };
        return Some((
            45_000 + seg_bonus + exact_case_bonus(0) - len_penalty,
            (0..q_len).collect(),
        ));
    }

    // Tier 4: Contiguous path-segment substring starting at a `/` boundary
    // (applies when query spans path segments with `/` OR matches a whole directory segment)
    let mut best_seg: Option<(i32, usize)> = None;
    for pos in 1..=p_len - q_len {
        if p_orig[pos - 1] == '/' && slice_eq(pos) {
            let full_seg = ends_on_boundary(pos);
            if query_has_slash || (full_seg && pos < base_start) {
                let mut score = 30_000 + exact_case_bonus(pos) - len_penalty;
                if full_seg {
                    score += 1_000;
                }
                if pos + q_len == p_len {
                    score += 500;
                }
                if best_seg.is_none_or(|(best_s, _)| score > best_s) {
                    best_seg = Some((score, pos));
                }
            }
        }
    }
    if let Some((score, pos)) = best_seg {
        return Some((score, (pos..pos + q_len).collect()));
    }

    // Tier 5: Basename prefix match
    if q_len <= base_len && slice_eq(base_start) {
        return Some((
            20_000 + exact_case_bonus(base_start) - len_penalty,
            (base_start..base_start + q_len).collect(),
        ));
    }

    // Tier 6a: Contiguous substring inside basename
    if q_len <= base_len {
        for pos in base_start..=p_len - q_len {
            if slice_eq(pos) {
                let pos_pen = ((pos - base_start) as i32).min(200) * 2;
                return Some((
                    10_000 + exact_case_bonus(pos) - pos_pen - len_penalty,
                    (pos..pos + q_len).collect(),
                ));
            }
        }
    }

    // Tier 6b: Contiguous substring anywhere in path
    for pos in 0..=p_len - q_len {
        if slice_eq(pos) {
            return Some((
                5_000 + exact_case_bonus(pos) - len_penalty,
                (pos..pos + q_len).collect(),
            ));
        }
    }

    // Tier 7: Fallback to DP fuzzy subsequence match (normalized slashes, clamped below Tier 6)
    let q_norm: String = q_orig.iter().collect();
    let p_norm: String = p_orig.iter().collect();
    let (raw_score, indices) = fuzzy_match(&q_norm, &p_norm)?;
    let in_base = indices.iter().filter(|&&i| i >= base_start).count() as i64;
    let adjusted = raw_score + in_base * 20 - (len_penalty as i64);
    let clamped = adjusted.clamp(-100_000, 4_500) as i32;
    Some((clamped, indices))
}

/// Compile the query per options (literal escaped unless `regex`; `\b…\b` when
/// `whole_word`; `(?i)` unless `case_sensitive`). Err(message) for a bad regex.
pub fn build_regex(query: &str, options: SearchOptions) -> Result<regex::Regex, String> {
    let base = if options.regex { query.to_string() } else { regex::escape(query) };
    let pattern = if options.whole_word { format!(r"\b(?:{base})\b") } else { base };
    regex::RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .multi_line(true)
        .build()
        .map_err(|e| e.to_string())
}

fn find_in_text_with_regex(
    text: &str,
    re: &regex::Regex,
    path: Option<&Path>,
    limit: usize,
) -> Vec<SearchMatch> {
    let mut out = Vec::new();
    for (line_idx, line) in text.split('\n').enumerate() {
        if out.len() >= limit {
            break;
        }
        // Track running byte -> char offset for O(line_len) conversion.
        let mut last_byte = 0usize;
        let mut last_char = 0usize;
        for m in re.find_iter(line) {
            if out.len() >= limit {
                break;
            }
            if m.start() == m.end() {
                continue;
            }
            last_char += line[last_byte..m.start()].chars().count();
            let col = last_char;
            let len_chars = line[m.start()..m.end()].chars().count();
            last_char += len_chars;
            last_byte = m.end();
            out.push(SearchMatch {
                path: path.map(Path::to_path_buf),
                line: line_idx,
                col,
                end_col: col + len_chars,
                preview: line.to_string(),
            });
        }
    }
    out
}

/// Every single-line match in `text` (char columns), in order.
pub fn find_in_text(text: &str, query: &str, options: SearchOptions) -> Result<Vec<SearchMatch>, String> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let re = build_regex(query, options)?;
    Ok(find_in_text_with_regex(text, &re, None, usize::MAX))
}

const BATCH_SIZE: usize = 16;

/// Search every text file under `root` (gitignore-aware, VCS dirs skipped, binaries
/// skipped), calling `on_batch` with groups as files complete; stops early when
/// `cancel` is set or `max_matches` is reached. Returns (matches, files).
pub fn search_project(
    root: &Path,
    query: &str,
    options: SearchOptions,
    cancel: &AtomicBool,
    max_matches: usize,
    on_batch: &mut dyn FnMut(Vec<SearchFileGroup>),
) -> Result<(usize, usize), String> {
    if query.chars().count() < MIN_QUERY || max_matches == 0 {
        return Ok((0, 0));
    }
    let re = build_regex(query, options)?;

    let mut total_matches = 0usize;
    let mut total_files = 0usize;
    let mut batch: Vec<SearchFileGroup> = Vec::with_capacity(BATCH_SIZE);

    for entry in crate::core::fs::project_walker(root).flatten() {
        if cancel.load(Ordering::Relaxed) || total_matches >= max_matches {
            break;
        }
        if entry.depth() == 0 || !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let Ok(loaded) = crate::core::fs::read_text_file(path) else {
            continue;
        };
        let remaining = max_matches - total_matches;
        let matches = find_in_text_with_regex(&loaded.text, &re, Some(path), remaining);
        if matches.is_empty() {
            continue;
        }
        total_matches += matches.len();
        total_files += 1;
        batch.push(SearchFileGroup {
            path: path.to_path_buf(),
            rel: crate::core::fs::rel_slash(root, path),
            matches,
            folded: false,
        });
        if batch.len() >= BATCH_SIZE {
            on_batch(std::mem::take(&mut batch));
        }
    }

    if !batch.is_empty() {
        on_batch(batch);
    }
    Ok((total_matches, total_files))
}

fn char_to_byte(s: &str, char_idx: usize) -> Option<usize> {
    if char_idx == 0 {
        return Some(0);
    }
    let mut count = 0usize;
    for (byte_idx, _) in s.char_indices() {
        if count == char_idx {
            return Some(byte_idx);
        }
        count += 1;
    }
    if count == char_idx { Some(s.len()) } else { None }
}

/// Replace one match (`only`) or every match; returns (new text, replacements).
/// With `regex`, `$1`-style references expand.
pub fn replace_in_text(
    text: &str,
    query: &str,
    replacement: &str,
    options: SearchOptions,
    only: Option<&SearchMatch>,
) -> Result<(String, usize), String> {
    if query.is_empty() {
        return Ok((text.to_string(), 0));
    }
    let re = build_regex(query, options)?;

    if let Some(m) = only {
        let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        let Some(line) = lines.get(m.line) else {
            return Ok((text.to_string(), 0));
        };
        let (Some(start_b), Some(end_b)) = (char_to_byte(line, m.col), char_to_byte(line, m.end_col)) else {
            return Ok((text.to_string(), 0));
        };
        if start_b > end_b || end_b > line.len() {
            return Ok((text.to_string(), 0));
        }
        let expanded = if options.regex {
            // Find the exact capture covering [start_b..end_b] so lookarounds / groups work.
            let mut dst = String::new();
            let mut found = false;
            for caps in re.captures_iter(line) {
                if let Some(full) = caps.get(0)
                    && full.start() == start_b
                    && full.end() == end_b
                {
                    caps.expand(replacement, &mut dst);
                    found = true;
                    break;
                }
            }
            if found {
                dst
            } else if let Some(caps) = re.captures(&line[start_b..end_b]) {
                caps.expand(replacement, &mut dst);
                dst
            } else {
                replacement.to_string()
            }
        } else {
            replacement.to_string()
        };
        let mut new_line = String::with_capacity(line.len() - (end_b - start_b) + expanded.len());
        new_line.push_str(&line[..start_b]);
        new_line.push_str(&expanded);
        new_line.push_str(&line[end_b..]);
        lines[m.line] = new_line;
        return Ok((lines.join("\n"), 1));
    }

    let mut out = String::with_capacity(text.len());
    let mut total = 0usize;
    for (idx, line) in text.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let mut last = 0usize;
        for caps in re.captures_iter(line) {
            let Some(full) = caps.get(0) else { continue };
            if full.start() == full.end() {
                continue;
            }
            out.push_str(&line[last..full.start()]);
            if options.regex {
                caps.expand(replacement, &mut out);
            } else {
                out.push_str(replacement);
            }
            last = full.end();
            total += 1;
        }
        out.push_str(&line[last..]);
    }
    Ok((out, total))
}

/// Apply a project replace across `paths` on disk (skipping files that changed);
/// returns (files changed, replacements).
pub fn replace_in_files(
    paths: &[PathBuf],
    query: &str,
    replacement: &str,
    options: SearchOptions,
) -> Result<(usize, usize), String> {
    if query.is_empty() {
        return Ok((0, 0));
    }
    // Validate the query upfront even if `paths` is empty.
    let _ = build_regex(query, options)?;

    let mut files_changed = 0usize;
    let mut total_replacements = 0usize;

    for path in paths {
        let Ok(loaded) = crate::core::fs::read_text_file(path) else {
            continue;
        };
        let (new_text, count) = replace_in_text(&loaded.text, query, replacement, options, None)?;
        if count == 0 {
            continue;
        }
        // Skip if modified concurrently on disk between read and write.
        if crate::core::fs::mtime_ms(path) != Some(loaded.mtime) {
            continue;
        }
        if crate::core::fs::write_text_file(path, &new_text, loaded.encoding).is_ok() {
            files_changed += 1;
            total_replacements += count;
        }
    }

    Ok((files_changed, total_replacements))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn fuzzy_match_ranking_and_indices() {
        assert_eq!(fuzzy_match("", "anything"), Some((0, vec![])));
        assert_eq!(fuzzy_match("xyz", "abc"), None);

        let (s_base, idx_base) = fuzzy_match("mod", "src/models/mod.rs").unwrap();
        assert_eq!(idx_base, vec![11, 12, 13]); // prefers basename "mod" over "models"
        let (s_deep, _) = fuzzy_match("mod", "src/models/other.rs").unwrap();
        assert!(s_base > s_deep);

        let (s_consec, _) = fuzzy_match("abc", "abc_def").unwrap();
        let (s_spread, _) = fuzzy_match("abc", "a_x_b_y_c").unwrap();
        assert!(s_consec > s_spread);

        let candidates = vec![
            "a/b/c/foo_bar_baz.rs".to_string(),
            "foo.rs".to_string(),
            "unrelated.txt".to_string(),
            "src/foo.rs".to_string(),
        ];
        let ranked = fuzzy_filter("foo", &candidates, 2);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].0, 1); // "foo.rs"
        assert_eq!(ranked[1].0, 3); // "src/foo.rs"
    }

    #[test]
    fn fuzzy_match_path_vscode_tier_ordering() {
        // Exact full path > exact basename > path prefix > segment match > basename prefix > substring > fuzzy
        let (s_exact_path, idx_ep) = fuzzy_match_path("src/app/mod.rs", "src/app/mod.rs").unwrap();
        assert_eq!(idx_ep, (0..14).collect::<Vec<_>>());
        let (s_seg_match, idx_seg) = fuzzy_match_path("src/app/mod.rs", "tui/src/app/mod.rs").unwrap();
        assert_eq!(idx_seg, (4..18).collect::<Vec<_>>());
        assert!(s_exact_path > s_seg_match);

        // Windows backslash normalized to `/`
        let (s_win, idx_win) = fuzzy_match_path(r"src\app\mod.rs", "src/app/mod.rs").unwrap();
        assert_eq!(s_win, s_exact_path);
        assert_eq!(idx_win, idx_ep);

        // Exact basename > basename prefix > basename substring > fuzzy
        let (s_exact_base, idx_eb) = fuzzy_match_path("remote.rs", "src/core/remote.rs").unwrap();
        assert_eq!(idx_eb, (9..18).collect::<Vec<_>>());
        let (s_base_pref, idx_bp) = fuzzy_match_path("remote.rs", "src/core/remote.rs.bak").unwrap();
        assert_eq!(idx_bp, (9..18).collect::<Vec<_>>());
        let (s_base_sub, idx_bs) = fuzzy_match_path("remote.rs", "src/core/my_remote.rs").unwrap();
        assert_eq!(idx_bs, (12..21).collect::<Vec<_>>());
        let (s_fuzzy, _) = fuzzy_match_path("remote.rs", "src/core/r_e_m_o_t_e.rs").unwrap();
        assert!(s_exact_base > s_base_pref);
        assert!(s_base_pref > s_base_sub);
        assert!(s_base_sub > s_fuzzy);

        // Path prefix > segment match > path substring > fuzzy
        let (s_prefix, idx_pref) = fuzzy_match_path("core/remote", "core/remote.rs").unwrap();
        assert_eq!(idx_pref, (0..11).collect::<Vec<_>>());
        let (s_seg, idx_s) = fuzzy_match_path("core/remote", "tui/src/core/remote.rs").unwrap();
        assert_eq!(idx_s, (8..19).collect::<Vec<_>>());
        let (s_path_sub, _) = fuzzy_match_path("core/remote", "tui/src/mycore/remote.rs").unwrap();
        let (s_fuzzy_seg, _) = fuzzy_match_path("core/remote", "tui/src/c_o_r_e/r_e_m_o_t_e.rs").unwrap();
        assert!(s_prefix > s_seg);
        assert!(s_seg > s_path_sub);
        assert!(s_path_sub > s_fuzzy_seg);

        // Path-by-path prefix (`src/app/` matches `src/app/mod.rs` with exact prefix indices)
        let (s_dir_pref, idx_dp) = fuzzy_match_path("src/app/", "src/app/mod.rs").unwrap();
        assert_eq!(idx_dp, (0..8).collect::<Vec<_>>());
        let (s_dir_seg, _) = fuzzy_match_path("src/app/", "tui/src/app/mod.rs").unwrap();
        assert!(s_dir_pref > s_dir_seg);

        // Basename prefix beats interior path substring for bare filename query
        let (s_rem_base, _) = fuzzy_match_path("rem", "src/core/remote.rs").unwrap();
        let (s_rem_dir, _) = fuzzy_match_path("rem", "src/remote/other.rs").unwrap();
        assert!(s_rem_base > s_rem_dir);

        // Non-matching returns None
        assert_eq!(fuzzy_match_path("zzz", "src/app/mod.rs"), None);
        assert_eq!(fuzzy_match_path("", "src/app/mod.rs"), Some((0, vec![])));
    }

    #[test]
    fn find_in_text_options_and_unicode_cols() {
        let text = "héllo foo Foo\nfoobar foo_bar foo\n";
        let hits = find_in_text(text, "foo", SearchOptions::default()).unwrap();
        assert_eq!(hits.len(), 5);
        // "héllo " is 6 chars (7 bytes)
        assert_eq!((hits[0].line, hits[0].col, hits[0].end_col), (0, 6, 9));
        assert_eq!((hits[1].line, hits[1].col, hits[1].end_col), (0, 10, 13));

        let case_hits = find_in_text(
            text,
            "Foo",
            SearchOptions { case_sensitive: true, whole_word: false, regex: false },
        )
        .unwrap();
        assert_eq!(case_hits.len(), 1);
        assert_eq!(case_hits[0].col, 10);

        let word_hits = find_in_text(
            text,
            "foo",
            SearchOptions { case_sensitive: false, whole_word: true, regex: false },
        )
        .unwrap();
        assert_eq!(word_hits.len(), 3); // foo, Foo, trailing foo

        let re_hits = find_in_text(
            text,
            r"f\w+",
            SearchOptions { case_sensitive: true, whole_word: false, regex: true },
        )
        .unwrap();
        assert_eq!(re_hits.len(), 4);

        // Bad regex returns Err.
        assert!(find_in_text(text, "[unclosed", SearchOptions { regex: true, ..Default::default() }).is_err());

        // Zero-length regex does not loop infinitely.
        let empty_re = find_in_text("abc", "a*", SearchOptions { regex: true, ..Default::default() }).unwrap();
        assert_eq!(empty_re.len(), 1);
        assert_eq!((empty_re[0].col, empty_re[0].end_col), (0, 1));
    }

    #[test]
    fn replace_in_text_literal_regex_and_single() {
        // Literal replacement does NOT expand $1.
        let (res, n) = replace_in_text("a b a", "a", "$1", SearchOptions::default(), None).unwrap();
        assert_eq!(res, "$1 b $1");
        assert_eq!(n, 2);

        // Regex replacement expands $1.
        let opts = SearchOptions { regex: true, ..Default::default() };
        let (res, n) = replace_in_text("foo=1 bar=2", r"(\w+)=(\d+)", "$2:$1", opts, None).unwrap();
        assert_eq!(res, "1:foo 2:bar");
        assert_eq!(n, 2);

        // Single match replace with regex expansion.
        let matches = find_in_text("foo=1 bar=2", r"(\w+)=(\d+)", opts).unwrap();
        let (res, n) = replace_in_text("foo=1 bar=2", r"(\w+)=(\d+)", "$2:$1", opts, Some(&matches[1])).unwrap();
        assert_eq!(res, "foo=1 2:bar");
        assert_eq!(n, 1);
    }

    #[test]
    fn search_and_replace_project() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        fs::create_dir(r.join(".git")).unwrap();
        fs::write(r.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(r.join("ignored.txt"), "needle\n").unwrap();
        fs::write(r.join("bin.dat"), b"needle\0binary").unwrap();
        fs::write(r.join("a.txt"), "first needle\r\nsecond needle\r\n").unwrap();
        fs::create_dir(r.join("sub")).unwrap();
        fs::write(r.join("sub/b.txt"), "third needle\n").unwrap();

        let cancel = AtomicBool::new(false);
        let mut groups = Vec::new();
        // Shorter than MIN_QUERY scans nothing.
        let (m0, f0) = search_project(r, "n", SearchOptions::default(), &cancel, 100, &mut |g| groups.extend(g)).unwrap();
        assert_eq!((m0, f0), (0, 0));

        let (m, f) = search_project(r, "needle", SearchOptions::default(), &cancel, 100, &mut |g| groups.extend(g)).unwrap();
        assert_eq!((m, f), (3, 2));
        assert_eq!(groups.len(), 2);

        // Max matches cap.
        let mut capped = Vec::new();
        let (mc, _) = search_project(r, "needle", SearchOptions::default(), &cancel, 2, &mut |g| capped.extend(g)).unwrap();
        assert_eq!(mc, 2);

        // Cancel stops immediately.
        cancel.store(true, Ordering::Relaxed);
        let mut empty = Vec::new();
        let (m_cancel, _) = search_project(r, "needle", SearchOptions::default(), &cancel, 100, &mut |g| empty.extend(g)).unwrap();
        assert_eq!(m_cancel, 0);

        // Replace in files preserves CRLF on a.txt.
        let paths = vec![r.join("a.txt"), r.join("sub/b.txt")];
        let (fc, rc) = replace_in_files(&paths, "needle", "hay", SearchOptions::default()).unwrap();
        assert_eq!((fc, rc), (2, 3));
        assert_eq!(fs::read(r.join("a.txt")).unwrap(), b"first hay\r\nsecond hay\r\n");
        assert_eq!(fs::read_to_string(r.join("sub/b.txt")).unwrap(), "third hay\n");
    }
}
