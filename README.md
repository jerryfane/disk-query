# sq

Fast full-disk & Git file tree indexer with zero-copy `mmap` queries, bitmask fuzzy search, compact block-trigram content grep, snapshot growth diffs, and incremental delta updates.

## Features

- **OS-native parallel scanners**
  - **macOS (APFS):** `getattrlistbulk(2)` + `openat(parent_fd)` DFS + `ATTR_DIR_ENTRYCOUNT` (skips empty dirs and redundant EOF syscalls) + Apple Silicon QoS.
  - **Linux (ZFS / ext4 / XFS / Btrfs):** `getdents64(2)` + `statx(AT_STATX_DONT_SYNC)` + `d_ino` sorting + zero-`statx` dir/symlink traversal (`fstat` on open fds) + OpenZFS `st_size` empty-dir/EOF-skip (opt-in `io_uring` via `SQ_IO_URING=1`).
  - **Strict private-folder skip list ON by default:** excludes `.ssh`, `.gnupg`, `.aws`, `.kube`, `Keychains`, `1Password`, `Bitwarden`, `Messages`, `Mail`, `Cookies`, etc. *before* `openat()` so sensitive names never enter the index (plus auto-loads `~/.config/sq/ignore`; opt out with `--include-private`).
  - **Git-aware fast mode (`sq scan --git`):** zero-copy `.git/index` v2/v3/v4 `mmap` parser (`--tracked-only` indexes 50k+ files in milliseconds with zero dir walks) + nested `.gitignore`-pruned untracked discovery.
- **Compact `SQI2` zero-copy `mmap` index**
  - `32 B` hot `NodeRecord` (2/cache line), `16 B` `DirRecord`, cold `.meta` sidecar, `8 B/node` `.fmask` 64-bit char-presence bitmask sidecar, and `SQD2` per-directory `.delta` overlays (`FSEvents` / `zfs diff` / `fanotify`).
- **Instant search, Git status, and server-ops analytics (`--json` supported)**
  - `sq fuzzy`: 64-bit bitmask prefilter + boundary-aware fuzzy scorer + top-K heap (0-typo fast path with automatic 1-typo fallback).
  - `sq find`: multi-threaded SIMD `memchr::memmem` substring search over flat NUL-delimited names.
  - `sq grep-index` / `sq grep`: 16-file BFS-block inverted trigram index (`SQT2`, **~4.6% of raw source size**) with SIMD verification.
  - `sq git-status`: parallel `.git/index` mmap + OS-native bulk stat + pure-Rust SHA-1 verification (no `libgit2`).
  - `sq diff`: instant snapshot growth/shrink diff (auto-rotates previous scan to `<index>.prev`).
  - `sq stale`: bottom-up `max_mtime` rollup to spot biggest untouched cache folders (`--days 7 --json`).
  - `sq reclaim`: exact hardlink-aware space freed if a folder were deleted (excludes inodes shared outside the target).

## Install

```bash
cargo install --path .
```

Or build locally:

```bash
cargo build --release   # binary at ./target/release/sq
```

## Usage

```bash
# Full disk or directory scan (default index: ~/.cache/sq/disk.sqi; auto-rotates previous to .prev)
sq scan /
sq scan ~/Projects --git --tracked-only   # instant .git/index mmap scan

# Disk usage & server-ops analytics (all support --json)
sq top ~ -n 20
sq tree ~ --depth 2 --limit 10
sq diff --min-delta 100M --json           # what grew/shrank since last scan
sq stale --days 7 --min-size 100M --json  # biggest untouched folders
sq reclaim ~/caches/model --json          # true unique space freed

# File search, fuzzy search, Git status, and trigram content grep
sq find ".gguf" --min-size 100M
sq fuzzy "engine/main.rs" --files -n 20
sq git-status ~/Projects/repo --json
sq grep-index && sq grep "BlockHeader" -n 50 --json

# Incremental updates & compaction (macOS FSEvents or Linux ZFS)
sq update /
sq update /data --zfs-dataset tank/data
sq watch / --interval 120
sq compact
```

Use `-i <path>` to target a specific `.sqi` file, `-x` (`--one-file-system`) to stay on one mount, and `-j <N>` to pin worker threads.

---

## Benchmarks (Matched Cores)

### 1. Full-Tree Disk Scan — macOS APFS (1.23M nodes, 165 GiB, all tools pinned to **12 threads**)

| Tool | Time (`12` threads) | Output | Follow-up `top` / `find` |
|---|---:|---|---:|
| **`sq -j 12`** | **`3.19s–5.18s` walk / `3.45s–6.06s` total** | **Persistent `.sqi` + `.meta` + `.fmask` mmap index** | **`~40 µs` `top` / `1.1 ms` `find`** |
| `dua -t 12` (v3.1.0) | `5.95s` | Top-level aggregate only | re-walk |
| `dumac` (`RAYON_NUM_THREADS=12`) | `7.54s` | Single total size only | re-walk |
| `diskus -j 12` (v0.9.0) | `20.72s` | Single total size only | re-walk |
| `dust -T 12` (v1.2.8) | `30.46s` | Printed tree only | re-walk |
| `gdu` (`GOMAXPROCS=12`, v5.39.0) | `43.54s` | In-memory tree only | re-walk |
| `ncdu` v2.9.2 (Zig, 1 thread) | `42.82s` | JSON dump (`87 MiB`) | re-parse JSON |
| `/usr/bin/du -sk` (1 thread) | `50.89s` | Single total size | re-walk |

### 2. Full-Tree Disk Scan — Linux NVMe ZFS (8.70M nodes, 537 GiB, all tools pinned to **16 threads**)

| Tool | Time (`16` threads) | Output | Follow-up `top` / `find` / `fuzzy` |
|---|---:|---|---:|
| **`sq -j 16`** | **`9.82s` walk (`889k/s`) / `13.06s` total** | **Persistent `.sqi` + `.meta` + `.fmask` (`681 MiB`)** | **`60 µs` `top` / `19.9 ms` `find` / `30.9 ms` `fuzzy`** |
| `gdu` (`GOMAXPROCS=16`, v5.39.0) | `21.15s` | In-memory tree only | re-walk |
| `diskus -j 16` (v0.9.0) | `24.10s` | Single total size only | re-walk |
| `dua -t 16` (v3.1.0) | `34.86s` | Top-level aggregate only | re-walk |
| `dust -t 16` (v1.2.8) | `189.99s` | Printed tree only | re-walk |
| `GNU du -skx` (1 thread) | `225.40s` | Single total size | re-walk |

### 3. File Search & Fuzzy Search — macOS APFS (1.23M nodes, **12 threads**)

| Query | `sq find` (SIMD substr) | **`sq fuzzy`** (`.fmask` bitmask) | `fff` (`neo_frizbee` fuzzy, 1.07M files) |
|---|---:|---:|---:|
| `Cargo.toml` | `1.07 ms` | **`2.93 ms`** (`0.36 ms` on 58k git index) | `13.62 ms` (**`4.6×` slower**) |
| `main.rs` | `1.09 ms` | **`2.67 ms`** (`0.52 ms` on 58k git index) | `77.54 ms` (**`29.1×` slower**) |
| `config` | `1.42 ms` | **`3.67 ms`** (`0.38 ms` on 58k git index) | `53.44 ms` (**`14.6×` slower**) |

*(In-process mmap timings; `fff` exact-parity full scan on the same 1.07M-file tree took `5.63s` with its Zig `zlob` walker vs `sq` `4.99s` walk / `5.24s` total.)*

### 4. Git Indexing, `git-status`, Trigram `grep`, and Ops Analytics — macOS (**12 threads**)

| Operation | **`sq` (`-j 12`)** | Baseline (`12` threads where applicable) | Notes |
|---|---:|---:|---|
| Git repo indexing (`Ethereum`, 58k tracked nodes) | **`9–31 ms`** (`--git --tracked-only`) | `fff` (`ripgrep`): `543 ms` / `fd -j 12`: `193 ms` | Zero-walk `.git/index` mmap |
| `git status` (`erigon`, 8,479 tracked files) | **`10–62 ms`** (`26–84 ms` CLI) | `git status --porcelain`: `35–183 ms` | Exact `M=0 D=0 ?=0` parity |
| Content grep (`BlockHeader`, 46k files / `447 MiB`) | **`4.15 ms`** (`24 ms` CLI) | `rg -j 12`: `1,228–4,582 ms` | `.trigram` = **`20.47 MiB` (`4.58%` of source)** |
| Content grep (`ExecutionPayload`) | **`3.17 ms`** (`23 ms` CLI) | `rg -j 12`: `1,001–3,593 ms` | `~300×` faster via block postings |
| Content grep (absent symbol, 0 hits) | **`0.17 ms`** (`20 ms` CLI) | `rg -j 12`: `992–2,149 ms` | `0` candidate files opened |
| Snapshot `sq diff --json` (`1.23M` / `8.70M` nodes) | **`20.5 ms` / `378 ms`** | full re-scan (`3.5–13s`) | Instant growth/shrink diff |
| `sq stale --days 7 --json` (`1.23M` / `8.70M` nodes) | **`7.1 ms` / `140.5 ms`** | full `find -mtime` walk | Non-overlapping stale roots |
| `sq reclaim reth --json` (`1.23M` nodes) | **`5.1 ms`** | manual inode dedup | Exact unique space freed |
