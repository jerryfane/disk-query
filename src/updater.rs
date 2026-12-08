use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::slice;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rustc_hash::FxHashMap;

use crate::builder::{build_and_write_index, BuildSummary};
use crate::delta::{DeltaOverlay, NodeRef, OverlayNode};
use crate::format::{
    align_up_64, delta_path_for, fmask_path_for, meta_path_for, DirRecord, FileHeader, MetaRecord,
    NodeRecord, FLAG_HARDLINK_DEDUP, FLAG_KIND_MASK, HEADER_FLAG_FMASK_V2,
    HEADER_FLAG_NUL_DELIM_NAMES, KIND_DIR, KIND_FILE, KIND_OTHER, MAGIC, NO_NODE, VERSION,
};
use crate::fuzzy::char_mask_v2;
use crate::index::{apply_signed_u32, apply_signed_u64, MmapIndex};
use crate::platform::{bytes_to_os_string, canonicalize_clean, os_str_bytes, path_bytes};
use crate::scanner::{
    is_macos_tcc_dir, is_private_dir_name, is_private_or_tcc_under_root, read_dir_entries,
    scan_tree, unpack_ref, ScanOptions, ROOT_REF,
};

/// Minimum seconds between automatic full-root rescans triggered by FSEvents `USER_DROPPED` /
/// `MUST_SCAN_SUBDIRS` in background `dq watch` mode, preventing back-to-back CPU/RAM bursts.
const WATCH_ROOT_RESCAN_COOLDOWN_SECS: i64 = 3600;

#[derive(Debug, Clone)]
pub struct DirtyEvent {
    pub path: PathBuf,
    pub rescan_subtree: bool,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct UpdateStats {
    pub dirty_dirs_processed: usize,
    pub subtrees_rescanned: usize,
    pub entries_added: usize,
    pub entries_removed: usize,
    pub entries_modified: usize,
    pub delta_bytes: u64,
    pub root_alloc: u64,
    pub compacted: bool,
    pub duration_ms: u64,
}

/// Apply dirty directory events into the lightweight `<index>.delta` overlay sidecar in
/// O(changed_dirs) time — keeping the base `DQI2` index 100% immutable!
/// Even on a 26M+ node disk, adding/modifying/deleting files writes only a few KB and
/// completes in milliseconds. Auto-compacts only if the delta grows very large.
pub fn apply_delta_update(
    index_path: &Path,
    events: &[DirtyEvent],
    opts: &ScanOptions,
    new_event_id: u64,
) -> io::Result<UpdateStats> {
    apply_delta_update_with_mode(index_path, events, opts, new_event_id, false)
}

/// Same as `apply_delta_update`, but when `isolate_heavy` is true (used by the long-lived
/// `dq watch` daemon), full root rescans and auto-compactions run in a short-lived child
/// `dq` process so the OS immediately reclaims 100% of their peak memory on exit instead
/// of leaving multi-GB freed pages pinned in macOS `libmalloc`'s `Malloc Large (empty)` cache.
pub fn apply_delta_update_with_mode(
    index_path: &Path,
    events: &[DirtyEvent],
    opts: &ScanOptions,
    new_event_id: u64,
    isolate_heavy: bool,
) -> io::Result<UpdateStats> {
    let start = Instant::now();
    let idx = MmapIndex::open_without_fmask(index_path)?;
    let meta_mmap = idx.open_meta()?;
    let meta_slice = meta_mmap.as_ref().map(|m| idx.meta_slice(m));
    let root_path = idx.root_path();
    let root_dev = idx.header().root_dev;

    let mut delta = idx.overlay().cloned().unwrap_or_else(|| {
        DeltaOverlay::new(
            idx.header().built_at_unix,
            idx.header().node_count,
            idx.header().last_event_id,
        )
    });

    let mut stats = UpdateStats::default();
    if events.is_empty() {
        if new_event_id > delta.last_event_id && idx.overlay().is_some() {
            delta.last_event_id = new_event_id;
            delta.updated_at_unix = unix_now();
            stats.delta_bytes = delta.save(&delta_path_for(index_path))?;
        }
        stats.root_alloc = live_totals(&idx, &delta, NodeRef::Base(0)).0;
        stats.duration_ms = start.elapsed().as_millis() as u64;
        return Ok(stats);
    }

    // Normalize events into deduplicated live directories inside root_path
    let mut dir_map: FxHashMap<PathBuf, bool> = FxHashMap::default();
    for ev in events {
        let mut p = ev.path.clone();
        if !p.starts_with(&root_path) {
            let c = canonicalize_clean(&p);
            if c.starts_with(&root_path) {
                p = c;
            } else {
                continue;
            }
        }
        if opts.skip_private && is_private_or_tcc_under_root(&root_path, &p) {
            continue;
        }
        while !p.is_dir() {
            if p == root_path {
                break;
            }
            if let Some(parent) = p.parent() {
                p = parent.to_path_buf();
            } else {
                break;
            }
        }
        if !p.starts_with(&root_path) {
            continue;
        }
        if opts.skip_private && is_private_or_tcc_under_root(&root_path, &p) {
            continue;
        }
        let e = dir_map.entry(p).or_insert(false);
        if ev.rescan_subtree {
            *e = true;
        }
    }

    let mut ordered: Vec<(PathBuf, bool)> = dir_map.into_iter().collect();
    ordered.sort_by_key(|(p, _)| p.components().count());

    // Pre-fetch single-dir OS listings in parallel across P-cores for non-subtree dirty dirs!
    let single_dirs: Vec<PathBuf> = ordered
        .iter()
        .filter(|(_, rescan)| !*rescan)
        .map(|(p, _)| p.clone())
        .collect();
    let mut prefetched: FxHashMap<PathBuf, Vec<crate::scanner::DirEntryMeta>> =
        if single_dirs.len() >= 8 && opts.threads > 1 {
            let n_threads = opts.threads.clamp(2, 6).min(single_dirs.len());
            let chunk = (single_dirs.len() + n_threads - 1) / n_threads;
            let background = opts.background;
            let parts: Vec<Vec<(PathBuf, Vec<crate::scanner::DirEntryMeta>)>> =
                std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(n_threads);
                    for slice in single_dirs.chunks(chunk) {
                        handles.push(scope.spawn(move || {
                            if background {
                                crate::scanner::set_current_thread_background();
                            }
                            let mut scratch = vec![0u8; 128 * 1024];
                            let mut out = Vec::with_capacity(slice.len());
                            for p in slice {
                                if let Ok(entries) = read_dir_entries(p, &mut scratch) {
                                    out.push((p.clone(), entries));
                                }
                            }
                            out
                        }));
                    }
                    handles
                        .into_iter()
                        .map(|h| h.join().expect("delta prefetch worker panicked"))
                        .collect()
                });
            let mut map = FxHashMap::with_capacity_and_hasher(single_dirs.len(), Default::default());
            for part in parts {
                for (p, e) in part {
                    map.insert(p, e);
                }
            }
            map
        } else {
            FxHashMap::default()
        };

    let mut rescanned_roots: Vec<PathBuf> = Vec::new();
    let mut scratch = vec![0u8; 128 * 1024];

    for (mut dir_path, mut rescan_subtree) in ordered {
        if rescanned_roots.iter().any(|r| dir_path.starts_with(r)) {
            continue;
        }

        // Resolve `dir_path` against current live (base + delta) tree.
        let dir_ref = match lookup_live_dir(&idx, &delta, &dir_path) {
            Some(r) => r,
            None => {
                // Intermediate ancestor not yet in tree -> lift to highest existing ancestor
                let mut cur = dir_path.clone();
                let mut found = None;
                while cur != root_path {
                    if let Some(p) = cur.parent() {
                        cur = p.to_path_buf();
                        if let Some(r) = lookup_live_dir(&idx, &delta, &cur) {
                            found = Some((cur, r));
                            break;
                        }
                    } else {
                        break;
                    }
                }
                match found {
                    Some((anc_path, anc_ref)) => {
                        // Single-dir diff on the highest existing ancestor discovers and grafts
                        // ONLY the newly created child branch without rescanning the entire ancestor!
                        dir_path = anc_path;
                        rescan_subtree = false;
                        anc_ref
                    }
                    None => continue,
                }
            }
        };

        if rescan_subtree {
            if dir_ref == NodeRef::Base(0) {
                let since_last_full = unix_now().saturating_sub(idx.header().built_at_unix);
                if opts.background && since_last_full < WATCH_ROOT_RESCAN_COOLDOWN_SECS {
                    // Rate-limit automatic full root rescans in background watch mode to at most
                    // once per hour; fall through to a fast single-dir diff of root instead.
                    rescan_subtree = false;
                } else {
                    // Full root rescan requested (e.g. kernel dropped events across entire root)
                    drop(meta_mmap);
                    drop(idx);
                    if isolate_heavy && run_scan_subprocess(index_path, &root_path, opts).is_ok() {
                        if let Ok(fresh) = MmapIndex::open_without_fmask(index_path) {
                            stats.root_alloc = fresh.node_view(NodeRef::Base(0)).alloc;
                        }
                    } else {
                        let scan = scan_tree(&root_path, opts)?;
                        let summary = build_and_write_index(&scan, index_path, new_event_id)?;
                        stats.root_alloc = summary.total_alloc;
                    }
                    stats.subtrees_rescanned += 1;
                    stats.compacted = true;
                    stats.duration_ms = start.elapsed().as_millis() as u64;
                    return Ok(stats);
                }
            }
        }
        if rescan_subtree {
            // Replace subtree under its parent using minimal DirPatch
            let parent_ref = live_parent_of(&idx, &delta, dir_ref);
            let Some(parent_ref) = parent_ref else { continue };
            let (oa, os, of, od) = live_totals(&idx, &delta, dir_ref);
            patch_remove_child(&mut delta, parent_ref, dir_ref);
            tombstone_subtree(&idx, &mut delta, dir_ref);
            stats.entries_removed += 1;

            let mut d_alloc = -(oa as i128);
            let mut d_size = -(os as i128);
            let mut d_files = -(of as i64);
            let mut d_dirs = -(od as i64);

            if dir_path.is_dir() {
                if let Ok((new_ref, na, ns, nf, nd, added)) =
                    graft_overlay_subtree(&mut delta, parent_ref, &dir_path, opts)
                {
                    if let NodeRef::Overlay(oid) = new_ref {
                        patch_add_child(&mut delta, parent_ref, oid);
                    }
                    d_alloc += na as i128;
                    d_size += ns as i128;
                    d_files += nf as i64;
                    d_dirs += nd as i64;
                    stats.entries_added += added;
                }
            }
            propagate_delta(&idx, &mut delta, parent_ref, d_alloc, d_size, d_files, d_dirs);
            stats.subtrees_rescanned += 1;
            rescanned_roots.push(dir_path);
            continue;
        }

        // Fast surgical single-directory diff: take parallel prefetched entries (zero clone!)
        let live_entries = match prefetched.remove(&dir_path) {
            Some(e) => e,
            None => match read_dir_entries(&dir_path, &mut scratch) {
                Ok(e) => e,
                Err(_) => continue,
            },
        };
        stats.dirty_dirs_processed += 1;

        let old_children = live_children(&idx, &delta, dir_ref);
        // Zero-alloc name lookup borrowing directly from base mmap / overlay_nodes (no per-file Vec<u8>!)
        let mut old_by_name: FxHashMap<&[u8], (NodeRef, bool)> =
            FxHashMap::with_capacity_and_hasher(old_children.len(), Default::default());
        for &cid in &old_children {
            old_by_name.insert(live_name(&idx, &delta, cid), (cid, false));
        }

        let mut modified_or_new_entries: Vec<(Option<NodeRef>, crate::scanner::DirEntryMeta)> =
            Vec::new();

        let dir_path_bytes_cow = path_bytes(&dir_path);
        let dir_path_bytes = dir_path_bytes_cow.as_ref();
        for entry in live_entries {
            if opts.one_file_system && entry.dev != 0 && entry.dev != root_dev {
                continue;
            }
            if entry.kind == KIND_DIR
                && opts.skip_private
                && (is_private_dir_name(&entry.name)
                    || is_macos_tcc_dir(dir_path_bytes, &entry.name))
            {
                continue;
            }
            if let Some((old_ref, seen)) = old_by_name.get_mut(entry.name.as_slice()) {
                *seen = true;
                let old_ref = *old_ref;
                let old_flags = live_flags(&idx, &delta, old_ref);
                let old_kind = old_flags & FLAG_KIND_MASK;
                if old_kind == entry.kind {
                    if entry.kind == KIND_FILE {
                        let (oa, os, _, _) = live_totals(&idx, &delta, old_ref);
                        let (old_mtime, old_ino, _old_dev) =
                            live_meta(&idx, meta_slice, &delta, old_ref);
                        let is_dedup = (old_flags & FLAG_HARDLINK_DEDUP) != 0;
                        if (is_dedup
                            && entry.nlink > 1
                            && old_ino == entry.inode
                            && old_mtime == entry.mtime_sec)
                            || (oa == entry.self_alloc
                                && os == entry.self_size
                                && old_mtime == entry.mtime_sec
                                && old_ino == entry.inode)
                        {
                            continue;
                        }
                        modified_or_new_entries.push((Some(old_ref), entry));
                    }
                } else {
                    modified_or_new_entries.push((Some(old_ref), entry));
                }
            } else {
                modified_or_new_entries.push((None, entry));
            }
        }

        let removed_refs: Vec<NodeRef> = old_by_name
            .into_values()
            .filter_map(|(r, seen)| if !seen { Some(r) } else { None })
            .collect();

        if modified_or_new_entries.is_empty() && removed_refs.is_empty() {
            continue;
        }

        let mut d_alloc: i128 = 0;
        let mut d_size: i128 = 0;
        let mut d_files: i64 = 0;
        let mut d_dirs: i64 = 0;

        for (maybe_old, entry) in modified_or_new_entries {
            if let Some(old_ref) = maybe_old {
                let old_kind = live_flags(&idx, &delta, old_ref) & FLAG_KIND_MASK;
                if old_kind == entry.kind && entry.kind == KIND_FILE {
                    let (oa, os, _, _) = live_totals(&idx, &delta, old_ref);
                    d_alloc += entry.self_alloc as i128 - oa as i128;
                    d_size += entry.self_size as i128 - os as i128;
                    stats.entries_modified += 1;
                    match old_ref {
                        NodeRef::Overlay(oid) => {
                            // Mutate existing OverlayNode in place — zero extra delta bloat!
                            let on = &mut delta.overlay_nodes[oid as usize];
                            on.flags = entry.kind;
                            on.alloc = entry.self_alloc;
                            on.size = entry.self_size;
                            on.mtime_sec = entry.mtime_sec;
                            on.inode = entry.inode;
                            on.dev = entry.dev;
                        }
                        NodeRef::Base(bid) => {
                            delta.tombstoned_base.insert(bid);
                            patch_remove_child(&mut delta, dir_ref, NodeRef::Base(bid));
                            let oid = delta.overlay_nodes.len() as u32;
                            delta.overlay_nodes.push(OverlayNode {
                                parent: dir_ref,
                                name: entry.name,
                                flags: entry.kind,
                                alloc: entry.self_alloc,
                                size: entry.self_size,
                                subtree_files: 1,
                                subtree_dirs: 0,
                                mtime_sec: entry.mtime_sec,
                                inode: entry.inode,
                                dev: entry.dev,
                                children: Vec::new(),
                            });
                            patch_add_child(&mut delta, dir_ref, oid);
                        }
                    }
                } else {
                    let (oa, os, of, od) = live_totals(&idx, &delta, old_ref);
                    patch_remove_child(&mut delta, dir_ref, old_ref);
                    tombstone_subtree(&idx, &mut delta, old_ref);
                    d_alloc -= oa as i128;
                    d_size -= os as i128;
                    d_files -= of as i64;
                    d_dirs -= od as i64;
                    stats.entries_removed += 1;

                    if entry.kind == KIND_DIR {
                        let child_path = dir_path.join(bytes_to_os_string(&entry.name));
                        if let Ok((new_ref, na, ns, nf, nd, added)) =
                            graft_overlay_subtree(&mut delta, dir_ref, &child_path, opts)
                        {
                            if let NodeRef::Overlay(oid) = new_ref {
                                patch_add_child(&mut delta, dir_ref, oid);
                            }
                            d_alloc += na as i128;
                            d_size += ns as i128;
                            d_files += nf as i64;
                            d_dirs += nd as i64;
                            stats.entries_added += added;
                            stats.subtrees_rescanned += 1;
                        }
                    } else {
                        let is_file = entry.kind == KIND_FILE;
                        let oid = delta.overlay_nodes.len() as u32;
                        delta.overlay_nodes.push(OverlayNode {
                            parent: dir_ref,
                            name: entry.name,
                            flags: entry.kind,
                            alloc: entry.self_alloc,
                            size: entry.self_size,
                            subtree_files: if is_file { 1 } else { 0 },
                            subtree_dirs: 0,
                            mtime_sec: entry.mtime_sec,
                            inode: entry.inode,
                            dev: entry.dev,
                            children: Vec::new(),
                        });
                        patch_add_child(&mut delta, dir_ref, oid);
                        d_alloc += entry.self_alloc as i128;
                        d_size += entry.self_size as i128;
                        if is_file {
                            d_files += 1;
                        }
                        stats.entries_added += 1;
                    }
                }
            } else if entry.kind == KIND_DIR {
                let child_path = dir_path.join(bytes_to_os_string(&entry.name));
                if let Ok((new_ref, na, ns, nf, nd, added)) =
                    graft_overlay_subtree(&mut delta, dir_ref, &child_path, opts)
                {
                    if let NodeRef::Overlay(oid) = new_ref {
                        patch_add_child(&mut delta, dir_ref, oid);
                    }
                    d_alloc += na as i128;
                    d_size += ns as i128;
                    d_files += nf as i64;
                    d_dirs += nd as i64;
                    stats.entries_added += added;
                    stats.subtrees_rescanned += 1;
                }
            } else {
                let is_file = entry.kind == KIND_FILE;
                let oid = delta.overlay_nodes.len() as u32;
                delta.overlay_nodes.push(OverlayNode {
                    parent: dir_ref,
                    name: entry.name,
                    flags: entry.kind,
                    alloc: entry.self_alloc,
                    size: entry.self_size,
                    subtree_files: if is_file { 1 } else { 0 },
                    subtree_dirs: 0,
                    mtime_sec: entry.mtime_sec,
                    inode: entry.inode,
                    dev: entry.dev,
                    children: Vec::new(),
                });
                patch_add_child(&mut delta, dir_ref, oid);
                d_alloc += entry.self_alloc as i128;
                d_size += entry.self_size as i128;
                if is_file {
                    d_files += 1;
                }
                stats.entries_added += 1;
            }
        }

        for old_ref in removed_refs {
            let (oa, os, of, od) = live_totals(&idx, &delta, old_ref);
            patch_remove_child(&mut delta, dir_ref, old_ref);
            tombstone_subtree(&idx, &mut delta, old_ref);
            d_alloc -= oa as i128;
            d_size -= os as i128;
            d_files -= of as i64;
            d_dirs -= od as i64;
            stats.entries_removed += 1;
        }

        propagate_delta(&idx, &mut delta, dir_ref, d_alloc, d_size, d_files, d_dirs);
    }

    delta.last_event_id = new_event_id.max(delta.last_event_id);
    delta.updated_at_unix = unix_now();

    let delta_path = delta_path_for(index_path);
    stats.delta_bytes = delta.save(&delta_path)?;
    stats.root_alloc = live_totals(&idx, &delta, NodeRef::Base(0)).0;

    let should_compact = delta.should_compact();
    drop(meta_mmap);
    drop(idx);

    if should_compact {
        if isolate_heavy && run_compact_subprocess(index_path).is_ok() {
            if let Ok(fresh) = MmapIndex::open_without_fmask(index_path) {
                stats.root_alloc = fresh.node_view(NodeRef::Base(0)).alloc;
            }
        } else {
            let summary = compact_index(index_path)?;
            stats.root_alloc = summary.total_alloc;
        }
        stats.compacted = true;
        stats.delta_bytes = 0;
    }

    stats.duration_ms = start.elapsed().as_millis() as u64;
    Ok(stats)
}

fn run_compact_subprocess(index_path: &Path) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let status = Command::new(exe)
        .arg("-i")
        .arg(index_path)
        .arg("compact")
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Other,
            format!("dq compact subprocess exited with {status}"),
        ))
    }
}

pub(crate) fn run_delta_subprocess(
    index_path: &Path,
    events: &[DirtyEvent],
    opts: &ScanOptions,
    new_event_id: u64,
) -> io::Result<UpdateStats> {
    use std::process::Stdio;

    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("-i")
        .arg(index_path)
        .arg("_apply-events")
        .arg("--cursor")
        .arg(new_event_id.to_string())
        .arg("--threads")
        .arg(opts.threads.max(1).to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    if opts.one_file_system {
        cmd.arg("-x");
    }
    if !opts.skip_private {
        cmd.arg("--include-private");
    }
    if !opts.skip_virtual_fs {
        cmd.arg("--no-skip-virtual");
    }
    if opts.background {
        cmd.arg("--background");
    }
    for ex in &opts.exclude_paths {
        cmd.arg("--exclude").arg(ex);
    }

    let mut child = cmd.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let mut w = BufWriter::new(&mut stdin);
        for ev in events {
            let flag = if ev.rescan_subtree { b'R' } else { b'D' };
            w.write_all(&[flag])?;
            w.write_all(path_bytes(&ev.path).as_ref())?;
            w.write_all(&[0u8])?;
        }
        w.flush()?;
    }

    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("dq _apply-events subprocess exited with {}", output.status),
        ));
    }

    let line = std::str::from_utf8(&output.stdout)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid utf8 from _apply-events"))?
        .lines()
        .last()
        .unwrap_or("")
        .trim();
    let cols: Vec<&str> = line.split_whitespace().collect();
    if cols.len() != 9 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected _apply-events output: {line:?}"),
        ));
    }
    let parse_usize = |s: &str| {
        s.parse::<usize>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad usize"))
    };
    let parse_u64 = |s: &str| {
        s.parse::<u64>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad u64"))
    };
    Ok(UpdateStats {
        dirty_dirs_processed: parse_usize(cols[0])?,
        subtrees_rescanned: parse_usize(cols[1])?,
        entries_added: parse_usize(cols[2])?,
        entries_removed: parse_usize(cols[3])?,
        entries_modified: parse_usize(cols[4])?,
        delta_bytes: parse_u64(cols[5])?,
        root_alloc: parse_u64(cols[6])?,
        compacted: cols[7] == "1",
        duration_ms: parse_u64(cols[8])?,
    })
}

pub(crate) fn run_scan_subprocess(
    index_path: &Path,
    root_path: &Path,
    opts: &ScanOptions,
) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("-i")
        .arg(index_path)
        .arg("scan")
        .arg(root_path)
        .arg("--no-watch")
        .arg("--threads")
        .arg(opts.threads.max(1).to_string());
    if opts.one_file_system {
        cmd.arg("-x");
    }
    if !opts.skip_private {
        cmd.arg("--include-private");
    }
    if !opts.skip_virtual_fs {
        cmd.arg("--no-skip-virtual");
    }
    if opts.background {
        cmd.arg("--background");
    }
    for ex in &opts.exclude_paths {
        cmd.arg("--exclude").arg(ex);
    }
    let status = cmd.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Other,
            format!("dq scan subprocess exited with {status}"),
        ))
    }
}

/// Compact `base .dqi + .delta` into a fresh, clean, pre-sorted `DQI2` index and delete `.delta`.
/// Streams `.meta`, `.fmask`, and `names` directly to disk during BFS and queues only directories,
/// cutting peak compaction memory by ~2.5-3x compared to buffering every section in RAM.
pub fn compact_index(index_path: &Path) -> io::Result<BuildSummary> {
    let start = Instant::now();
    let idx = MmapIndex::open_without_fmask(index_path)?;
    let meta_mmap = idx.open_meta()?;
    let meta_slice = meta_mmap.as_ref().map(|m| idx.meta_slice(m));
    let last_event_id = idx.effective_last_event_id();
    let header_flags = idx.header().flags | HEADER_FLAG_NUL_DELIM_NAMES | HEADER_FLAG_FMASK_V2;
    let root_dev = idx.header().root_dev;
    let root_path_bytes = idx.root_path_bytes().to_vec();

    if let Some(parent) = index_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let pid = std::process::id();
    let meta_path = meta_path_for(index_path);
    let fmask_path = fmask_path_for(index_path);
    let tmp_main = index_path.with_extension(format!("dqi.tmp.{pid}"));
    let tmp_meta = meta_path.with_extension(format!("meta.tmp.{pid}"));
    let tmp_fmask = fmask_path.with_extension(format!("fmask.tmp.{pid}"));
    let tmp_names = index_path.with_extension(format!("names.tmp.{pid}"));

    struct CompactTmpGuard {
        paths: [PathBuf; 4],
        armed: bool,
    }
    impl Drop for CompactTmpGuard {
        fn drop(&mut self) {
            if self.armed {
                for p in &self.paths {
                    let _ = std::fs::remove_file(p);
                }
            } else {
                // Always clean up the temporary names stream file.
                let _ = std::fs::remove_file(&self.paths[3]);
            }
        }
    }
    let mut tmp_guard = CompactTmpGuard {
        paths: [
            tmp_main.clone(),
            tmp_meta.clone(),
            tmp_fmask.clone(),
            tmp_names.clone(),
        ],
        armed: true,
    };

    let mut meta_writer = BufWriter::with_capacity(256 * 1024, File::create(&tmp_meta)?);
    let mut fmask_writer = BufWriter::with_capacity(256 * 1024, File::create(&tmp_fmask)?);
    let mut names_writer = BufWriter::with_capacity(256 * 1024, File::create(&tmp_names)?);
    let mut names_len: u64 = 0;

    let est_nodes = idx.header().node_count as usize;
    let est_dirs = idx.header().dir_count as usize;
    let mut final_nodes: Vec<NodeRecord> = Vec::with_capacity(est_nodes);
    let mut final_dirs: Vec<DirRecord> = Vec::with_capacity(est_dirs);

    let push_one = |src: NodeRef,
                    final_parent: u32,
                    final_nodes: &mut Vec<NodeRecord>,
                    final_dirs: &mut Vec<DirRecord>,
                    meta_writer: &mut BufWriter<File>,
                    fmask_writer: &mut BufWriter<File>,
                    names_writer: &mut BufWriter<File>,
                    names_len: &mut u64|
     -> io::Result<(u32, bool)> {
        let v = idx.node_view(src);
        let name = idx.name_bytes(src);
        let off = *names_len;
        names_writer.write_all(name)?;
        names_writer.write_all(&[0u8])?;
        *names_len += name.len() as u64 + 1;

        let is_dir = v.is_dir();
        let dir_idx = if is_dir {
            let di = final_dirs.len() as u32;
            final_dirs.push(DirRecord {
                first_child: 0,
                child_count: 0,
                subtree_files: v.subtree_files,
                subtree_dirs: v.subtree_dirs,
            });
            di
        } else {
            NO_NODE
        };

        let fid = final_nodes.len() as u32;
        let flags = v.flags & !crate::format::FLAG_DIR_UNSORTED;
        final_nodes.push(NodeRecord {
            parent: final_parent,
            dir_idx,
            name_meta: NodeRecord::pack_name_meta(
                off,
                name.len().min(u16::MAX as usize) as u16,
                flags,
            ),
            alloc: v.alloc,
            size: v.size,
        });

        let (mtime_sec, inode, dev) = match src {
            NodeRef::Base(bid) => meta_slice
                .map(|ms| {
                    let m = ms[bid as usize];
                    (m.mtime_sec, m.inode, m.dev)
                })
                .unwrap_or((0, 0, 0)),
            NodeRef::Overlay(oid) => {
                let on = &idx.overlay().unwrap().overlay_nodes[oid as usize];
                (on.mtime_sec, on.inode, on.dev)
            }
        };
        let meta_rec = MetaRecord {
            mtime_sec,
            inode,
            dev,
        };
        let meta_raw = unsafe {
            slice::from_raw_parts(
                &meta_rec as *const MetaRecord as *const u8,
                std::mem::size_of::<MetaRecord>(),
            )
        };
        meta_writer.write_all(meta_raw)?;

        let mask = char_mask_v2(name, v.is_file());
        fmask_writer.write_all(&mask.to_ne_bytes())?;
        Ok((fid, is_dir))
    };

    let (root_fid, root_is_dir) = push_one(
        NodeRef::Base(0),
        NO_NODE,
        &mut final_nodes,
        &mut final_dirs,
        &mut meta_writer,
        &mut fmask_writer,
        &mut names_writer,
        &mut names_len,
    )?;
    // Queue ONLY directories (skips ~90% leaf files -> ~10x smaller queue & far fewer lookups).
    let mut queue: Vec<(NodeRef, u32)> = Vec::with_capacity(est_dirs);
    if root_is_dir {
        queue.push((NodeRef::Base(0), root_fid));
    }
    let mut head = 0usize;

    while head < queue.len() {
        let (src_u, fid_u) = queue[head];
        head += 1;

        let mut kids = idx.children_of(src_u);
        if kids.len() > 1 {
            kids.sort_unstable_by(|&a, &b| {
                let va = idx.node_view(a);
                let vb = idx.node_view(b);
                vb.alloc.cmp(&va.alloc).then_with(|| vb.size.cmp(&va.size))
            });
        }
        if !kids.is_empty() {
            let first = final_nodes.len() as u32;
            let didx = final_nodes[fid_u as usize].dir_idx;
            if didx != NO_NODE {
                final_dirs[didx as usize].first_child = first;
                final_dirs[didx as usize].child_count = kids.len() as u32;
            }
            for c_src in kids {
                let (c_fid, c_is_dir) = push_one(
                    c_src,
                    fid_u,
                    &mut final_nodes,
                    &mut final_dirs,
                    &mut meta_writer,
                    &mut fmask_writer,
                    &mut names_writer,
                    &mut names_len,
                )?;
                if c_is_dir {
                    queue.push((c_src, c_fid));
                }
            }
        }
    }

    drop(queue);
    meta_writer.flush()?;
    fmask_writer.flush()?;
    names_writer.flush()?;
    drop(meta_writer);
    drop(fmask_writer);
    drop(names_writer);

    let elapsed = start.elapsed().as_millis() as u64;
    drop(meta_mmap);
    drop(idx);

    let root_path_offset = std::mem::size_of::<FileHeader>() as u64;
    let nodes_offset = align_up_64(root_path_offset + root_path_bytes.len() as u64);
    let nodes_bytes_len = (final_nodes.len() * std::mem::size_of::<NodeRecord>()) as u64;
    let dirs_offset = align_up_64(nodes_offset + nodes_bytes_len);
    let dirs_bytes_len = (final_dirs.len() * std::mem::size_of::<DirRecord>()) as u64;
    let names_offset = align_up_64(dirs_offset + dirs_bytes_len);
    let index_bytes = names_offset + names_len;
    let meta_bytes = (final_nodes.len() * std::mem::size_of::<MetaRecord>()) as u64;

    let header = FileHeader {
        magic: MAGIC,
        version: VERSION,
        flags: header_flags,
        node_count: final_nodes.len() as u64,
        dir_count: final_dirs.len() as u64,
        root_path_offset,
        root_path_len: root_path_bytes.len() as u64,
        nodes_offset,
        dirs_offset,
        names_offset,
        names_len,
        built_at_unix: unix_now(),
        last_event_id,
        root_dev,
        scan_duration_ms: elapsed,
        _reserved: [0; 2],
    };

    {
        let mut f = File::create(&tmp_main)?;
        let mut preamble = Vec::with_capacity(nodes_offset as usize);
        let header_bytes = unsafe {
            slice::from_raw_parts(
                &header as *const FileHeader as *const u8,
                std::mem::size_of::<FileHeader>(),
            )
        };
        preamble.extend_from_slice(header_bytes);
        preamble.extend_from_slice(&root_path_bytes);
        preamble.resize(nodes_offset as usize, 0);
        f.write_all(&preamble)?;

        let nodes_bytes = unsafe {
            slice::from_raw_parts(
                final_nodes.as_ptr() as *const u8,
                final_nodes.len() * std::mem::size_of::<NodeRecord>(),
            )
        };
        f.write_all(nodes_bytes)?;
        write_zero_pad(&mut f, dirs_offset - (nodes_offset + nodes_bytes_len))?;

        let dirs_bytes = unsafe {
            slice::from_raw_parts(
                final_dirs.as_ptr() as *const u8,
                final_dirs.len() * std::mem::size_of::<DirRecord>(),
            )
        };
        f.write_all(dirs_bytes)?;
        write_zero_pad(&mut f, names_offset - (dirs_offset + dirs_bytes_len))?;

        let mut names_in = File::open(&tmp_names)?;
        io::copy(&mut names_in, &mut f)?;
    }

    std::fs::rename(&tmp_meta, &meta_path)?;
    std::fs::rename(&tmp_fmask, &fmask_path)?;
    std::fs::rename(&tmp_main, index_path)?;
    tmp_guard.armed = false;
    let _ = std::fs::remove_file(delta_path_for(index_path));

    let root_dir = if final_nodes[0].dir_idx != NO_NODE {
        final_dirs[final_nodes[0].dir_idx as usize]
    } else {
        DirRecord::default()
    };

    Ok(BuildSummary {
        node_count: final_nodes.len(),
        dir_count: final_dirs.len(),
        total_alloc: final_nodes[0].alloc,
        total_size: final_nodes[0].size,
        total_files: root_dir.subtree_files,
        total_dirs: root_dir.subtree_dirs,
        index_bytes,
        meta_bytes,
    })
}

fn write_zero_pad<W: Write>(w: &mut W, count: u64) -> io::Result<()> {
    const ZEROS: [u8; 64] = [0u8; 64];
    let mut rem = count as usize;
    while rem > 0 {
        let n = rem.min(ZEROS.len());
        w.write_all(&ZEROS[..n])?;
        rem -= n;
    }
    Ok(())
}

fn lookup_live_dir(idx: &MmapIndex, delta: &DeltaOverlay, dir_path: &Path) -> Option<NodeRef> {
    let root = idx.root_path();
    if dir_path == root {
        return Some(NodeRef::Base(0));
    }
    let rel = dir_path.strip_prefix(&root).ok()?;
    let mut cur = NodeRef::Base(0);
    for comp in rel.components() {
        match comp {
            Component::CurDir | Component::RootDir => continue,
            Component::Normal(seg) => {
                let target_cow = os_str_bytes(seg);
                let target = target_cow.as_ref();
                let found = match cur {
                    NodeRef::Base(id) => {
                        let patch = delta.dir_patches.get(&id);
                        let in_ov = patch.and_then(|p| {
                            p.added_overlay
                                .iter()
                                .copied()
                                .find(|&oid| delta.overlay_nodes[oid as usize].name.as_slice() == target)
                                .map(NodeRef::Overlay)
                        });
                        if in_ov.is_some() {
                            in_ov
                        } else {
                            idx.base_children_range(id)
                                .find(|&cid| {
                                    let removed =
                                        patch.map(|p| p.removed_base.contains(&cid)).unwrap_or(false);
                                    !removed && idx.base_name_bytes(cid) == target
                                })
                                .map(NodeRef::Base)
                        }
                    }
                    NodeRef::Overlay(oid) => delta.overlay_nodes[oid as usize]
                        .children
                        .iter()
                        .copied()
                        .find(|&cid| live_name(idx, delta, cid) == target),
                }?;
                cur = found;
            }
            _ => return None,
        }
    }
    Some(cur)
}

fn live_children(idx: &MmapIndex, delta: &DeltaOverlay, r: NodeRef) -> Vec<NodeRef> {
    match r {
        NodeRef::Base(id) => {
            let range = idx.base_children_range(id);
            if let Some(patch) = delta.dir_patches.get(&id) {
                let mut out = Vec::with_capacity(
                    range.len().saturating_sub(patch.removed_base.len()) + patch.added_overlay.len(),
                );
                for cid in range {
                    if !patch.removed_base.contains(&cid) {
                        out.push(NodeRef::Base(cid));
                    }
                }
                for &oid in &patch.added_overlay {
                    out.push(NodeRef::Overlay(oid));
                }
                out
            } else {
                range.map(NodeRef::Base).collect()
            }
        }
        NodeRef::Overlay(oid) => delta.overlay_nodes[oid as usize].children.clone(),
    }
}

fn patch_add_child(delta: &mut DeltaOverlay, parent: NodeRef, new_oid: u32) {
    match parent {
        NodeRef::Base(bid) => {
            delta
                .dir_patches
                .entry(bid)
                .or_default()
                .added_overlay
                .push(new_oid);
        }
        NodeRef::Overlay(poid) => {
            delta.overlay_nodes[poid as usize]
                .children
                .push(NodeRef::Overlay(new_oid));
        }
    }
}

fn patch_remove_child(delta: &mut DeltaOverlay, parent: NodeRef, old_ref: NodeRef) {
    match (parent, old_ref) {
        (NodeRef::Base(bid), NodeRef::Base(old_bid)) => {
            delta
                .dir_patches
                .entry(bid)
                .or_default()
                .removed_base
                .insert(old_bid);
        }
        (NodeRef::Base(bid), NodeRef::Overlay(old_oid)) => {
            if let Some(p) = delta.dir_patches.get_mut(&bid) {
                p.added_overlay.retain(|&o| o != old_oid);
            }
        }
        (NodeRef::Overlay(poid), old_r) => {
            delta.overlay_nodes[poid as usize]
                .children
                .retain(|&c| c != old_r);
        }
    }
}

fn live_parent_of(idx: &MmapIndex, delta: &DeltaOverlay, r: NodeRef) -> Option<NodeRef> {
    match r {
        NodeRef::Base(id) => {
            let p = idx.base_node(id).parent;
            if p == NO_NODE {
                None
            } else {
                Some(NodeRef::Base(p))
            }
        }
        NodeRef::Overlay(oid) => Some(delta.overlay_nodes[oid as usize].parent),
    }
}

fn live_name<'a>(idx: &'a MmapIndex, delta: &'a DeltaOverlay, r: NodeRef) -> &'a [u8] {
    match r {
        NodeRef::Base(id) => idx.base_name_bytes(id),
        NodeRef::Overlay(oid) => &delta.overlay_nodes[oid as usize].name,
    }
}

fn live_flags(idx: &MmapIndex, delta: &DeltaOverlay, r: NodeRef) -> u8 {
    match r {
        NodeRef::Base(id) => idx.base_node(id).flags(),
        NodeRef::Overlay(oid) => delta.overlay_nodes[oid as usize].flags,
    }
}

fn live_totals(idx: &MmapIndex, delta: &DeltaOverlay, r: NodeRef) -> (u64, u64, u32, u32) {
    match r {
        NodeRef::Base(id) => {
            let n = idx.base_node(id);
            let mut alloc = n.alloc;
            let mut size = n.size;
            let (mut files, mut dirs) = match idx.base_dir(id) {
                Some(d) => (d.subtree_files, d.subtree_dirs),
                None => (if n.is_file() { 1 } else { 0 }, 0),
            };
            if let Some(dd) = delta.dir_deltas.get(&id) {
                alloc = apply_signed_u64(alloc, dd.d_alloc);
                size = apply_signed_u64(size, dd.d_size);
                files = apply_signed_u32(files, dd.d_files);
                dirs = apply_signed_u32(dirs, dd.d_dirs);
            }
            (alloc, size, files, dirs)
        }
        NodeRef::Overlay(oid) => {
            let on = &delta.overlay_nodes[oid as usize];
            (on.alloc, on.size, on.subtree_files, on.subtree_dirs)
        }
    }
}

fn live_meta(
    idx: &MmapIndex,
    meta_slice: Option<&[MetaRecord]>,
    delta: &DeltaOverlay,
    r: NodeRef,
) -> (i64, u64, u64) {
    match r {
        NodeRef::Base(id) => meta_slice
            .map(|ms| {
                let m = ms[id as usize];
                (m.mtime_sec, m.inode, m.dev)
            })
            .unwrap_or((0, 0, idx.header().root_dev)),
        NodeRef::Overlay(oid) => {
            let on = &delta.overlay_nodes[oid as usize];
            (on.mtime_sec, on.inode, on.dev)
        }
    }
}

fn propagate_delta(
    idx: &MmapIndex,
    delta: &mut DeltaOverlay,
    start: NodeRef,
    d_alloc: i128,
    d_size: i128,
    d_files: i64,
    d_dirs: i64,
) {
    if d_alloc == 0 && d_size == 0 && d_files == 0 && d_dirs == 0 {
        return;
    }
    let mut cur = Some(start);
    while let Some(r) = cur {
        match r {
            NodeRef::Overlay(oid) => {
                let on = &mut delta.overlay_nodes[oid as usize];
                on.alloc = apply_signed_u64(
                    on.alloc,
                    d_alloc.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                );
                on.size = apply_signed_u64(
                    on.size,
                    d_size.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                );
                on.subtree_files = apply_signed_u32(
                    on.subtree_files,
                    d_files.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
                );
                on.subtree_dirs = apply_signed_u32(
                    on.subtree_dirs,
                    d_dirs.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
                );
                cur = Some(on.parent);
            }
            NodeRef::Base(bid) => {
                let e = delta.dir_deltas.entry(bid).or_default();
                e.d_alloc = e
                    .d_alloc
                    .saturating_add(d_alloc.clamp(i64::MIN as i128, i64::MAX as i128) as i64);
                e.d_size = e
                    .d_size
                    .saturating_add(d_size.clamp(i64::MIN as i128, i64::MAX as i128) as i64);
                e.d_files = e
                    .d_files
                    .saturating_add(d_files.clamp(i32::MIN as i64, i32::MAX as i64) as i32);
                e.d_dirs = e
                    .d_dirs
                    .saturating_add(d_dirs.clamp(i32::MIN as i64, i32::MAX as i64) as i32);
                let p = idx.base_node(bid).parent;
                cur = if p == NO_NODE {
                    None
                } else {
                    Some(NodeRef::Base(p))
                };
            }
        }
    }
}

fn tombstone_subtree(idx: &MmapIndex, delta: &mut DeltaOverlay, root: NodeRef) {
    let mut stack = vec![root];
    while let Some(r) = stack.pop() {
        match r {
            NodeRef::Base(bid) => {
                delta.tombstoned_base.insert(bid);
                if idx.base_node(bid).is_dir() {
                    delta.tombstoned_base_dirs.insert(bid);
                    delta.dir_deltas.remove(&bid);
                    if let Some(patch) = delta.dir_patches.remove(&bid) {
                        for oid in patch.added_overlay {
                            stack.push(NodeRef::Overlay(oid));
                        }
                    }
                }
            }
            NodeRef::Overlay(oid) => {
                let kids = std::mem::take(&mut delta.overlay_nodes[oid as usize].children);
                for k in kids {
                    stack.push(k);
                }
                let on = &mut delta.overlay_nodes[oid as usize];
                on.name.clear();
                on.flags = KIND_OTHER;
                on.alloc = 0;
                on.size = 0;
                on.subtree_files = 0;
                on.subtree_dirs = 0;
            }
        }
    }
}

fn graft_overlay_subtree(
    delta: &mut DeltaOverlay,
    parent: NodeRef,
    dir_path: &Path,
    opts: &ScanOptions,
) -> io::Result<(NodeRef, u64, u64, u32, u32, usize)> {
    let mut subtree_opts = opts.clone();
    subtree_opts.threads = opts.threads.clamp(1, if opts.background { 2 } else { 4 });
    let scan = scan_tree(dir_path, &subtree_opts)?;
    let n = scan.total_nodes;
    if n == 0 {
        return Err(io::Error::new(io::ErrorKind::NotFound, "empty subtree scan"));
    }

    let mut slab_base = vec![0usize; scan.slabs.len()];
    let mut acc = 0usize;
    for (w, slab) in scan.slabs.iter().enumerate() {
        slab_base[w] = acc;
        acc += slab.nodes.len();
    }

    let base_oid = delta.overlay_nodes.len() as u32;
    let mut mapped = vec![0u32; n];

    for (w, slab) in scan.slabs.iter().enumerate() {
        let base = slab_base[w];
        for (i, rn) in slab.nodes.iter().enumerate() {
            let dense = base + i;
            let oid = base_oid + dense as u32;
            mapped[dense] = oid;
            let s = rn.name_offset as usize;
            let e = s + rn.name_len as usize;
            let kind = rn.flags & FLAG_KIND_MASK;
            delta.overlay_nodes.push(OverlayNode {
                parent,
                name: slab.names[s..e].to_vec(),
                flags: rn.flags,
                alloc: rn.self_alloc,
                size: rn.self_size,
                subtree_files: if kind == KIND_FILE { 1 } else { 0 },
                subtree_dirs: if kind == KIND_DIR { 1 } else { 0 },
                mtime_sec: rn.mtime_sec,
                inode: rn.inode,
                dev: rn.dev,
                children: Vec::new(),
            });
        }
    }

    for (w, slab) in scan.slabs.iter().enumerate() {
        let base = slab_base[w];
        for (i, rn) in slab.nodes.iter().enumerate() {
            let child_oid = mapped[base + i];
            if rn.parent_ref == ROOT_REF {
                delta.overlay_nodes[child_oid as usize].parent = parent;
            } else {
                let (pw, pi) = unpack_ref(rn.parent_ref);
                let p_oid = mapped[slab_base[pw] + pi];
                delta.overlay_nodes[child_oid as usize].parent = NodeRef::Overlay(p_oid);
                delta.overlay_nodes[p_oid as usize]
                    .children
                    .push(NodeRef::Overlay(child_oid));
            }
        }
    }

    let grafted_root_oid = mapped[0];
    let mut order = Vec::with_capacity(n);
    order.push(grafted_root_oid);
    let mut head = 0usize;
    while head < order.len() {
        let u = order[head];
        head += 1;
        for &c in &delta.overlay_nodes[u as usize].children {
            if let NodeRef::Overlay(coid) = c {
                order.push(coid);
            }
        }
    }

    for &u in order.iter().rev() {
        let kids = delta.overlay_nodes[u as usize].children.clone();
        let kind = delta.overlay_nodes[u as usize].flags & FLAG_KIND_MASK;
        let mut ta = delta.overlay_nodes[u as usize].alloc;
        let mut ts = delta.overlay_nodes[u as usize].size;
        let mut tf = if kind == KIND_FILE { 1u32 } else { 0u32 };
        let mut td = if kind == KIND_DIR { 1u32 } else { 0u32 };
        for c in &kids {
            if let NodeRef::Overlay(coid) = *c {
                let cn = &delta.overlay_nodes[coid as usize];
                ta = ta.saturating_add(cn.alloc);
                ts = ts.saturating_add(cn.size);
                tf = tf.saturating_add(cn.subtree_files);
                td = td.saturating_add(cn.subtree_dirs);
            }
        }
        let un = &mut delta.overlay_nodes[u as usize];
        un.alloc = ta;
        un.size = ts;
        un.subtree_files = tf;
        un.subtree_dirs = td;
    }

    // Sort children of every grafted directory descending by alloc
    for &u in &order {
        let mut kids = std::mem::take(&mut delta.overlay_nodes[u as usize].children);
        if kids.len() > 1 {
            kids.sort_unstable_by(|&a, &b| {
                let (NodeRef::Overlay(oa), NodeRef::Overlay(ob)) = (a, b) else {
                    return std::cmp::Ordering::Equal;
                };
                delta.overlay_nodes[ob as usize]
                    .alloc
                    .cmp(&delta.overlay_nodes[oa as usize].alloc)
            });
        }
        delta.overlay_nodes[u as usize].children = kids;
    }

    let gr = &delta.overlay_nodes[grafted_root_oid as usize];
    Ok((
        NodeRef::Overlay(grafted_root_oid),
        gr.alloc,
        gr.size,
        gr.subtree_files,
        gr.subtree_dirs,
        n,
    ))
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
