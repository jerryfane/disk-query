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

## Benchmarks

### macOS APFS (1.23M nodes, 165 GiB, Apple Silicon, warm cache)

| Tool | Time | Output | Follow-up `top` / `find` |
|---|---:|---|---:|
| **`sq`** | **`3.16s` walk / `4.48s` total** | **Persistent `.sqi` + `.meta` mmap index (`105 MiB`)** | **`~40 µs` mmap (`~30 ms` CLI)** |
| `dumac` (`getattrlistbulk`) | `4.97s` | Single total size only | re-walk (`4.97s`) |
| `dua` v3.1.0 | `7.25s` | Top-level aggregate only | re-walk (`7.25s`) |
| `diskus` v0.9.0 | `9.11s` | Single total size only | re-walk (`9.11s`) |
| `dust` v1.2.8 | `9.46s` | Printed tree only | re-walk (`9.46s`) |
| `gdu` v5.39.0 | `12.60s` (`14.05s` mem) | JSON dump (`107 MiB`) / in-memory | re-parse / re-walk |
| `erdtree` v3.1.2 (`-. -i`) | `21.35s` | Printed tree | re-walk (`21.35s`) |
| `ncdu` v2.9.2 (Zig) | `42.82s` | JSON dump (`87 MiB`) | re-parse JSON |
| `/usr/bin/du -sk` | `50.89s` | Single total size | re-walk (`50.89s`) |

*(For reference, `fd -HI` — filenames only, zero `stat`/size calls — took `2.35s` on the same tree.)*

### Linux NVMe ZFS (8.70M nodes, 537 GiB, 16-CPU cgroup, warm cache)

| Tool | Time | Output | Follow-up `top` / `find` |
|---|---:|---|---:|
| **`sq`** | **`8.99s` walk / `11.75s` total** (`968k/s` warm; `24.5s` cooler ARC) | **Persistent `.sqi` + `.meta` mmap index (`681 MiB`)** | **`38 µs` `top` / `9.2 ms` `find`** |
| `gdu` v5.39.0 | `21.15s` | In-memory tree only | re-walk (`21.15s`) |
| `diskus` v0.9.0 (`-j 32`) | `26.53s` | Single total size only | re-walk (`26.53s`) |
| `dua` v3.1.0 (`-t 16`) | `31.81s` | Top-level aggregate only | re-walk (`31.81s`) |
| `dust` v1.2.8 (`-t 16`) | `189.99s` | Printed tree only | re-walk (`190s`) |
| `GNU du -skx` | `225.40s` | Single total size | re-walk (`225s`) |

