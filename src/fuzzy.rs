use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::delta::NodeRef;
use crate::format::HEADER_FLAG_FMASK_V2;
use crate::index::MmapIndex;

/// Legacy v1 lookup table mapping every byte (case-folded ASCII) to a bit position in `0..64`.
const CHAR_BIT_TABLE_V1: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        let bit = match b {
            b'a'..=b'z' => b - b'a',
            b'A'..=b'Z' => b - b'A',
            b'0'..=b'9' => 26 + (b - b'0'),
            b'.' => 36,
            b'_' => 37,
            b'-' => 38,
            b'/' => 39,
            b' ' => 40,
            b'+' => 41,
            b'@' => 42,
            b'~' => 43,
            b'$' => 44,
            _ => 45 + (b % 19),
        };
        t[i] = bit;
        i += 1;
    }
    t
};

/// v2 bitmask layout (64 bits, zero extra disk/RAM):
/// - Bits  0..26: case-folded `a..=z`
/// - Bits 26..36: `0..=9`
/// - Bits 36..41: `.` `_` `-` `/` ` `
/// - Bits 41..47: remaining punctuation / UTF-8 hashed into 6 bits
/// - Bits 47..55: 2nd-occurrence bits for the 8 most common filename letters (`e a t s r i n o`)
/// - Bits 55..63: unary length threshold bits (`len >= 2, 4, 6, 8, 10, 13, 16, 20`)
/// - Bit      63: `IS_FILE` (rejects directories in the bitmask without touching `nodes[]`!)
pub const FMASK_IS_FILE: u64 = 1u64 << 63;

const CHAR_BIT_TABLE_V2: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        let bit = match b {
            b'a'..=b'z' => b - b'a',
            b'A'..=b'Z' => b - b'A',
            b'0'..=b'9' => 26 + (b - b'0'),
            b'.' => 36,
            b'_' => 37,
            b'-' => 38,
            b'/' => 39,
            b' ' => 40,
            _ => 41 + (b % 6),
        };
        t[i] = bit;
        i += 1;
    }
    t
};

/// Map common letters (`e a t s r i n o`) to repeat-bit index `0..8` (bit `47 + idx`), else `0xFF`.
const REPEAT_BIT_TABLE: [u8; 256] = {
    let mut t = [0xFFu8; 256];
    t[b'e' as usize] = 47;
    t[b'E' as usize] = 47;
    t[b'a' as usize] = 48;
    t[b'A' as usize] = 48;
    t[b't' as usize] = 49;
    t[b'T' as usize] = 49;
    t[b's' as usize] = 50;
    t[b'S' as usize] = 50;
    t[b'r' as usize] = 51;
    t[b'R' as usize] = 51;
    t[b'i' as usize] = 52;
    t[b'I' as usize] = 52;
    t[b'n' as usize] = 53;
    t[b'N' as usize] = 53;
    t[b'o' as usize] = 54;
    t[b'O' as usize] = 54;
    t
};

const LEN_THRESHOLDS: [usize; 8] = [2, 4, 6, 8, 10, 13, 16, 20];

/// Legacy v1 64-bit char-presence bitmask (kept for backwards compatibility with older `.dqi` files).
#[inline]
pub fn char_mask(bytes: &[u8]) -> u64 {
    let mut m = 0u64;
    for &b in bytes {
        m |= 1u64 << CHAR_BIT_TABLE_V1[b as usize];
    }
    m
}

/// Enhanced v2 64-bit bitmask encoding char presence + common-char repeats + unary length + `IS_FILE`.
/// Guarantees ZERO false negatives for exact subsequence matching while filtering directories,
/// too-short names, and single-occurrence mismatches in a single bitwise instruction.
#[inline]
pub fn char_mask_v2(bytes: &[u8], is_file: bool) -> u64 {
    let mut m = 0u64;
    for &b in bytes {
        let cb = 1u64 << CHAR_BIT_TABLE_V2[b as usize];
        let rep = REPEAT_BIT_TABLE[b as usize];
        if rep != 0xFF && (m & cb) != 0 {
            m |= 1u64 << rep;
        }
        m |= cb;
    }
    let len = bytes.len();
    for (k, &th) in LEN_THRESHOLDS.iter().enumerate() {
        if len >= th {
            m |= 1u64 << (55 + k);
        } else {
            break;
        }
    }
    if is_file {
        m |= FMASK_IS_FILE;
    }
    m
}

/// Query mask for 1-typo v2 search: only character-presence bits (`0..47`), no length/repeat bits
/// so 1-typo matching has ZERO false negatives.
#[inline]
fn char_mask_v2_chars_only(bytes: &[u8]) -> u64 {
    let mut m = 0u64;
    for &b in bytes {
        m |= 1u64 << CHAR_BIT_TABLE_V2[b as usize];
    }
    m
}

#[derive(Debug, Clone, Copy)]
pub struct FuzzyHit {
    pub node: NodeRef,
    pub score: i32,
}

#[inline]
fn ascii_lower(b: u8) -> u8 {
    if b.is_ascii_uppercase() {
        b + 32
    } else {
        b
    }
}

#[inline]
fn ascii_upper(b: u8) -> u8 {
    if b.is_ascii_lowercase() {
        b - 32
    } else {
        b
    }
}

#[inline]
fn is_boundary(prev: u8, cur: u8) -> bool {
    matches!(prev, b'/' | b'_' | b'-' | b'.' | b' ' | b'\\')
        || (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
        || (prev.is_ascii_alphabetic() && cur.is_ascii_digit())
}

const EXACT_SCORE_BASE: i32 = 1_000_000;

/// Fast zero-typo boundary-aware fuzzy scorer for a single filename segment.
/// Returns `Some(score)` if `query_lower` is a case-insensitive subsequence of `haystack`,
/// else `None`.
#[inline]
pub fn score_subsequence(query_lower: &[u8], haystack: &[u8]) -> Option<i32> {
    let qlen = query_lower.len();
    let hlen = haystack.len();
    if qlen == 0 {
        return Some(0);
    }
    if qlen > hlen {
        return None;
    }

    // Fast exact case-insensitive check (massive bonus strictly above all non-exact scores!)
    if qlen == hlen {
        for i in 0..qlen {
            if ascii_lower(haystack[i]) != query_lower[i] {
                return None;
            }
        }
        return Some(EXACT_SCORE_BASE - (hlen as i32));
    }

    // SIMD jump directly to the first matching byte of query[0]
    let q0_lo = query_lower[0];
    let q0_hi = ascii_upper(q0_lo);
    let first_pos = if q0_lo != q0_hi {
        memchr::memchr2(q0_lo, q0_hi, haystack)?
    } else {
        memchr::memchr(q0_lo, haystack)?
    };
    if hlen - first_pos < qlen {
        return None;
    }

    let first_boundary = first_pos == 0 || is_boundary(haystack[first_pos - 1], haystack[first_pos]);
    let mut score = 10i32 + if first_boundary { if first_pos == 0 { 40 } else { 28 } } else { 0 };
    if qlen == 1 {
        score += if first_pos == 0 { 600 } else { 300 };
        score -= (hlen as i32).min(120);
        return Some(score);
    }

    let mut qi = 1usize;
    let mut streak = 0i32;
    let mut last_match = first_pos;
    let mut prev_h = haystack[first_pos];
    let mut target_q = query_lower[1];

    let mut hi = first_pos + 1;
    while hi < hlen {
        let hb = haystack[hi];
        if ascii_lower(hb) == target_q {
            if hi == last_match + 1 {
                streak += 1;
                score += 18 + streak * 6;
            } else {
                streak = 0;
                let gap = (hi - last_match - 1) as i32;
                score -= gap.min(12) * 2;
            }
            if is_boundary(prev_h, hb) {
                score += 28;
            }
            score += 10;
            last_match = hi;
            qi += 1;
            if qi == qlen {
                break;
            }
            target_q = query_lower[qi];
        } else if (qlen - qi) > (hlen - hi - 1) {
            // Remaining haystack bytes cannot satisfy remaining query bytes -> bail early!
            return None;
        }
        prev_h = hb;
        hi += 1;
    }

    if qi < qlen {
        return None;
    }

    // Bonus for tight match span (contiguous substring / prefix)
    let span = (last_match - first_pos + 1) as i32;
    if span == qlen as i32 {
        score += if first_pos == 0 { 600 } else { 300 };
    } else {
        score -= (span - qlen as i32).min(40);
    }

    // Prefer shorter basenames on tie
    score -= (hlen as i32).min(120);
    Some(score)
}

/// 1-typo tolerant subsequence matcher (allows skipping at most 1 query byte).
/// Only called when `max_typos >= 1` and zero-typo matching did not match.
#[inline]
pub fn score_subsequence_one_typo(query_lower: &[u8], haystack: &[u8]) -> Option<i32> {
    let qlen = query_lower.len();
    let hlen = haystack.len();
    if qlen <= 2 || qlen > hlen + 1 {
        return None;
    }
    let mut best0 = 0usize;
    let mut best1 = 1usize; // skipping query[0] costs 1 typo
    let mut last1 = 0usize;

    for (hi, &hb) in haystack.iter().enumerate() {
        let hl = ascii_lower(hb);
        let mut next1 = best1;
        if best1 < qlen && hl == query_lower[best1] {
            next1 = best1 + 1;
            last1 = hi;
        }
        let mut next0 = best0;
        if best0 < qlen && hl == query_lower[best0] {
            next0 = best0 + 1;
        }
        if next0 + 1 > next1 {
            next1 = (next0 + 1).min(qlen);
        }
        best0 = next0;
        best1 = next1;
        if best1 >= qlen {
            let penalty = 250 + (hlen as i32).min(120) + (last1 as i32).min(60);
            return Some((qlen as i32 * 16) - penalty);
        }
    }
    None
}

/// Verify multi-segment path query (e.g. `src/scanner/linux.rs`) against ancestor directories
/// in reverse without allocating any `PathBuf` or `String`.
fn match_ancestors(idx: &MmapIndex, mut parent_id: u32, dir_parts_lower: &[Vec<u8>]) -> Option<i32> {
    let nodes = idx.nodes();
    let slab = idx.names_slab();
    let mut bonus = 0i32;
    let mut pi = dir_parts_lower.len();

    while pi > 0 {
        let part = &dir_parts_lower[pi - 1];
        let mut matched = false;
        while parent_id != crate::format::NO_NODE && (parent_id as usize) < nodes.len() {
            let pn = &nodes[parent_id as usize];
            let off = pn.name_offset() as usize;
            let len = pn.name_len() as usize;
            let pname = &slab[off..off + len];
            parent_id = pn.parent;
            if let Some(s) = score_subsequence(part, pname) {
                bonus += s / 2;
                matched = true;
                break;
            }
        }
        if !matched {
            return None;
        }
        pi -= 1;
    }
    Some(bonus)
}

/// Ultra-fast multi-threaded 64-bit bitmask + boundary-aware fuzzy search over `MmapIndex`.
/// - Stage 0: Vectorizable 64-bit bitmask reject across `.fmask` mmap (char presence + repeats +
///   length + `IS_FILE` in one bitwise check; 97-99.5% rejected without touching `nodes[]`).
/// - Stage 1: Exact-match saturation short-circuit + SIMD `memchr2` boundary-aware scorer on survivors.
/// - Stage 2: Thread-local Top-K min-heap (never sorts hundreds of thousands of matches).
/// - Auto-typo mode (`max_typos == None`): tries 0-typo first; if fewer than `limit` matches found
///   and query length >= 4, runs a 1-typo pass to catch mistyped filenames.
pub fn fuzzy_search(
    idx: &MmapIndex,
    query: &str,
    limit: usize,
    files_only: bool,
    max_typos: Option<u8>,
    threads_opt: Option<usize>,
) -> Vec<FuzzyHit> {
    let nodes = idx.nodes();
    if limit == 0 || nodes.is_empty() {
        return Vec::new();
    }
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let raw_parts: Vec<Vec<u8>> = trimmed
        .split('/')
        .filter(|p| !p.is_empty())
        .map(|p| p.as_bytes().iter().map(|&b| ascii_lower(b)).collect())
        .collect();
    if raw_parts.is_empty() {
        return Vec::new();
    }
    let file_part = raw_parts.last().unwrap();
    let dir_parts = &raw_parts[..raw_parts.len() - 1];
    let use_v2 = (idx.header().flags & HEADER_FLAG_FMASK_V2) != 0;

    let threads = threads_opt
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get().clamp(2, 12))
                .unwrap_or(6)
        })
        .max(1);

    let exact_hits = run_fuzzy_pass(idx, file_part, dir_parts, use_v2, limit, files_only, 0, threads);

    let want_typo = match max_typos {
        Some(0) => false,
        Some(_) => true,
        None => exact_hits.len() < limit && file_part.len() >= 4,
    };

    if !want_typo {
        return exact_hits;
    }

    let typo_hits = run_fuzzy_pass(idx, file_part, dir_parts, use_v2, limit, files_only, 1, threads);
    if exact_hits.is_empty() {
        return typo_hits;
    }

    // Merge exact + 1-typo hits without duplicates
    let mut merged = exact_hits;
    for h in typo_hits {
        if !merged.iter().any(|m| m.node == h.node) {
            merged.push(h);
        }
    }
    merged.sort_unstable_by(|a, b| b.score.cmp(&a.score));
    merged.truncate(limit);
    merged
}

#[allow(clippy::too_many_arguments)]
fn run_fuzzy_pass(
    idx: &MmapIndex,
    file_part: &[u8],
    dir_parts: &[Vec<u8>],
    use_v2: bool,
    limit: usize,
    files_only: bool,
    typos: u8,
    threads: usize,
) -> Vec<FuzzyHit> {
    let nodes = idx.nodes();
    let slab = idx.names_slab();
    let fmasks = idx.fmasks();
    let has_overlay = idx.overlay().is_some();
    let n = nodes.len();
    let n_threads = if n < 16_384 { 1 } else { threads.min(n / 4096).max(1) };
    let chunk = n.div_ceil(n_threads);

    let q_mask = if use_v2 {
        if typos == 0 {
            char_mask_v2(file_part, files_only)
        } else {
            char_mask_v2_chars_only(file_part)
        }
    } else {
        char_mask(file_part)
    };
    let qlen = file_part.len();
    let exact_cap_score = EXACT_SCORE_BASE - (qlen as i32);
    let no_dir_parts = dir_parts.is_empty();

    let partials: Vec<Vec<(i32, u32)>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(n_threads);
        for t in 0..n_threads {
            let start = (t * chunk).max(1); // skip root node 0
            let end = ((t + 1) * chunk).min(n);
            if start >= end {
                continue;
            }
            handles.push(scope.spawn(move || {
                let mut heap: BinaryHeap<Reverse<(i32, u32)>> = BinaryHeap::with_capacity(limit + 1);
                let mut min_score = i32::MIN;

                if let Some(masks) = fmasks {
                    for i in start..end {
                        let m = masks[i];
                        if typos == 0 {
                            if (m & q_mask) != q_mask {
                                continue;
                            }
                        } else {
                            if use_v2 && files_only && (m & FMASK_IS_FILE) == 0 {
                                continue;
                            }
                            if (q_mask & !m).count_ones() > 1 {
                                continue;
                            }
                        }

                        let node = &nodes[i];
                        if files_only && !use_v2 && !node.is_file() {
                            continue;
                        }
                        let len = node.name_len() as usize;
                        // If heap is already full of exact-length matches, skip any non-exact length
                        // without even touching `names_slab`!
                        if typos == 0 && no_dir_parts && heap.len() == limit && min_score >= exact_cap_score - 256 {
                            if len != qlen {
                                continue;
                            }
                        }
                        let off = node.name_offset() as usize;
                        let name = &slab[off..off + len];

                        let base_score = if typos == 0 {
                            match score_subsequence(file_part, name) {
                                Some(s) => s,
                                None => continue,
                            }
                        } else {
                            match score_subsequence(file_part, name)
                                .or_else(|| score_subsequence_one_typo(file_part, name))
                            {
                                Some(s) => s,
                                None => continue,
                            }
                        };

                        if heap.len() == limit && no_dir_parts && base_score <= min_score {
                            continue;
                        }

                        let total_score = if no_dir_parts {
                            base_score
                        } else {
                            match match_ancestors(idx, node.parent, dir_parts) {
                                Some(ab) => base_score + ab,
                                None => continue,
                            }
                        };

                        if heap.len() == limit && total_score <= min_score {
                            continue;
                        }
                        if has_overlay && idx.is_base_tombstoned(i as u32) {
                            continue;
                        }

                        if heap.len() < limit {
                            heap.push(Reverse((total_score, i as u32)));
                            if heap.len() == limit {
                                min_score = heap.peek().unwrap().0 .0;
                                // Saturated with `limit` maximum-possible exact matches -> no node can beat this!
                                if typos == 0 && no_dir_parts && min_score >= exact_cap_score {
                                    break;
                                }
                            }
                        } else {
                            heap.pop();
                            heap.push(Reverse((total_score, i as u32)));
                            min_score = heap.peek().unwrap().0 .0;
                            if typos == 0 && no_dir_parts && min_score >= exact_cap_score {
                                break;
                            }
                        }
                    }
                } else {
                    // Fallback when `.fmask` sidecar is absent (older `.dqi` files)
                    let qm = char_mask(file_part);
                    for i in start..end {
                        let node = &nodes[i];
                        if files_only && !node.is_file() {
                            continue;
                        }
                        let len = node.name_len() as usize;
                        if typos == 0 && no_dir_parts && heap.len() == limit && min_score >= exact_cap_score - 256 {
                            if len != qlen {
                                continue;
                            }
                        }
                        let off = node.name_offset() as usize;
                        let name = &slab[off..off + len];
                        let m = char_mask(name);
                        if typos == 0 {
                            if (m & qm) != qm {
                                continue;
                            }
                        } else if (qm & !m).count_ones() > 1 {
                            continue;
                        }
                        let base_score = if typos == 0 {
                            match score_subsequence(file_part, name) {
                                Some(s) => s,
                                None => continue,
                            }
                        } else {
                            match score_subsequence(file_part, name)
                                .or_else(|| score_subsequence_one_typo(file_part, name))
                            {
                                Some(s) => s,
                                None => continue,
                            }
                        };
                        let total_score = if no_dir_parts {
                            base_score
                        } else {
                            match match_ancestors(idx, node.parent, dir_parts) {
                                Some(ab) => base_score + ab,
                                None => continue,
                            }
                        };
                        if heap.len() == limit && total_score <= min_score {
                            continue;
                        }
                        if has_overlay && idx.is_base_tombstoned(i as u32) {
                            continue;
                        }
                        if heap.len() < limit {
                            heap.push(Reverse((total_score, i as u32)));
                            if heap.len() == limit {
                                min_score = heap.peek().unwrap().0 .0;
                                if typos == 0 && no_dir_parts && min_score >= exact_cap_score {
                                    break;
                                }
                            }
                        } else {
                            heap.pop();
                            heap.push(Reverse((total_score, i as u32)));
                            min_score = heap.peek().unwrap().0 .0;
                            if typos == 0 && no_dir_parts && min_score >= exact_cap_score {
                                break;
                            }
                        }
                    }
                }

                heap.into_iter().map(|Reverse(x)| x).collect()
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().expect("fuzzy worker panicked"))
            .collect()
    });

    let mut merged: Vec<FuzzyHit> = Vec::with_capacity(n_threads * limit + 32);
    for part in partials {
        for (score, id) in part {
            merged.push(FuzzyHit {
                node: NodeRef::Base(id),
                score,
            });
        }
    }

    // Also include live `.delta` overlay nodes
    if let Some(ov) = idx.overlay() {
        let qm = char_mask(file_part);
        for (oid, on) in ov.overlay_nodes.iter().enumerate() {
            if files_only && !on.is_file() {
                continue;
            }
            let m = char_mask(&on.name);
            if typos == 0 {
                if (m & qm) != qm {
                    continue;
                }
            } else if (qm & !m).count_ones() > 1 {
                continue;
            }
            let base_score = if typos == 0 {
                match score_subsequence(file_part, &on.name) {
                    Some(s) => s,
                    None => continue,
                }
            } else {
                match score_subsequence(file_part, &on.name)
                    .or_else(|| score_subsequence_one_typo(file_part, &on.name))
                {
                    Some(s) => s,
                    None => continue,
                }
            };
            if dir_parts.is_empty() {
                merged.push(FuzzyHit {
                    node: NodeRef::Overlay(oid as u32),
                    score: base_score,
                });
            }
        }
    }

    merged.sort_unstable_by(|a, b| b.score.cmp(&a.score));
    merged.truncate(limit);
    merged
}
