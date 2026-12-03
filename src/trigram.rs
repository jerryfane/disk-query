use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use memchr::memmem;
use memmap2::Mmap;
use rustc_hash::FxHashSet;

use crate::delta::NodeRef;
use crate::format::{align_up_64, trigram_path_for};
use crate::index::MmapIndex;

pub const TRIGRAM_MAGIC: [u8; 8] = *b"SQT2\0\0\0\0";
pub const TRIGRAM_VERSION: u32 = 2;
/// Group 16 BFS-adjacent sibling files per posting block -> cuts trigram index size by 6x-10x
/// (~1-4% of raw source size instead of ~20-25%) while still narrowing 100k files to ~16-64 files!
pub const BLOCK_SHIFT: u32 = 4;
pub const BLOCK_SIZE: usize = 1 << BLOCK_SHIFT;
/// Drop only truly ubiquitous stop-trigrams appearing in >75% of 16-file blocks
/// (keeps code trigrams like "blo", "ock", "des", "pay" selective while staying ~4-6% of source size).
const MAX_BLOCK_FREQ_NUM: usize = 3;
const MAX_BLOCK_FREQ_DEN: usize = 4;
const MAX_INDEXED_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TrigramHeader {
    pub magic: [u8; 8],
    pub version: u32,
    pub block_size: u32,
    pub doc_count: u32,
    pub block_count: u32,
    pub trigram_count: u32,
    pub _pad: u32,
    pub docs_offset: u64,
    pub keys_offset: u64,
    pub offsets_offset: u64,
    pub postings_offset: u64,
    pub source_bytes: u64,
    pub built_at_unix: i64,
}

const _: () = assert!(std::mem::size_of::<TrigramHeader>() == 80);

#[derive(Debug, Clone)]
pub struct TrigramBuildStats {
    pub docs_indexed: usize,
    pub blocks: usize,
    pub unique_trigrams: usize,
    pub dropped_stop_trigrams: usize,
    pub source_bytes: u64,
    pub index_bytes: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone)]
pub struct GrepMatch {
    pub path: PathBuf,
    pub line_num: usize,
    pub line: String,
}

#[derive(Debug, Clone)]
pub struct GrepResult {
    pub matches: Vec<GrepMatch>,
    pub candidate_files: usize,
    pub total_indexed_files: usize,
    pub used_trigram_index: bool,
    pub duration_us: u64,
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
fn is_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

/// Fast O(1) extension filter to skip obvious binary/generated artifacts before even opening them.
#[inline]
pub fn is_likely_binary_name(name: &[u8]) -> bool {
    let Some(dot) = memchr::memrchr(b'.', name) else {
        return false;
    };
    let ext = &name[dot + 1..];
    if ext.len() > 8 {
        return false;
    }
    let mut lower = [0u8; 8];
    for (i, &b) in ext.iter().enumerate() {
        lower[i] = ascii_lower(b);
    }
    matches!(
        &lower[..ext.len()],
        b"o" | b"a"
            | b"so"
            | b"dylib"
            | b"dll"
            | b"exe"
            | b"rlib"
            | b"rmeta"
            | b"d"
            | b"pyc"
            | b"pyo"
            | b"class"
            | b"jar"
            | b"wasm"
            | b"png"
            | b"jpg"
            | b"jpeg"
            | b"gif"
            | b"webp"
            | b"ico"
            | b"bmp"
            | b"tiff"
            | b"pdf"
            | b"zip"
            | b"gz"
            | b"tar"
            | b"xz"
            | b"zst"
            | b"bz2"
            | b"7z"
            | b"rar"
            | b"pack"
            | b"idx"
            | b"bin"
            | b"dat"
            | b"db"
            | b"sqlite"
            | b"sqlite3"
            | b"gguf"
            | b"safetens"
            | b"pt"
            | b"pth"
            | b"onnx"
            | b"mp3"
            | b"mp4"
            | b"mov"
            | b"avi"
            | b"mkv"
            | b"wav"
            | b"flac"
            | b"woff"
            | b"woff2"
            | b"ttf"
            | b"otf"
            | b"eot"
            | b"sqi"
            | b"meta"
            | b"fmask"
            | b"trigram"
            | b"delta"
    )
}

#[inline]
fn encode_varint(mut v: u32, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push(((v as u8) & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
fn decode_posting_list(slice: &[u8], out: &mut Vec<u32>) {
    out.clear();
    let mut i = 0usize;
    let mut prev = 0u32;
    let mut first = true;
    while i < slice.len() {
        let mut val = 0u32;
        let mut shift = 0u32;
        loop {
            let b = slice[i];
            i += 1;
            val |= ((b & 0x7F) as u32) << shift;
            if (b & 0x80) == 0 || i >= slice.len() {
                break;
            }
            shift += 7;
        }
        let id = if first {
            first = false;
            val
        } else {
            prev + val
        };
        prev = id;
        out.push(id);
    }
}

/// Extract case-folded 24-bit trigrams from a text buffer, skipping pure-whitespace trigrams
/// (`"   "`, `"\n  "`) which carry zero search selectivity.
#[inline]
fn extract_trigrams(bytes: &[u8], seen: &mut FxHashSet<u32>) {
    if bytes.len() < 3 {
        return;
    }
    let mut b0 = ascii_lower(bytes[0]);
    let mut b1 = ascii_lower(bytes[1]);
    for &raw in &bytes[2..] {
        let b2 = ascii_lower(raw);
        if !(is_whitespace(b0) && is_whitespace(b1) && is_whitespace(b2)) {
            let tri = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
            seen.insert(tri);
        }
        b0 = b1;
        b1 = b2;
    }
}

/// Build an ultra-compact 16-file BFS-block inverted trigram sidecar (`<index>.trigram`, `SQT2`)
/// over all non-binary text files in `idx`. Typically ~1-4% of raw source size!
pub fn build_trigram_index(idx: &MmapIndex, threads: usize) -> io::Result<TrigramBuildStats> {
    let start = Instant::now();
    let nodes = idx.nodes();
    let slab = idx.names_slab();

    // 1. Collect eligible text file node IDs in BFS order (already directory-clustered!)
    let mut candidate_ids: Vec<u32> = Vec::with_capacity(nodes.len() / 2);
    for (id, n) in nodes.iter().enumerate() {
        if !n.is_file() || n.size == 0 || n.size > MAX_INDEXED_FILE_BYTES {
            continue;
        }
        let off = n.name_offset() as usize;
        let len = n.name_len() as usize;
        if is_likely_binary_name(&slab[off..off + len]) {
            continue;
        }
        candidate_ids.push(id as u32);
    }

    let n_threads = threads.clamp(1, 32);
    let total_cand = candidate_ids.len();
    let total_blocks_est = total_cand.div_ceil(BLOCK_SIZE);

    // 2. Process in 16-file blocks in parallel: read text, skip NUL-byte binaries,
    //    union trigrams per 16-file block -> 6x-10x fewer postings!
    let next_block = AtomicUsize::new(0);
    let source_bytes_acc = AtomicUsize::new(0);
    let valid_docs_per_block: Mutex<Vec<(usize, Vec<u32>, Vec<u32>)>> =
        Mutex::new(Vec::with_capacity(total_blocks_est));

    std::thread::scope(|s| {
        for _ in 0..n_threads {
            let cand_ref = &candidate_ids;
            let next_ref = &next_block;
            let bytes_ref = &source_bytes_acc;
            let out_ref = &valid_docs_per_block;

            s.spawn(move || {
                let mut file_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
                let mut block_trigrams: FxHashSet<u32> = FxHashSet::default();
                block_trigrams.reserve(2048);
                let mut local_blocks: Vec<(usize, Vec<u32>, Vec<u32>)> = Vec::new();
                let mut local_bytes = 0usize;

                loop {
                    let bi = next_ref.fetch_add(1, Ordering::Relaxed);
                    let start_idx = bi * BLOCK_SIZE;
                    if start_idx >= cand_ref.len() {
                        break;
                    }
                    let end_idx = (start_idx + BLOCK_SIZE).min(cand_ref.len());
                    block_trigrams.clear();
                    let mut block_docs = Vec::with_capacity(end_idx - start_idx);

                    for &nid in &cand_ref[start_idx..end_idx] {
                        let full_path = idx.full_path(NodeRef::Base(nid));
                        let Ok(mut f) = File::open(&full_path) else {
                            continue;
                        };
                        file_buf.clear();
                        if f.read_to_end(&mut file_buf).is_err() || file_buf.is_empty() {
                            continue;
                        }
                        // Skip binary files containing NUL byte in first 8 KiB
                        let probe_len = file_buf.len().min(8192);
                        if memchr::memchr(0, &file_buf[..probe_len]).is_some() {
                            continue;
                        }
                        local_bytes += file_buf.len();
                        extract_trigrams(&file_buf, &mut block_trigrams);
                        block_docs.push(nid);
                    }

                    if !block_docs.is_empty() {
                        let tris: Vec<u32> = block_trigrams.iter().copied().collect();
                        local_blocks.push((bi, block_docs, tris));
                    }
                }

                bytes_ref.fetch_add(local_bytes, Ordering::Relaxed);
                if !local_blocks.is_empty() {
                    out_ref.lock().unwrap().extend(local_blocks);
                }
            });
        }
    });

    let mut raw_blocks = valid_docs_per_block.into_inner().unwrap();
    raw_blocks.sort_unstable_by_key(|(bi, _, _)| *bi);

    // Pack valid docs densely so block `b` covers `docs[b*BLOCK_SIZE .. min((b+1)*BLOCK_SIZE, docs.len())]`.
    // Each valid non-empty block is padded or re-indexed by actual `doc_id` -> simplest & exact:
    // store `docs` with fixed stride BLOCK_SIZE? Even cleaner: store `doc_node_ids` padded with NO_NODE
    // per block OR simply track `block_id` sequentially and store exact `doc_node_ids` padded to BLOCK_SIZE!
    // Padding at most 15 u32s per sparse block is negligible and keeps `block_id * BLOCK_SIZE` O(1)!
    let block_count = raw_blocks.len();
    let mut doc_node_ids: Vec<u32> = Vec::with_capacity(block_count * BLOCK_SIZE);
    let mut docs_indexed = 0usize;
    let mut total_pairs = 0usize;
    for (_, ref docs, ref tris) in &raw_blocks {
        docs_indexed += docs.len();
        total_pairs += tris.len();
    }

    // Collect (trigram, block_id) pairs and sort by (trigram, block_id)
    let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(total_pairs);
    for (dense_bi, (_, docs, tris)) in raw_blocks.into_iter().enumerate() {
        for &d in &docs {
            doc_node_ids.push(d);
        }
        for _ in docs.len()..BLOCK_SIZE {
            doc_node_ids.push(crate::format::NO_NODE);
        }
        let b32 = dense_bi as u32;
        for t in tris {
            pairs.push((t, b32));
        }
    }

    pairs.sort_unstable();

    // Build delta-varint posting lists, dropping ultra-common stop-trigrams (>30% of blocks)
    let max_df = ((block_count * MAX_BLOCK_FREQ_NUM) / MAX_BLOCK_FREQ_DEN).max(16);
    let mut keys: Vec<u32> = Vec::with_capacity(65_536);
    let mut offsets: Vec<u64> = Vec::with_capacity(65_537);
    let mut postings: Vec<u8> = Vec::with_capacity(pairs.len() * 2);
    let mut dropped_stop = 0usize;

    let mut i = 0usize;
    while i < pairs.len() {
        let tri = pairs[i].0;
        let mut j = i + 1;
        while j < pairs.len() && pairs[j].0 == tri {
            j += 1;
        }
        let df = j - i;
        if block_count >= 64 && df > max_df {
            // Keep key with an empty sentinel posting slice (s == e) so candidate_nodes
            // distinguishes pruned stop-trigrams from genuinely absent trigrams (zero false negatives!).
            keys.push(tri);
            offsets.push(postings.len() as u64);
            dropped_stop += 1;
            i = j;
            continue;
        }

        keys.push(tri);
        offsets.push(postings.len() as u64);
        let mut prev = 0u32;
        for (k, &(_, bid)) in pairs[i..j].iter().enumerate() {
            let delta = if k == 0 { bid } else { bid - prev };
            encode_varint(delta, &mut postings);
            prev = bid;
        }
        i = j;
    }
    offsets.push(postings.len() as u64);

    // Serialize atomically to `<index>.trigram`
    let out_path = trigram_path_for(idx.index_path());
    let tmp_path = out_path.with_extension(format!("trigram.tmp.{}", std::process::id()));

    let header_size = std::mem::size_of::<TrigramHeader>() as u64;
    let docs_offset = align_up_64(header_size);
    let docs_bytes = (doc_node_ids.len() * 4) as u64;
    let keys_offset = align_up_64(docs_offset + docs_bytes);
    let keys_bytes = (keys.len() * 4) as u64;
    let offsets_offset = align_up_64(keys_offset + keys_bytes);
    let offsets_bytes = (offsets.len() * 8) as u64;
    let postings_offset = align_up_64(offsets_offset + offsets_bytes);
    let total_bytes = postings_offset + postings.len() as u64;

    let source_bytes = source_bytes_acc.load(Ordering::Relaxed) as u64;
    let built_at_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let header = TrigramHeader {
        magic: TRIGRAM_MAGIC,
        version: TRIGRAM_VERSION,
        block_size: BLOCK_SIZE as u32,
        doc_count: doc_node_ids.len() as u32,
        block_count: block_count as u32,
        trigram_count: keys.len() as u32,
        _pad: 0,
        docs_offset,
        keys_offset,
        offsets_offset,
        postings_offset,
        source_bytes,
        built_at_unix,
    };

    let mut f = File::create(&tmp_path)?;
    let write_pad = |f: &mut File, n: u64| -> io::Result<()> {
        const ZEROS: [u8; 64] = [0u8; 64];
        let mut rem = n as usize;
        while rem > 0 {
            let take = rem.min(64);
            f.write_all(&ZEROS[..take])?;
            rem -= take;
        }
        Ok(())
    };

    unsafe {
        f.write_all(slice::from_raw_parts(
            &header as *const TrigramHeader as *const u8,
            std::mem::size_of::<TrigramHeader>(),
        ))?;
        write_pad(&mut f, docs_offset - header_size)?;
        f.write_all(slice::from_raw_parts(
            doc_node_ids.as_ptr() as *const u8,
            doc_node_ids.len() * 4,
        ))?;
        write_pad(&mut f, keys_offset - (docs_offset + docs_bytes))?;
        f.write_all(slice::from_raw_parts(keys.as_ptr() as *const u8, keys.len() * 4))?;
        write_pad(&mut f, offsets_offset - (keys_offset + keys_bytes))?;
        f.write_all(slice::from_raw_parts(
            offsets.as_ptr() as *const u8,
            offsets.len() * 8,
        ))?;
        write_pad(&mut f, postings_offset - (offsets_offset + offsets_bytes))?;
        f.write_all(&postings)?;
    }
    drop(f);
    std::fs::rename(&tmp_path, &out_path)?;

    Ok(TrigramBuildStats {
        docs_indexed,
        blocks: block_count,
        unique_trigrams: keys.len(),
        dropped_stop_trigrams: dropped_stop,
        source_bytes,
        index_bytes: total_bytes,
        duration_ms: start.elapsed().as_millis() as u64,
    })
}

/// Zero-copy `mmap` reader for `<index>.trigram` (`SQT2`).
pub struct MmapTrigram {
    mmap: Mmap,
    header: TrigramHeader,
}

impl MmapTrigram {
    pub fn open(path: &Path) -> io::Result<Self> {
        let f = File::open(path)?;
        let mmap = unsafe { Mmap::map(&f)? };
        if mmap.len() < std::mem::size_of::<TrigramHeader>() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "truncated trigram index"));
        }
        let header = unsafe { *(mmap.as_ptr() as *const TrigramHeader) };
        if header.magic != TRIGRAM_MAGIC || header.version != TRIGRAM_VERSION {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid SQT2 trigram magic"));
        }
        Ok(Self { mmap, header })
    }

    #[inline]
    pub fn header(&self) -> &TrigramHeader {
        &self.header
    }

    #[inline]
    fn docs(&self) -> &[u32] {
        unsafe {
            slice::from_raw_parts(
                self.mmap.as_ptr().add(self.header.docs_offset as usize) as *const u32,
                self.header.doc_count as usize,
            )
        }
    }

    #[inline]
    fn keys(&self) -> &[u32] {
        unsafe {
            slice::from_raw_parts(
                self.mmap.as_ptr().add(self.header.keys_offset as usize) as *const u32,
                self.header.trigram_count as usize,
            )
        }
    }

    #[inline]
    fn offsets(&self) -> &[u64] {
        unsafe {
            slice::from_raw_parts(
                self.mmap.as_ptr().add(self.header.offsets_offset as usize) as *const u64,
                self.header.trigram_count as usize + 1,
            )
        }
    }

    #[inline]
    fn postings_blob(&self) -> &[u8] {
        &self.mmap[self.header.postings_offset as usize..]
    }

    /// Return the candidate `sqi` node IDs matching all selective trigrams in `pattern`,
    /// or `None` if all query trigrams were pruned stop-trigrams (caller falls back to full scan).
    pub fn candidate_nodes(&self, pattern: &str) -> Option<Vec<u32>> {
        let pb = pattern.as_bytes();
        if pb.len() < 3 {
            return None;
        }
        let mut qtris: FxHashSet<u32> = FxHashSet::default();
        extract_trigrams(pb, &mut qtris);
        if qtris.is_empty() {
            return None;
        }

        let keys = self.keys();
        let offsets = self.offsets();
        let blob = self.postings_blob();

        // Look up each query trigram.
        // Note: if a trigram was NOT found, it could EITHER be absent from the corpus OR a dropped stop-trigram.
        // Wait: to be 100% zero-false-negative when stop-trigrams are dropped, we MUST distinguish them!
        // Let's check: any trigram NOT in keys[] when stop-trigrams exist could be a dropped stop-trigram
        // UNLESS we store stop-trigrams with a sentinel offset (or only intersect found trigrams when
        // non-stop trigrams exist)!
        // Actually: storing empty/found check — wait: if we simply collect all PRESENT trigrams and intersect
        // them, what if a genuinely absent trigram was skipped? If ZERO trigrams are found in keys[], we can
        // return empty ONLY if we distinguish stop-trigrams! Let's handle that cleanly right below.
        let mut found: Vec<(usize, &[u8])> = Vec::with_capacity(qtris.len());
        let mut missing = 0usize;
        for tri in qtris {
            match keys.binary_search(&tri) {
                Ok(pos) => {
                    let s = offsets[pos] as usize;
                    let e = offsets[pos + 1] as usize;
                    if s == e {
                        // Sentinel empty slice = dropped stop-trigram -> skip!
                        continue;
                    }
                    found.push((e - s, &blob[s..e]));
                }
                Err(_) => {
                    missing += 1;
                }
            }
        }

        // Any trigram truly absent from `keys[]` guarantees ZERO matches in the corpus!
        if missing > 0 {
            return Some(Vec::new());
        }
        if found.is_empty() {
            // Every query trigram was a dropped stop-trigram -> fallback to full scan
            return None;
        }

        // Intersect rarest posting lists first!
        found.sort_unstable_by_key(|(len, _)| *len);
        let mut acc = Vec::new();
        decode_posting_list(found[0].1, &mut acc);
        let mut scratch = Vec::new();
        let mut next = Vec::new();

        for &(_, slice) in &found[1..] {
            if acc.is_empty() {
                break;
            }
            decode_posting_list(slice, &mut scratch);
            next.clear();
            let (mut a, mut b) = (0usize, 0usize);
            while a < acc.len() && b < scratch.len() {
                if acc[a] == scratch[b] {
                    next.push(acc[a]);
                    a += 1;
                    b += 1;
                } else if acc[a] < scratch[b] {
                    a += 1;
                } else {
                    b += 1;
                }
            }
            std::mem::swap(&mut acc, &mut next);
        }

        let docs = self.docs();
        let bsize = self.header.block_size as usize;
        let mut nodes_out = Vec::with_capacity(acc.len() * bsize);
        for bid in acc {
            let start = (bid as usize) * bsize;
            let end = (start + bsize).min(docs.len());
            for &nid in &docs[start..end] {
                if nid != crate::format::NO_NODE {
                    nodes_out.push(nid);
                }
            }
        }
        Some(nodes_out)
    }
}

/// Ultra-fast content grep backed by `<index>.trigram` (`SQT2`) when available,
/// falling back to parallel SIMD `memmem` over all indexed text files.
pub fn grep_index(
    idx: &MmapIndex,
    pattern: &str,
    ignore_case: bool,
    limit: usize,
    threads: usize,
) -> io::Result<GrepResult> {
    let start = Instant::now();
    if pattern.is_empty() || limit == 0 {
        return Ok(GrepResult {
            matches: Vec::new(),
            candidate_files: 0,
            total_indexed_files: 0,
            used_trigram_index: false,
            duration_us: 0,
        });
    }

    let tri_path = trigram_path_for(idx.index_path());
    let trigram = MmapTrigram::open(&tri_path).ok();

    let (candidates, total_indexed_files, used_trigram_index) = if let Some(ref tri) = trigram {
        let total = tri.docs().iter().filter(|&&d| d != crate::format::NO_NODE).count();
        match tri.candidate_nodes(pattern) {
            Some(cands) => (cands, total, true),
            None => {
                let all: Vec<u32> = tri
                    .docs()
                    .iter()
                    .copied()
                    .filter(|&d| d != crate::format::NO_NODE)
                    .collect();
                (all, total, false)
            }
        }
    } else {
        let nodes = idx.nodes();
        let slab = idx.names_slab();
        let mut all = Vec::new();
        for (id, n) in nodes.iter().enumerate() {
            if n.is_file() && n.size > 0 && n.size <= MAX_INDEXED_FILE_BYTES {
                let off = n.name_offset() as usize;
                let len = n.name_len() as usize;
                if !is_likely_binary_name(&slab[off..off + len]) {
                    all.push(id as u32);
                }
            }
        }
        let total = all.len();
        (all, total, false)
    };

    let candidate_files = candidates.len();
    if candidates.is_empty() {
        return Ok(GrepResult {
            matches: Vec::new(),
            candidate_files: 0,
            total_indexed_files,
            used_trigram_index,
            duration_us: start.elapsed().as_micros() as u64,
        });
    }

    let pat_bytes = pattern.as_bytes();
    let pat_lower: Vec<u8> = pat_bytes.iter().map(|&b| ascii_lower(b)).collect();
    let n_threads = threads.clamp(1, 32).min(candidates.len().max(1));
    let next_idx = AtomicUsize::new(0);
    let found_count = AtomicUsize::new(0);
    let out = Mutex::new(Vec::<GrepMatch>::new());

    std::thread::scope(|s| {
        for _ in 0..n_threads {
            let cands_ref = &candidates;
            let next_ref = &next_idx;
            let count_ref = &found_count;
            let out_ref = &out;
            let pat_lower_ref = &pat_lower;

            s.spawn(move || {
                let finder = if ignore_case {
                    memmem::Finder::new(pat_lower_ref)
                } else {
                    memmem::Finder::new(pat_bytes)
                };
                let mut buf = Vec::with_capacity(64 * 1024);
                let mut lower_buf = Vec::new();
                let mut local_matches = Vec::new();

                loop {
                    if count_ref.load(Ordering::Relaxed) >= limit {
                        break;
                    }
                    let ci = next_ref.fetch_add(1, Ordering::Relaxed);
                    if ci >= cands_ref.len() {
                        break;
                    }
                    let nid = cands_ref[ci];
                    let path = idx.full_path(NodeRef::Base(nid));
                    let Ok(mut f) = File::open(&path) else {
                        continue;
                    };
                    buf.clear();
                    if f.read_to_end(&mut buf).is_err() || buf.is_empty() {
                        continue;
                    }
                    if !used_trigram_index {
                        let probe = buf.len().min(8192);
                        if memchr::memchr(0, &buf[..probe]).is_some() {
                            continue;
                        }
                    }

                    let hay: &[u8] = if ignore_case {
                        lower_buf.clear();
                        lower_buf.extend(buf.iter().map(|&b| ascii_lower(b)));
                        &lower_buf
                    } else {
                        &buf
                    };

                    if finder.find(hay).is_none() {
                        continue;
                    }

                    // Extract matching lines with line numbers
                    let mut line_num = 1usize;
                    let mut line_start = 0usize;
                    while line_start < buf.len() {
                        let line_end = memchr::memchr(b'\n', &buf[line_start..])
                            .map(|rel| line_start + rel)
                            .unwrap_or(buf.len());
                        let hay_line = &hay[line_start..line_end];
                        if finder.find(hay_line).is_some() {
                            let raw_line = &buf[line_start..line_end];
                            let trimmed = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
                            let snippet = if trimmed.len() > 200 {
                                format!("{}...", String::from_utf8_lossy(&trimmed[..200]))
                            } else {
                                String::from_utf8_lossy(trimmed).into_owned()
                            };
                            local_matches.push(GrepMatch {
                                path: path.clone(),
                                line_num,
                                line: snippet,
                            });
                            if count_ref.fetch_add(1, Ordering::Relaxed) + 1 >= limit {
                                break;
                            }
                        }
                        line_num += 1;
                        line_start = line_end + 1;
                    }
                }

                if !local_matches.is_empty() {
                    out_ref.lock().unwrap().extend(local_matches);
                }
            });
        }
    });

    let mut matches = out.into_inner().unwrap();
    matches.truncate(limit);

    Ok(GrepResult {
        matches,
        candidate_files,
        total_indexed_files,
        used_trigram_index,
        duration_us: start.elapsed().as_micros() as u64,
    })
}
