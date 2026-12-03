# sq

Fast full-disk file tree indexer and disk-usage explorer with zero-copy `mmap` queries and incremental delta updates.

## Features

- **OS-native parallel scanners**
  - **macOS (APFS):** `getattrlistbulk(2)` + `openat(parent_fd)` DFS + `ATTR_DIR_ENTRYCOUNT` (skips empty dirs and redundant EOF syscalls) + Apple Silicon P-core QoS.
  - **Linux (ZFS / ext4 / XFS / Btrfs):** `getdents64(2)` + `statx(AT_STATX_DONT_SYNC)` + `d_ino` sorting + zero-`statx` directory/symlink traversal (`fstat` on open dir fds) + OpenZFS `st_size` empty-dir/EOF-skip (opt-in `io_uring` batching via `SQ_IO_URING=1`).
  - Hardlink deduplication (`nlink > 1` only) and demand-driven work stealing.
- **Compact `SQI2` index (`mmap`)**
  - `32 B` hot `NodeRecord` (2 per cache line), `16 B` `DirRecord` (dirs only), cold metadata (`mtime`, `inode`, `dev`) split into a `.meta` sidecar.
  - Pre-sorted child ranges for microsecond `top`/`tree`, plus multi-threaded SIMD (`memchr::memmem`) `find`.
- **Incremental `SQD2` delta patches (`.delta`)**
  - Base `.sqi` stays immutable between compactions; `sq update` / `sq watch` replay macOS **FSEvents** or Linux **ZFS `zfs diff` / `fanotify`** and write per-directory `+added / -removed` patches merged transparently at query time.

## Install

```bash
cargo install --path .
```

Or build a release binary:

```bash
cargo build --release
# binary at ./target/release/sq
```

## Usage

```bash
# Scan a directory or full disk (default index: ~/.cache/sq/disk.sqi)
sq scan /

# Instant zero-copy mmap queries
sq top ~ -n 20                     # largest immediate children (~35 µs)
sq tree ~ --depth 2 --limit 10     # formatted size tree
sq top --recursive --files -n 20   # largest files anywhere (parallel)
sq find ".gguf" --min-size 100M    # SIMD substring search (parallel)
sq stat ~/Projects
sq info

# Incremental delta updates (macOS FSEvents or Linux ZFS)
sq update /
sq update /data --zfs-dataset tank/data

# Background watcher (flushes .delta every 2 min) and on-demand compaction
sq watch / --interval 120
sq compact

# Built-in benchmark
sq bench ~/Projects
```

Use `-i <path>` / `--index <path>` to target a specific `.sqi` file, `-x` (`--one-file-system`) to stay on one mount, and `-j <N>` to set worker threads.
