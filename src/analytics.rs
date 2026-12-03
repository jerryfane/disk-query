use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use memmap2::Mmap;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::delta::NodeRef;
use crate::format::{meta_path_for, MetaRecord, NO_NODE};
use crate::index::MmapIndex;

/// Clean dependency-free JSON string escaper.
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Entry representing a folder that grew or shrank between two snapshots.
#[derive(Debug, Clone)]
pub struct DiffEntry {
    pub path: String,
    pub old_bytes: u64,
    pub new_bytes: u64,
    pub delta_bytes: i128,
    pub old_files: u32,
    pub new_files: u32,
    pub delta_files: i64,
}

#[derive(Debug, Clone)]
pub struct DiffReport {
    pub old_root: String,
    pub new_root: String,
    pub old_built_at: i64,
    pub new_built_at: i64,
    pub total_old_bytes: u64,
    pub total_new_bytes: u64,
    pub total_delta_bytes: i128,
    pub top_grew: Vec<DiffEntry>,
    pub top_shrank: Vec<DiffEntry>,
    pub duration_us: u64,
}

/// Collect relative path -> (bytes, subtree_files) for all directories in an index (up to `max_depth`).
fn collect_dir_sizes(
    idx: &MmapIndex,
    apparent: bool,
    max_depth: usize,
) -> FxHashMap<Vec<u8>, (u64, u32)> {
    let nodes = idx.nodes();
    let dirs = idx.dirs();
    let mut map: FxHashMap<Vec<u8>, (u64, u32)> = FxHashMap::default();
    map.reserve(dirs.len().min(500_000));

    let mut stack: Vec<(NodeRef, Vec<u8>, usize)> = vec![(NodeRef::Base(0), Vec::new(), 0)];
    while let Some((nref, rel, depth)) = stack.pop() {
        let v = idx.node_view(nref);
        if !v.is_dir() {
            continue;
        }
        let bytes = if apparent { v.size } else { v.alloc };
        map.insert(rel.clone(), (bytes, v.subtree_files));
        if depth >= max_depth {
            continue;
        }
        // Only descend into directories that have subdirectories
        if v.subtree_dirs == 0 && idx.overlay().is_none() {
            continue;
        }
        for child in idx.children_of(nref) {
            let cv = idx.node_view(child);
            if !cv.is_dir() {
                continue;
            }
            let cname = idx.name_bytes(child);
            let mut crel = Vec::with_capacity(rel.len() + 1 + cname.len());
            if !rel.is_empty() {
                crel.extend_from_slice(&rel);
                crel.push(b'/');
            }
            crel.extend_from_slice(cname);
            stack.push((child, crel, depth + 1));
        }
    }
    let _ = nodes;
    map
}

/// Instant snapshot diff ("what grew since yesterday?") comparing two `.sqi` index files.
/// Zero filesystem I/O — reads only directory records from both mmap'd indexes.
pub fn diff_indexes(
    old_idx: &MmapIndex,
    new_idx: &MmapIndex,
    min_abs_delta: u64,
    limit: usize,
    max_depth: usize,
    apparent: bool,
) -> DiffReport {
    let start = Instant::now();
    let old_map = collect_dir_sizes(old_idx, apparent, max_depth);
    let new_map = collect_dir_sizes(new_idx, apparent, max_depth);

    let old_root_v = old_idx.node_view(NodeRef::Base(0));
    let new_root_v = new_idx.node_view(NodeRef::Base(0));
    let total_old_bytes = if apparent { old_root_v.size } else { old_root_v.alloc };
    let total_new_bytes = if apparent { new_root_v.size } else { new_root_v.alloc };
    let total_delta_bytes = (total_new_bytes as i128) - (total_old_bytes as i128);

    let mut grew: Vec<DiffEntry> = Vec::new();
    let mut shrank: Vec<DiffEntry> = Vec::new();
    let min_i = min_abs_delta as i128;

    for (rel, &(new_b, new_f)) in &new_map {
        if rel.is_empty() {
            continue;
        }
        let (old_b, old_f) = old_map.get(rel).copied().unwrap_or((0, 0));
        let delta = (new_b as i128) - (old_b as i128);
        if delta >= min_i && delta > 0 {
            grew.push(DiffEntry {
                path: String::from_utf8_lossy(rel).into_owned(),
                old_bytes: old_b,
                new_bytes: new_b,
                delta_bytes: delta,
                old_files: old_f,
                new_files: new_f,
                delta_files: (new_f as i64) - (old_f as i64),
            });
        } else if -delta >= min_i && delta < 0 {
            shrank.push(DiffEntry {
                path: String::from_utf8_lossy(rel).into_owned(),
                old_bytes: old_b,
                new_bytes: new_b,
                delta_bytes: delta,
                old_files: old_f,
                new_files: new_f,
                delta_files: (new_f as i64) - (old_f as i64),
            });
        }
    }

    // Deleted directories present in old_map but missing from new_map
    for (rel, &(old_b, old_f)) in &old_map {
        if rel.is_empty() || new_map.contains_key(rel) {
            continue;
        }
        let delta = -(old_b as i128);
        if -delta >= min_i && old_b > 0 {
            shrank.push(DiffEntry {
                path: String::from_utf8_lossy(rel).into_owned(),
                old_bytes: old_b,
                new_bytes: 0,
                delta_bytes: delta,
                old_files: old_f,
                new_files: 0,
                delta_files: -(old_f as i64),
            });
        }
    }

    grew.sort_unstable_by(|a, b| b.delta_bytes.cmp(&a.delta_bytes));
    shrank.sort_unstable_by(|a, b| a.delta_bytes.cmp(&b.delta_bytes));
    grew.truncate(limit);
    shrank.truncate(limit);

    DiffReport {
        old_root: String::from_utf8_lossy(old_idx.root_path_bytes()).into_owned(),
        new_root: String::from_utf8_lossy(new_idx.root_path_bytes()).into_owned(),
        old_built_at: old_idx.header().built_at_unix,
        new_built_at: new_idx.header().built_at_unix,
        total_old_bytes,
        total_new_bytes,
        total_delta_bytes,
        top_grew: grew,
        top_shrank: shrank,
        duration_us: start.elapsed().as_micros() as u64,
    }
}

/// Exact unique-to-subtree hardlink-aware reclaimable space calculation.
#[derive(Debug, Clone)]
pub struct ReclaimReport {
    pub path: PathBuf,
    pub total_alloc_bytes: u64,
    pub total_apparent_bytes: u64,
    pub unique_reclaimable_alloc_bytes: u64,
    pub unique_reclaimable_apparent_bytes: u64,
    pub shared_outside_alloc_bytes: u64,
    pub unique_files: usize,
    pub shared_outside_files: usize,
    pub duration_us: u64,
}

fn open_meta_mmap(index_path: &Path, node_count: usize) -> io::Result<Mmap> {
    let mp = meta_path_for(index_path);
    let f = File::open(&mp)?;
    let m = unsafe { Mmap::map(&f)? };
    let need = node_count * std::mem::size_of::<MetaRecord>();
    if m.len() < need {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated .meta sidecar",
        ));
    }
    Ok(m)
}

/// Compute the TRUE space freed if `target` were deleted:
/// - Files whose `(dev, inode)` appears ONLY inside `target` (even if hardlinked multiple times
///   within `target`) WILL be freed -> counted once in `unique_reclaimable_alloc_bytes`.
/// - Files whose `(dev, inode)` ALSO has a hardlink anywhere outside `target` will NOT be freed ->
///   reported separately in `shared_outside_alloc_bytes`.
pub fn true_reclaimable(idx: &MmapIndex, target: NodeRef, threads: usize) -> io::Result<ReclaimReport> {
    let start = Instant::now();
    let target_id = match target {
        NodeRef::Base(id) => id,
        NodeRef::Overlay(_) => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "compact index before running reclaim on overlay-only directories",
            ));
        }
    };

    let nodes = idx.nodes();
    let meta_mmap = open_meta_mmap(idx.index_path(), nodes.len())?;
    let metas: &[MetaRecord] = unsafe {
        slice::from_raw_parts(meta_mmap.as_ptr() as *const MetaRecord, nodes.len())
    };

    // 1. Mark every base node belonging to `target` subtree and collect its unique `(dev, inode)` table.
    let mut in_subtree = vec![false; nodes.len()];
    let mut stack = vec![target_id];
    let mut subtree_inodes: FxHashMap<(u64, u64), (u64, u64)> = FxHashMap::default();
    let mut zero_ino_alloc = 0u64;
    let mut zero_ino_size = 0u64;
    let mut zero_ino_files = 0usize;

    while let Some(id) = stack.pop() {
        let uid = id as usize;
        if uid >= nodes.len() || in_subtree[uid] {
            continue;
        }
        in_subtree[uid] = true;
        let n = &nodes[uid];
        if n.is_dir() {
            if n.dir_idx != NO_NODE {
                let d = idx.dirs()[n.dir_idx as usize];
                let first = d.first_child;
                let end = first + d.child_count;
                for c in first..end {
                    stack.push(c);
                }
            }
        } else if n.is_file() {
            let m = metas[uid];
            if m.inode == 0 {
                zero_ino_alloc += n.alloc;
                zero_ino_size += n.size;
                zero_ino_files += 1;
            } else {
                // Keep max(alloc, size) across hardlink copies in subtree (since hardlink-deduped
                // secondary entries store 0, while the primary entry stores the real alloc/size!).
                subtree_inodes
                    .entry((m.dev, m.inode))
                    .and_modify(|e| {
                        if n.alloc > e.0 {
                            e.0 = n.alloc;
                        }
                        if n.size > e.1 {
                            e.1 = n.size;
                        }
                    })
                    .or_insert((n.alloc, n.size));
            }
        }
    }

    // 2. Scan all files OUTSIDE `target` in parallel to find any `(dev, inode)` shared outside `target`
    //    (and also recover the real alloc/size if the primary non-deduped copy lived outside `target`!).
    let shared_outside: Mutex<FxHashMap<(u64, u64), (u64, u64)>> = Mutex::new(FxHashMap::default());
    if !subtree_inodes.is_empty() && target_id != 0 {
        let n_threads = threads.clamp(1, 16);
        let chunk = nodes.len().div_ceil(n_threads);
        std::thread::scope(|s| {
            for t in 0..n_threads {
                let lo = t * chunk;
                let hi = ((t + 1) * chunk).min(nodes.len());
                let in_sub_ref = &in_subtree;
                let sub_ino_ref = &subtree_inodes;
                let shared_ref = &shared_outside;
                s.spawn(move || {
                    let mut local: Vec<((u64, u64), (u64, u64))> = Vec::new();
                    for i in lo..hi {
                        if in_sub_ref[i] {
                            continue;
                        }
                        let n = &nodes[i];
                        if !n.is_file() {
                            continue;
                        }
                        let m = metas[i];
                        if m.inode != 0 && sub_ino_ref.contains_key(&(m.dev, m.inode)) {
                            local.push(((m.dev, m.inode), (n.alloc, n.size)));
                        }
                    }
                    if !local.is_empty() {
                        let mut guard = shared_ref.lock().unwrap();
                        for (k, (a, sz)) in local {
                            guard
                                .entry(k)
                                .and_modify(|e| {
                                    if a > e.0 {
                                        e.0 = a;
                                    }
                                    if sz > e.1 {
                                        e.1 = sz;
                                    }
                                })
                                .or_insert((a, sz));
                        }
                    }
                });
            }
        });
    }

    let shared_map = shared_outside.into_inner().unwrap();
    let mut unique_alloc = zero_ino_alloc;
    let mut unique_size = zero_ino_size;
    let mut unique_files = zero_ino_files;
    let mut shared_alloc = 0u64;
    let mut shared_size = 0u64;
    let mut shared_files = 0usize;

    for (key, (a_in, s_in)) in subtree_inodes {
        if let Some(&(a_out, s_out)) = shared_map.get(&key) {
            shared_alloc += a_in.max(a_out);
            shared_size += s_in.max(s_out);
            shared_files += 1;
        } else {
            unique_alloc += a_in;
            unique_size += s_in;
            unique_files += 1;
        }
    }

    Ok(ReclaimReport {
        path: idx.full_path(target),
        total_alloc_bytes: unique_alloc + shared_alloc,
        total_apparent_bytes: unique_size + shared_size,
        unique_reclaimable_alloc_bytes: unique_alloc,
        unique_reclaimable_apparent_bytes: unique_size,
        shared_outside_alloc_bytes: shared_alloc,
        unique_files,
        shared_outside_files: shared_files,
        duration_us: start.elapsed().as_micros() as u64,
    })
}

/// Entry representing a stale folder untouched for >= N days.
#[derive(Debug, Clone)]
pub struct StaleFolder {
    pub path: PathBuf,
    pub alloc_bytes: u64,
    pub apparent_bytes: u64,
    pub subtree_files: u32,
    pub last_mtime_unix: i64,
    pub age_days: f64,
}

#[derive(Debug, Clone)]
pub struct StaleReport {
    pub root: PathBuf,
    pub cutoff_days: u64,
    pub folders: Vec<StaleFolder>,
    pub duration_us: u64,
}

/// Find the largest folders untouched in `older_than_days`+ days by computing bottom-up `max_mtime`
/// across `.sqi` + `.meta`. Suppresses nested children of already-stale parents so only the
/// highest stale root folders are surfaced (no duplicate subdir spam).
pub fn find_stale_folders(
    idx: &MmapIndex,
    start_node: NodeRef,
    older_than_days: u64,
    min_bytes: u64,
    limit: usize,
    apparent: bool,
) -> io::Result<StaleReport> {
    let t0 = Instant::now();
    let start_id = match start_node {
        NodeRef::Base(id) => id as usize,
        NodeRef::Overlay(_) => 0,
    };
    let nodes = idx.nodes();
    let dirs = idx.dirs();
    let meta_mmap = open_meta_mmap(idx.index_path(), nodes.len())?;
    let metas: &[MetaRecord] = unsafe {
        slice::from_raw_parts(meta_mmap.as_ptr() as *const MetaRecord, nodes.len())
    };

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let cutoff_unix = now_unix - (older_than_days as i64) * 86_400;

    // Nodes in `SQI2` are BFS-ordered, so every parent has index < its children!
    // One reverse pass computes exact `max_mtime[i]` for every subtree in O(N) time!
    let mut max_mtime: Vec<i64> = metas.iter().map(|m| m.mtime_sec).collect();
    for i in (1..nodes.len()).rev() {
        let p = nodes[i].parent as usize;
        if p < nodes.len() && max_mtime[i] > max_mtime[p] {
            max_mtime[p] = max_mtime[i];
        }
    }

    // BFS top-down from `start_id`: when a directory is stale (max_mtime <= cutoff), record it
    // and DO NOT descend into its children (prevents reporting 500 subdirs of one stale cache!).
    let mut stale: Vec<StaleFolder> = Vec::new();
    let mut visited_dirs: FxHashSet<usize> = FxHashSet::default();
    let mut queue: Vec<usize> = vec![start_id];

    while let Some(id) = queue.pop() {
        if id >= nodes.len() || !visited_dirs.insert(id) {
            continue;
        }
        let n = &nodes[id];
        if !n.is_dir() {
            continue;
        }
        let bytes = if apparent { n.size } else { n.alloc };
        if bytes < min_bytes {
            continue;
        }
        let mt = max_mtime[id];
        if id != start_id && mt > 0 && mt <= cutoff_unix {
            let sub_files = if n.dir_idx != NO_NODE {
                dirs[n.dir_idx as usize].subtree_files
            } else {
                0
            };
            stale.push(StaleFolder {
                path: idx.full_path(NodeRef::Base(id as u32)),
                alloc_bytes: n.alloc,
                apparent_bytes: n.size,
                subtree_files: sub_files,
                last_mtime_unix: mt,
                age_days: ((now_unix - mt).max(0) as f64) / 86_400.0,
            });
            continue; // Do not descend into already-stale folder
        }
        if n.dir_idx != NO_NODE {
            let d = dirs[n.dir_idx as usize];
            for c in d.first_child..(d.first_child + d.child_count) {
                if nodes[c as usize].is_dir() {
                    queue.push(c as usize);
                }
            }
        }
    }

    stale.sort_unstable_by(|a, b| {
        let av = if apparent { a.apparent_bytes } else { a.alloc_bytes };
        let bv = if apparent { b.apparent_bytes } else { b.alloc_bytes };
        bv.cmp(&av)
    });
    stale.truncate(limit);

    Ok(StaleReport {
        root: idx.full_path(start_node),
        cutoff_days: older_than_days,
        folders: stale,
        duration_us: t0.elapsed().as_micros() as u64,
    })
}
