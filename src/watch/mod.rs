use std::io;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::sync::atomic::Ordering;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::builder::build_and_write_index;
use crate::format::format_bytes;
use crate::index::MmapIndex;
use crate::platform::canonicalize_clean;
use crate::scanner::{scan_tree, ScanOptions};
use crate::updater::{
    apply_delta_update, apply_delta_update_with_mode, run_delta_subprocess, run_scan_subprocess,
    DirtyEvent, UpdateStats,
};

#[cfg(target_os = "macos")]
pub mod macos_fsevents;
#[cfg(target_os = "linux")]
pub mod linux_watch;
#[cfg(windows)]
pub mod windows_watch;

/// Run a daemon delta flush inside a short-lived child `dq _apply-events` process so the OS
/// immediately reclaims 100% of mmap, heap, and macOS xzone `Malloc Large (empty)` pages
/// after every flush and auto-compaction. Falls back to in-process only if spawning fails.
fn apply_watch_batch(
    index_path: &Path,
    batch: &[DirtyEvent],
    opts: &ScanOptions,
    new_event_id: u64,
) -> io::Result<UpdateStats> {
    match run_delta_subprocess(index_path, batch, opts, new_event_id) {
        Ok(stats) => Ok(stats),
        Err(_) => {
            let stats = apply_delta_update_with_mode(index_path, batch, opts, new_event_id, true)?;
            reclaim_allocator_memory();
            Ok(stats)
        }
    }
}

/// Ask the platform allocator to return freed pages back to the OS immediately.
/// On macOS, libmalloc otherwise caches freed Malloc Large/Small regions resident
/// for the lifetime of a long-running daemon.
fn reclaim_allocator_memory() {
    #[cfg(target_os = "macos")]
    unsafe {
        extern "C" {
            fn malloc_zone_pressure_relief(
                zone: *mut libc::c_void,
                goal: libc::size_t,
            ) -> libc::size_t;
        }
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        extern "C" {
            fn malloc_trim(pad: libc::size_t) -> libc::c_int;
        }
        malloc_trim(0);
    }
}

/// Capture the current platform journal cursor *before* running a full scan so that
/// zero filesystem mutations are lost between scan start and the next incremental update.
pub fn current_journal_cursor() -> u64 {
    #[cfg(target_os = "macos")]
    {
        macos_fsevents::current_event_id()
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

/// Same as `current_journal_cursor()`, plus NTFS USN Change Journal cursor on Windows.
pub fn current_journal_cursor_for(root: &Path) -> u64 {
    #[cfg(target_os = "macos")]
    {
        let _ = root;
        macos_fsevents::current_event_id()
    }
    #[cfg(windows)]
    {
        windows_watch::current_usn_cursor(root)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = root;
        0
    }
}

/// One-shot incremental update of an existing `.dqi` index using the immutable-base +
/// lightweight `.delta` sidecar overlay (takes milliseconds & writes only KB even on 26M+ files!).
pub fn update_once(
    root: &Path,
    index_path: &Path,
    opts: &ScanOptions,
    zfs_dataset: Option<&str>,
) -> io::Result<()> {
    let canonical_root = canonicalize_clean(root);
    if !index_path.exists() {
        eprintln!(
            "No existing index at {}; performing initial full scan...",
            index_path.display()
        );
        let cursor = current_journal_cursor_for(&canonical_root);
        let scan = scan_tree(&canonical_root, opts)?;
        let summary = build_and_write_index(&scan, index_path, cursor)?;
        eprintln!(
            "Initial scan complete: {} nodes ({} alloc, {} apparent) in {} ms",
            summary.node_count,
            format_bytes(summary.total_alloc),
            format_bytes(summary.total_size),
            scan.duration_ms
        );
        return Ok(());
    }

    let idx = MmapIndex::open_without_fmask(index_path)?;
    let prev_event_id = idx.effective_last_event_id();
    drop(idx);

    #[cfg(target_os = "macos")]
    {
        let _ = zfs_dataset;
        if prev_event_id != 0 {
            let t0 = Instant::now();
            let (events, new_event_id) =
                macos_fsevents::replay_since(&canonical_root, prev_event_id)?;
            if events.is_empty() {
                eprintln!(
                    "Index already up to date (FSEvents cursor {} -> {} in {} ms, 0 dirty dirs)",
                    prev_event_id,
                    new_event_id,
                    t0.elapsed().as_millis()
                );
                return Ok(());
            }
            let stats = apply_delta_update(index_path, &events, opts, new_event_id)?;
            eprintln!(
                "Delta FSEvents update complete in {} ms: {} dirty dirs ({} subtrees), +{} -{} ~{} entries | delta {} -> {} alloc{}",
                t0.elapsed().as_millis(),
                stats.dirty_dirs_processed,
                stats.subtrees_rescanned,
                stats.entries_added,
                stats.entries_removed,
                stats.entries_modified,
                format_bytes(stats.delta_bytes),
                format_bytes(stats.root_alloc),
                if stats.compacted { " [auto-compacted]" } else { "" }
            );
            return Ok(());
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(ds) = zfs_dataset {
            let t0 = Instant::now();
            if let Some(events) = linux_watch::zfs_diff_dirty_dirs(ds)? {
                if events.is_empty() {
                    eprintln!(
                        "Index already up to date via zfs diff ({} ms, 0 dirty dirs)",
                        t0.elapsed().as_millis()
                    );
                    return Ok(());
                }
                let next_gen = prev_event_id.wrapping_add(1);
                let stats = apply_delta_update(index_path, &events, opts, next_gen)?;
                eprintln!(
                    "Delta ZFS diff update complete in {} ms: {} dirty dirs, +{} -{} ~{} | delta {} -> {} alloc{}",
                    t0.elapsed().as_millis(),
                    stats.dirty_dirs_processed,
                    stats.entries_added,
                    stats.entries_removed,
                    stats.entries_modified,
                    format_bytes(stats.delta_bytes),
                    format_bytes(stats.root_alloc),
                    if stats.compacted { " [auto-compacted]" } else { "" }
                );
                return Ok(());
            }
        }
    }

    #[cfg(windows)]
    {
        let _ = zfs_dataset;
        if prev_event_id != 0 {
            let t0 = Instant::now();
            if let Some((events, new_usn)) =
                windows_watch::replay_usn_since(&canonical_root, prev_event_id)?
            {
                if events.is_empty() {
                    eprintln!(
                        "Index already up to date (NTFS USN cursor {} -> {} in {} ms, 0 dirty dirs)",
                        prev_event_id,
                        new_usn,
                        t0.elapsed().as_millis()
                    );
                    return Ok(());
                }
                let stats = apply_delta_update(index_path, &events, opts, new_usn)?;
                eprintln!(
                    "Delta NTFS USN update complete in {} ms: {} dirty dirs, +{} -{} ~{} | delta {} -> {} alloc{}",
                    t0.elapsed().as_millis(),
                    stats.dirty_dirs_processed,
                    stats.entries_added,
                    stats.entries_removed,
                    stats.entries_modified,
                    format_bytes(stats.delta_bytes),
                    format_bytes(stats.root_alloc),
                    if stats.compacted { " [auto-compacted]" } else { "" }
                );
                return Ok(());
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    let _ = zfs_dataset;

    // Fallback: fast parallel full rescan
    let cursor = current_journal_cursor_for(&canonical_root);
    let scan = scan_tree(&canonical_root, opts)?;
    let summary = build_and_write_index(&scan, index_path, cursor)?;
    eprintln!(
        "Full refresh complete in {} ms: {} nodes ({} alloc, {} apparent)",
        scan.duration_ms,
        summary.node_count,
        format_bytes(summary.total_alloc),
        format_bytes(summary.total_size),
    );
    Ok(())
}

/// Long-running watcher daemon that batches filesystem change events and flushes
/// tiny `.delta` overlays every `flush_interval_secs` (e.g. 60–180s), auto-compacting
/// only when needed.
pub fn run_watch_daemon(
    root: &Path,
    index_path: &Path,
    opts: &ScanOptions,
    flush_interval_secs: u64,
    zfs_dataset: Option<&str>,
) -> io::Result<()> {
    let canonical_root = canonicalize_clean(root);
    let flush_interval = Duration::from_secs(flush_interval_secs.max(1));

    if !index_path.exists() {
        let t0 = Instant::now();
        if run_scan_subprocess(index_path, &canonical_root, opts).is_ok() {
            if let Ok(fresh) = MmapIndex::open_without_fmask(index_path) {
                let root_v = fresh.node_view(crate::delta::NodeRef::Base(0));
                eprintln!(
                    "[dq watch] Initial scan (isolated): {} nodes ({} alloc) in {} ms",
                    fresh.header().node_count,
                    format_bytes(root_v.alloc),
                    t0.elapsed().as_millis()
                );
            }
        } else {
            let cursor = current_journal_cursor();
            let scan = scan_tree(&canonical_root, opts)?;
            let summary = build_and_write_index(&scan, index_path, cursor)?;
            eprintln!(
                "[dq watch] Initial scan: {} nodes ({} alloc) in {} ms",
                summary.node_count,
                format_bytes(summary.total_alloc),
                scan.duration_ms
            );
            drop(scan);
            reclaim_allocator_memory();
        }
    }

    let idx = MmapIndex::open_without_fmask(index_path)?;
    let initial_cursor = idx.effective_last_event_id();
    drop(idx);
    reclaim_allocator_memory();

    let pending: Arc<Mutex<Vec<DirtyEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    // Share this single daemon + kernel FS event stream with any configured `dq sync` pairs
    // whose local directory is covered by `canonical_root` (zero extra LaunchAgents/watchers!).
    let sync_sup = crate::sync::SyncSupervisor::start(
        canonical_root.clone(),
        Arc::clone(&pending),
        Arc::clone(&stop),
    );

    #[cfg(target_os = "macos")]
    {
        let _ = zfs_dataset;
        eprintln!(
            "[dq watch] Starting macOS FSEvents delta daemon on {} (flush every {}s, cursor={})",
            canonical_root.display(),
            flush_interval.as_secs(),
            initial_cursor
        );
        let latest_id = Arc::new(std::sync::atomic::AtomicU64::new(initial_cursor));
        let _stream = macos_fsevents::start_live_stream(
            &canonical_root,
            initial_cursor,
            Arc::clone(&pending),
            Arc::clone(&latest_id),
        )?;

        let mut index_batch: Vec<DirtyEvent> = Vec::new();
        let mut last_flush = Instant::now();
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            let fresh = {
                let mut guard = pending.lock().unwrap();
                std::mem::take(&mut *guard)
            };
            if !fresh.is_empty() {
                sync_sup.notify_dirty_events(&fresh);
                index_batch.extend(fresh);
            }
            if last_flush.elapsed() < flush_interval {
                continue;
            }
            last_flush = Instant::now();
            if index_batch.is_empty() {
                continue;
            }
            let batch = std::mem::take(&mut index_batch);
            let t0 = Instant::now();
            let cur_id = latest_id
                .load(Ordering::Acquire)
                .max(macos_fsevents::current_event_id());
            let stats = apply_watch_batch(index_path, &batch, opts, cur_id)?;
            drop(batch);
            reclaim_allocator_memory();
            eprintln!(
                "[dq watch] Delta flush in {} ms: {} dirty dirs, +{} -{} ~{} | delta {} -> {} alloc{}",
                t0.elapsed().as_millis(),
                stats.dirty_dirs_processed,
                stats.entries_added,
                stats.entries_removed,
                stats.entries_modified,
                format_bytes(stats.delta_bytes),
                format_bytes(stats.root_alloc),
                if stats.compacted { " [auto-compacted]" } else { "" }
            );
        }
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(ds) = zfs_dataset {
            eprintln!(
                "[dq watch] Starting Linux ZFS diff delta watcher on dataset '{}' every {}s",
                ds,
                flush_interval.as_secs()
            );
            let mut gen = initial_cursor;
            loop {
                std::thread::sleep(flush_interval);
                let t0 = Instant::now();
                if let Some(events) = linux_watch::zfs_diff_dirty_dirs(ds)? {
                    if !events.is_empty() {
                        gen = gen.wrapping_add(1);
                        let stats = apply_watch_batch(index_path, &events, opts, gen)?;
                        drop(events);
                        reclaim_allocator_memory();
                        eprintln!(
                            "[dq watch] ZFS delta flush in {} ms: {} dirty dirs, +{} -{} ~{} | delta {} -> {} alloc{}",
                            t0.elapsed().as_millis(),
                            stats.dirty_dirs_processed,
                            stats.entries_added,
                            stats.entries_removed,
                            stats.entries_modified,
                            format_bytes(stats.delta_bytes),
                            format_bytes(stats.root_alloc),
                            if stats.compacted { " [auto-compacted]" } else { "" }
                        );
                    }
                }
            }
        }

        if let Ok(_watcher_handle) = linux_watch::try_start_fanotify(
            &canonical_root,
            Arc::clone(&pending),
            Arc::clone(&stop),
        ) {
            eprintln!(
                "[dq watch] Starting Linux fanotify delta daemon on {} (flush every {}s)",
                canonical_root.display(),
                flush_interval.as_secs()
            );
            let mut gen = initial_cursor;
            let mut index_batch: Vec<DirtyEvent> = Vec::new();
            let mut last_flush = Instant::now();
            loop {
                std::thread::sleep(Duration::from_millis(250));
                let fresh = {
                    let mut guard = pending.lock().unwrap();
                    std::mem::take(&mut *guard)
                };
                if !fresh.is_empty() {
                    sync_sup.notify_dirty_events(&fresh);
                    index_batch.extend(fresh);
                }
                if last_flush.elapsed() < flush_interval {
                    continue;
                }
                last_flush = Instant::now();
                if index_batch.is_empty() {
                    continue;
                }
                let batch = std::mem::take(&mut index_batch);
                let t0 = Instant::now();
                gen = gen.wrapping_add(1);
                let stats = apply_watch_batch(index_path, &batch, opts, gen)?;
                drop(batch);
                reclaim_allocator_memory();
                eprintln!(
                    "[dq watch] fanotify delta flush in {} ms: {} dirty dirs, +{} -{} ~{} | delta {} -> {} alloc{}",
                    t0.elapsed().as_millis(),
                    stats.dirty_dirs_processed,
                    stats.entries_added,
                    stats.entries_removed,
                    stats.entries_modified,
                    format_bytes(stats.delta_bytes),
                    format_bytes(stats.root_alloc),
                    if stats.compacted { " [auto-compacted]" } else { "" }
                );
            }
        }

        eprintln!(
            "[dq watch] fanotify unavailable (needs CAP_SYS_ADMIN); falling back to periodic parallel refresh every {}s",
            flush_interval.as_secs()
        );
        let mut gen = initial_cursor;
        loop {
            std::thread::sleep(flush_interval);
            let t0 = Instant::now();
            if run_scan_subprocess(index_path, &canonical_root, opts).is_ok() {
                if let Ok(fresh) = MmapIndex::open_without_fmask(index_path) {
                    let root_v = fresh.node_view(crate::delta::NodeRef::Base(0));
                    eprintln!(
                        "[dq watch] Periodic refresh (isolated): {} nodes ({} alloc) in {} ms",
                        fresh.header().node_count,
                        format_bytes(root_v.alloc),
                        t0.elapsed().as_millis()
                    );
                }
            } else {
                let scan = scan_tree(&canonical_root, opts)?;
                gen = gen.wrapping_add(1);
                let summary = build_and_write_index(&scan, index_path, gen)?;
                eprintln!(
                    "[dq watch] Periodic refresh: {} nodes ({} alloc) in {} ms",
                    summary.node_count,
                    format_bytes(summary.total_alloc),
                    scan.duration_ms
                );
                drop(scan);
                reclaim_allocator_memory();
            }
        }
    }

    #[cfg(windows)]
    {
        let _ = zfs_dataset;
        let _watcher = windows_watch::start_live_watcher(
            &canonical_root,
            Arc::clone(&pending),
            Arc::clone(&stop),
        )?;
        eprintln!(
            "[dq watch] Starting Windows ReadDirectoryChangesW delta daemon on {} (flush every {}s, usn={})",
            canonical_root.display(),
            flush_interval.as_secs(),
            initial_cursor
        );
        let mut cursor = initial_cursor;
        loop {
            std::thread::sleep(flush_interval);
            let batch = {
                let mut guard = pending.lock().unwrap();
                std::mem::take(&mut *guard)
            };
            if batch.is_empty() {
                continue;
            }
            let t0 = Instant::now();
            let usn_now = windows_watch::current_usn_cursor(&canonical_root);
            if usn_now > cursor {
                cursor = usn_now;
            } else {
                cursor = cursor.wrapping_add(1);
            }
            let stats = apply_watch_batch(index_path, &batch, opts, cursor)?;
            drop(batch);
            reclaim_allocator_memory();
            eprintln!(
                "[dq watch] Delta flush in {} ms: {} dirty dirs, +{} -{} ~{} | delta {} -> {} alloc{}",
                t0.elapsed().as_millis(),
                stats.dirty_dirs_processed,
                stats.entries_added,
                stats.entries_removed,
                stats.entries_modified,
                format_bytes(stats.delta_bytes),
                format_bytes(stats.root_alloc),
                if stats.compacted { " [auto-compacted]" } else { "" }
            );
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (pending, stop, initial_cursor, zfs_dataset);
        loop {
            std::thread::sleep(flush_interval);
            let scan = scan_tree(&canonical_root, opts)?;
            let _ = build_and_write_index(&scan, index_path, 0)?;
            drop(scan);
            reclaim_allocator_memory();
        }
    }
}
