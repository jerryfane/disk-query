use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::{Parser, Subcommand};

use sq::builder::build_and_write_index;
use sq::delta::NodeRef;
use sq::format::{format_bytes, parse_size};
use sq::index::MmapIndex;
use sq::scanner::{scan_tree, ScanOptions};
use sq::updater::compact_index;
use sq::watch::{current_journal_cursor, run_watch_daemon, update_once};

#[derive(Parser)]
#[command(
    name = "sq",
    version,
    about = "Ultra-fast full-disk file tree indexer with SQI2 zero-copy mmap queries and SQD2 delta updates"
)]
struct Cli {
    /// Path to the binary index file (.sqi)
    #[arg(short = 'i', long = "index", global = true, default_value = "~/.cache/sq/disk.sqi")]
    index: String,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Full parallel scan of a directory or disk into a compact SQI2 index
    Scan {
        /// Root directory to index (e.g. / or /Users/me or /nvme/guests)
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Stay on one filesystem (do not cross mount boundaries)
        #[arg(short = 'x', long)]
        one_file_system: bool,
        /// Worker threads (defaults to tuned OS concurrency)
        #[arg(short = 'j', long)]
        threads: Option<usize>,
        /// Exclude exact directory path(s) (repeatable)
        #[arg(long = "exclude")]
        exclude: Vec<PathBuf>,
        /// Do not skip virtual/auxiliary filesystems (/proc, /sys, /dev, /System/Volumes)
        #[arg(long)]
        no_skip_virtual: bool,
    },

    /// Fast one-shot incremental delta update (macOS FSEvents journal or Linux ZFS diff)
    Update {
        /// Root directory matching the index
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Stay on one filesystem
        #[arg(short = 'x', long)]
        one_file_system: bool,
        /// Worker threads
        #[arg(short = 'j', long)]
        threads: Option<usize>,
        /// Optional Linux ZFS dataset name (e.g. nvme/guests) for instant zfs diff updates
        #[arg(long)]
        zfs_dataset: Option<String>,
    },

    /// Compact base .sqi + sidecar .delta into a fresh pre-sorted SQI2 index
    Compact,

    /// Background incremental daemon that flushes tiny .delta overlays every --interval seconds
    Watch {
        /// Root directory to index and watch
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Flush interval in seconds (delayed batch updates, e.g. 60-300)
        #[arg(long, default_value_t = 120)]
        interval: u64,
        /// Stay on one filesystem
        #[arg(short = 'x', long)]
        one_file_system: bool,
        /// Worker threads
        #[arg(short = 'j', long)]
        threads: Option<usize>,
        /// Optional Linux ZFS dataset name for zfs diff polling
        #[arg(long)]
        zfs_dataset: Option<String>,
    },

    /// Instant largest items under a path (pre-sorted in index; parallel when --recursive)
    Top {
        /// Path inside the index (defaults to index root)
        path: Option<PathBuf>,
        /// Number of results
        #[arg(short = 'n', long, default_value_t = 25)]
        limit: usize,
        /// Sort and display apparent logical bytes instead of allocated disk blocks
        #[arg(long)]
        apparent: bool,
        /// Only show files
        #[arg(long)]
        files: bool,
        /// Only show directories
        #[arg(long)]
        dirs: bool,
        /// Search recursively across entire subtree (multi-threaded from root!)
        #[arg(short = 'r', long)]
        recursive: bool,
    },

    /// Instant formatted directory tree with sizes and percentages
    Tree {
        /// Path inside the index (defaults to index root)
        path: Option<PathBuf>,
        /// Maximum display depth
        #[arg(short = 'd', long, default_value_t = 2)]
        depth: usize,
        /// Maximum children per directory
        #[arg(short = 'n', long, default_value_t = 15)]
        limit: usize,
        /// Use apparent logical bytes instead of allocated disk usage
        #[arg(long)]
        apparent: bool,
    },

    /// Instant size & count summary for a specific path
    Stat {
        /// Path inside the index (defaults to index root)
        path: Option<PathBuf>,
    },

    /// Multi-threaded SIMD-accelerated search across all indexed names
    Find {
        /// Substring to match in filenames/dirnames
        pattern: String,
        /// Optional subtree root inside the index
        #[arg(short = 'p', long)]
        path: Option<PathBuf>,
        /// Minimum size filter (e.g. 10M, 1G)
        #[arg(long)]
        min_size: Option<String>,
        /// Maximum results
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: usize,
        /// Case-insensitive match
        #[arg(short = 'I', long)]
        ignore_case: bool,
        /// Use apparent logical bytes instead of allocated disk usage
        #[arg(long)]
        apparent: bool,
    },

    /// Show index & delta overlay metadata
    Info,

    /// Benchmark scan speed, parallel recursive top, and parallel SIMD find
    Bench {
        /// Directory to benchmark
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Stay on one filesystem
        #[arg(short = 'x', long)]
        one_file_system: bool,
        /// Worker threads
        #[arg(short = 'j', long)]
        threads: Option<usize>,
    },
}

fn expand_index_path(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(raw)
}

fn resolve_target(idx: &MmapIndex, path: Option<&Path>) -> Result<NodeRef, String> {
    match path {
        None => Ok(NodeRef::Base(0)),
        Some(p) => idx
            .lookup_path(p)
            .ok_or_else(|| format!("path not found in index: {}", p.display())),
    }
}

fn run() -> Result<(), String> {
    let cli = Cli::parse();
    let index_path = expand_index_path(&cli.index);

    match cli.command {
        Commands::Scan {
            root,
            one_file_system,
            threads,
            exclude,
            no_skip_virtual,
        } => {
            let mut opts = ScanOptions::default();
            opts.one_file_system = one_file_system;
            if let Some(t) = threads {
                opts.threads = t.max(1);
            }
            opts.exclude_paths = exclude;
            opts.skip_virtual_fs = !no_skip_virtual;

            let total_start = Instant::now();
            let cursor = current_journal_cursor();
            let scan = scan_tree(&root, &opts).map_err(|e| format!("scan failed: {e}"))?;
            let build_start = Instant::now();
            let summary = build_and_write_index(&scan, &index_path, cursor)
                .map_err(|e| format!("write index failed: {e}"))?;
            let build_ms = build_start.elapsed().as_millis();
            let total_ms = total_start.elapsed().as_millis();
            let rate = if scan.duration_ms > 0 {
                (summary.node_count as f64 / (scan.duration_ms as f64 / 1000.0)) as u64
            } else {
                summary.node_count as u64
            };

            println!(
                "Scanned {} -> {}",
                scan.root_path.display(),
                index_path.display()
            );
            println!(
                "  Nodes:    {} ({} files, {} dirs) | Read errors: {}",
                summary.node_count, summary.total_files, summary.total_dirs, scan.read_errors
            );
            println!(
                "  Size:     {} allocated | {} apparent",
                format_bytes(summary.total_alloc),
                format_bytes(summary.total_size)
            );
            println!(
                "  Timing:   walk {} ms ({} entries/sec) | build+write {} ms | total {} ms",
                scan.duration_ms, rate, build_ms, total_ms
            );
            println!(
                "  Index:    {} hot (.sqi) + {} cold (.meta) | journal cursor: {}",
                format_bytes(summary.index_bytes),
                format_bytes(summary.meta_bytes),
                cursor
            );
        }

        Commands::Update {
            root,
            one_file_system,
            threads,
            zfs_dataset,
        } => {
            let mut opts = ScanOptions::default();
            opts.one_file_system = one_file_system;
            if let Some(t) = threads {
                opts.threads = t.max(1);
            }
            update_once(&root, &index_path, &opts, zfs_dataset.as_deref())
                .map_err(|e| format!("update failed: {e}"))?;
        }

        Commands::Compact => {
            let t0 = Instant::now();
            let summary = compact_index(&index_path)
                .map_err(|e| format!("compact failed: {e}"))?;
            println!(
                "Compacted {} in {} ms -> {} nodes ({} hot .sqi + {} cold .meta, {} alloc)",
                index_path.display(),
                t0.elapsed().as_millis(),
                summary.node_count,
                format_bytes(summary.index_bytes),
                format_bytes(summary.meta_bytes),
                format_bytes(summary.total_alloc)
            );
        }

        Commands::Watch {
            root,
            interval,
            one_file_system,
            threads,
            zfs_dataset,
        } => {
            let mut opts = ScanOptions::default();
            opts.one_file_system = one_file_system;
            if let Some(t) = threads {
                opts.threads = t.max(1);
            }
            run_watch_daemon(&root, &index_path, &opts, interval, zfs_dataset.as_deref())
                .map_err(|e| format!("watch failed: {e}"))?;
        }

        Commands::Top {
            path,
            limit,
            apparent,
            files,
            dirs,
            recursive,
        } => {
            let t0 = Instant::now();
            let idx = MmapIndex::open(&index_path)
                .map_err(|e| format!("open {}: {e}", index_path.display()))?;
            let start = resolve_target(&idx, path.as_deref())?;
            let parent_v = idx.node_view(start);
            let denom = if apparent {
                parent_v.size.max(1)
            } else {
                parent_v.alloc.max(1)
            };
            let results = idx.top(start, limit, apparent, files, dirs, recursive);
            let elapsed_us = t0.elapsed().as_micros();

            println!(
                "{:>10}  {:>6}  {:>9}  {}",
                if apparent { "APPARENT" } else { "ALLOCATED" },
                "SHARE",
                "FILES",
                "PATH"
            );
            for r in results {
                let v = idx.node_view(r);
                let val = if apparent { v.size } else { v.alloc };
                let pct = (val as f64 / denom as f64) * 100.0;
                let suffix = if v.is_dir() { "/" } else { "" };
                let display = if recursive {
                    idx.full_path(r).display().to_string()
                } else {
                    idx.name_lossy(r).into_owned()
                };
                println!(
                    "{:>10}  {:5.1}%  {:>9}  {}{suffix}",
                    format_bytes(val),
                    pct,
                    v.subtree_files,
                    display
                );
            }
            eprintln!("(query served from mmap in {elapsed_us} µs)");
        }

        Commands::Tree {
            path,
            depth,
            limit,
            apparent,
        } => {
            let t0 = Instant::now();
            let idx = MmapIndex::open(&index_path)
                .map_err(|e| format!("open {}: {e}", index_path.display()))?;
            let start = resolve_target(&idx, path.as_deref())?;
            let out = idx.format_tree(start, depth, limit, apparent);
            let elapsed_us = t0.elapsed().as_micros();
            print!("{out}");
            eprintln!("(query served from mmap in {elapsed_us} µs)");
        }

        Commands::Stat { path } => {
            let t0 = Instant::now();
            let idx = MmapIndex::open(&index_path)
                .map_err(|e| format!("open {}: {e}", index_path.display()))?;
            let r = resolve_target(&idx, path.as_deref())?;
            let v = idx.node_view(r);
            let meta_mmap = idx.open_meta().ok().flatten();
            let (ino, mtime) = match r {
                NodeRef::Base(id) => meta_mmap
                    .as_ref()
                    .map(|mm| {
                        let m = idx.meta_slice(mm)[id as usize];
                        (m.inode, m.mtime_sec)
                    })
                    .unwrap_or((0, 0)),
                NodeRef::Overlay(oid) => {
                    let on = &idx.overlay().unwrap().overlay_nodes[oid as usize];
                    (on.inode, on.mtime_sec)
                }
            };
            let elapsed_us = t0.elapsed().as_micros();
            println!("Path:           {}", idx.full_path(r).display());
            println!(
                "Type:           {}",
                if v.is_dir() {
                    "directory"
                } else if v.is_file() {
                    "file"
                } else if v.is_symlink() {
                    "symlink"
                } else {
                    "other"
                }
            );
            println!("Allocated:      {} ({} B)", format_bytes(v.alloc), v.alloc);
            println!("Apparent:       {} ({} B)", format_bytes(v.size), v.size);
            println!("Subtree files:  {}", v.subtree_files);
            println!("Subtree dirs:   {}", v.subtree_dirs);
            println!("Direct entries: {}", v.child_count);
            println!("Inode / mtime:  {} / {}", ino, mtime);
            eprintln!("(query served from mmap in {elapsed_us} µs)");
        }

        Commands::Find {
            pattern,
            path,
            min_size,
            limit,
            ignore_case,
            apparent,
        } => {
            let min_bytes = match min_size {
                Some(s) => parse_size(&s)?,
                None => 0,
            };
            let t0 = Instant::now();
            let idx = MmapIndex::open(&index_path)
                .map_err(|e| format!("open {}: {e}", index_path.display()))?;
            let start = resolve_target(&idx, path.as_deref())?;
            let hits = idx.find(&pattern, start, min_bytes, limit, apparent, ignore_case);
            let elapsed_us = t0.elapsed().as_micros();
            for r in hits {
                let v = idx.node_view(r);
                let val = if apparent { v.size } else { v.alloc };
                let suffix = if v.is_dir() { "/" } else { "" };
                println!(
                    "{:>10}  {}{suffix}",
                    format_bytes(val),
                    idx.full_path(r).display()
                );
            }
            eprintln!("(search served from mmap in {elapsed_us} µs)");
        }

        Commands::Info => {
            let idx = MmapIndex::open(&index_path)
                .map_err(|e| format!("open {}: {e}", index_path.display()))?;
            let h = idx.header();
            let root = idx.node_view(NodeRef::Base(0));
            println!("Index:          {} (SQI2)", index_path.display());
            println!("Root:           {}", idx.root_path().display());
            println!(
                "Base nodes:     {} ({} dirs) | Live: {} files, {} dirs",
                h.node_count, h.dir_count, root.subtree_files, root.subtree_dirs
            );
            println!("Total alloc:    {}", format_bytes(root.alloc));
            println!("Total apparent: {}", format_bytes(root.size));
            println!("Built at unix:  {}", h.built_at_unix);
            println!("Journal cursor: {}", idx.effective_last_event_id());
            println!("Last scan ms:   {}", h.scan_duration_ms);
            if let Some(ov) = idx.overlay() {
                println!(
                    "Delta overlay:  ACTIVE ({} patched dirs, {} overlay nodes, {} tombstones)",
                    ov.dir_patches.len(),
                    ov.overlay_nodes.len(),
                    ov.tombstoned_base.len()
                );
            } else {
                println!("Delta overlay:  none (clean)");
            }
        }

        Commands::Bench {
            root,
            one_file_system,
            threads,
        } => {
            let mut opts = ScanOptions::default();
            opts.one_file_system = one_file_system;
            if let Some(t) = threads {
                opts.threads = t.max(1);
            }
            let tmp = std::env::temp_dir().join(format!("sq-bench-{}.sqi", std::process::id()));
            let t0 = Instant::now();
            let cursor = current_journal_cursor();
            let scan = scan_tree(&root, &opts).map_err(|e| format!("scan failed: {e}"))?;
            let t_build = Instant::now();
            let summary = build_and_write_index(&scan, &tmp, cursor)
                .map_err(|e| format!("build failed: {e}"))?;
            let build_ms = t_build.elapsed().as_millis();
            let total_ms = t0.elapsed().as_millis();

            let q0 = Instant::now();
            let idx = MmapIndex::open(&tmp).map_err(|e| format!("open failed: {e}"))?;
            let _top = idx.top(NodeRef::Base(0), 20, false, false, false, false);
            let top_us = q0.elapsed().as_micros();

            let r0 = Instant::now();
            let _rec = idx.top(NodeRef::Base(0), 20, false, true, false, true);
            let rec_us = r0.elapsed().as_micros();

            let f0 = Instant::now();
            let _hits = idx.find(".rs", NodeRef::Base(0), 0, 20, false, false);
            let find_us = f0.elapsed().as_micros();

            let _ = std::fs::remove_file(&tmp);
            let _ = std::fs::remove_file(sq::format::meta_path_for(&tmp));
            let _ = std::fs::remove_file(sq::format::delta_path_for(&tmp));

            let rate = if scan.duration_ms > 0 {
                (summary.node_count as f64 / (scan.duration_ms as f64 / 1000.0)) as u64
            } else {
                summary.node_count as u64
            };
            println!("Benchmark on {} ({} threads):", scan.root_path.display(), opts.threads);
            println!(
                "  Nodes:           {} ({} files, {} dirs)",
                summary.node_count, summary.total_files, summary.total_dirs
            );
            println!(
                "  Total size:      {} alloc | {} apparent",
                format_bytes(summary.total_alloc),
                format_bytes(summary.total_size)
            );
            println!("  Walk time:       {} ms ({} entries/sec)", scan.duration_ms, rate);
            println!(
                "  Build + write:   {} ms ({} hot .sqi + {} cold .meta)",
                build_ms,
                format_bytes(summary.index_bytes),
                format_bytes(summary.meta_bytes)
            );
            println!("  Total E2E:       {} ms", total_ms);
            println!("  mmap + top 20:   {} µs", top_us);
            println!("  parallel top -r: {} µs", rec_us);
            println!("  parallel find:   {} µs", find_us);
        }
    }

    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
