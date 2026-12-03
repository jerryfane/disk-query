# Disk Query (`dq`)

Fast full-disk & Git file tree indexer with instant queries, fuzzy search, content grep, snapshot growth diffs, and live incremental updates.

## Features

- **Fast full-disk & Git scanning**
  - Scans millions of files across macOS and Linux in seconds with a live progress display and saves a persistent index so follow-up queries run in milliseconds.
  - **Smart non-overlapping indexes:** scanning a subfolder inside an already-indexed tree surgically refreshes just that folder in place (never overwriting your full-disk scan); scanning a broader parent cleanly replaces narrower indexes; external drives and `--git` repo scans stay isolated, and queries automatically pick the right index.
  - **Git-aware mode (`dq scan --git`):** indexes repositories directly from Git metadata while respecting `.gitignore` rules (including nested `.gitignore` files), with `--tracked-only` for millisecond repo snapshots.
  - **Private folders excluded by default:** skips sensitive directories (`.ssh`, `.gnupg`, `.aws`, `.kube`, `Keychains`, `1Password`, `Bitwarden`, `Messages`, `Mail`, `Cookies`, etc.) before entering them so private filenames never enter the index, and automatically loads `~/.config/dq/ignore` (opt out with `--include-private`).
- **Instant search & Git status**
  - **Fuzzy file search (`dq fuzzy`):** typo-tolerant, path-aware fuzzy matching across millions of files in milliseconds.
  - **Substring search (`dq find`):** fast filename filtering with size thresholds and file/directory filters.
  - **Indexed content grep (`dq grep-index` / `dq grep`):** compact content index (~4–5% of source size) for millisecond codebase search.
  - **Fast Git status (`dq git-status`):** parallel modified, deleted, and untracked file detection for large repositories.
- **Disk usage & server-ops analytics** (all support `--json` for scripts & monitoring)
  - **Top space hogs & trees (`dq top` / `dq tree`):** instant breakdown of largest files and folders at any path.
  - **Growth & shrink diffs (`dq diff`, `dq diff --since 24h`, `dq diff --since 7d`):** pinpoint which folders grew or shrank since the last scan or over rolling history snapshots (`dq history`).
  - **Recent writes (`dq recent --since 24h` / `7d`):** find folders with the most newly written data even without prior snapshots.
  - **Stale cache detection (`dq stale --days 7`):** surface the largest untouched folders without duplicate nested-folder noise.
  - **True reclaimable space (`dq reclaim`):** calculates how much disk space deleting a folder will actually free — accounting for hardlinks shared outside the folder, APFS CoW clones, Btrfs/XFS reflinks, and active ZFS snapshots.
- **Always-live incremental updates (`dq service` / `dq watch` / `dq update` / `dq compact`)**
  - Install a lightweight background service (`dq service install ~`) on macOS (`launchd`) or Linux (`systemd`) to keep your index continuously live via native filesystem change tracking with automatic rolling history snapshots.

## Install

```bash
cargo install --path .
```

Or build locally:

```bash
cargo build --release   # binary at ./target/release/dq
```

## Usage

```bash
# Full disk or directory scan (auto-managed in ~/.cache/dq/; scanning a subfolder splices it in place)
dq scan ~
dq scan ~/Projects/repo --git --tracked-only   # isolated repo index (never touches disk index)
dq indexes                                     # list all cached tree & repo indexes

# Keep your index live automatically in the background (macOS launchd / Linux systemd)
dq service install ~
dq service status

# Disk usage & server-ops analytics (all support --json; auto-selects the covering index)
dq top ~ -n 20
dq tree ~ --depth 2 --limit 10
dq diff --min-delta 100M --json            # what grew/shrank since last scan
dq diff --since 24h --min-delta 100M       # what grew/shrank over the last 24h (or 7d)
dq history                                 # list rolling snapshots
dq recent --since 24h --min-size 100M      # largest folders with recent writes (no history needed)
dq stale --days 7 --min-size 100M --json   # biggest untouched folders
dq reclaim ~/caches/model --json           # true space freed (hardlink + CoW + snapshot aware)

# File search, fuzzy search, Git status, and content grep
dq find ".gguf" --min-size 100M
dq fuzzy "engine/main.rs" --files -n 20
dq git-status ~/Projects/repo --json
dq grep-index && dq grep "BlockHeader" -n 50 --json

# Incremental updates & compaction
dq update /
dq update /data --zfs-dataset tank/data
dq watch / --interval 120
dq compact
```

Use `-i <path>` to target a specific `.dqi` file, `-x` (`--one-file-system`) to stay on one mount, and `-j <N>` to pin worker threads.

---

## Benchmarks (Matched Cores)

### 1. Full-Tree Disk Scan — macOS APFS (1.23M nodes, 165 GiB, all tools pinned to **12 threads**)

| Tool | Time (`12` threads) | Output | Follow-up `top` / `find` |
|---|---:|---|---:|
| **`dq -j 12`** | **`3.94s` walk (`313k/s`) / `4.31s` total** | **Persistent `.dqi` + `.meta` + `.fmask` mmap index** | **`98 µs` `top` / `1.39 ms` `find`** |
| `dua -t 12` (v3.1.0) | `5.95s` | Top-level aggregate only | re-walk |
| `dumac` (`RAYON_NUM_THREADS=12`) | `7.54s` | Single total size only | re-walk |
| `diskus -j 12` (v0.9.0) | `20.72s` | Single total size only | re-walk |
| `dust -T 12` (v1.2.8) | `30.46s` | Printed tree only | re-walk |
| `gdu` (`GOMAXPROCS=12`, v5.39.0) | `43.54s` | In-memory tree only | re-walk |
| `ncdu` v2.9.2 (Zig, 1 thread) | `42.82s` | JSON dump (`87 MiB`) | re-parse JSON |
| `/usr/bin/du -sk` (1 thread) | `50.89s` | Single total size | re-walk |

### 2. Full-Tree Disk Scan — Linux NVMe ZFS (8.75M nodes, 537 GiB, all tools pinned to **16 threads**)

| Tool | Time (`16` threads) | Output | Follow-up `top` / `find` / `fuzzy` |
|---|---:|---|---:|
| **`dq -j 16`** | **`7.18s` walk (`1.22M/s`) / `10.22s` total** | **Persistent `.dqi` + `.meta` + `.fmask` (`685 MiB`)** | **`55 µs` `top` / `10.9 ms` `find` / `7.3 ms` `fuzzy`** |
| `gdu` (`GOMAXPROCS=16`, v5.39.0) | `21.15s` | In-memory tree only | re-walk |
| `diskus -j 16` (v0.9.0) | `24.10s` | Single total size only | re-walk |
| `dua -t 16` (v3.1.0) | `34.86s` | Top-level aggregate only | re-walk |
| `dust -t 16` (v1.2.8) | `189.99s` | Printed tree only | re-walk |
| `GNU du -skx` (1 thread) | `225.40s` | Single total size | re-walk |

### 3. File Search & Fuzzy Search — macOS APFS (1.23M nodes, **12 threads**)

| Query | `dq find` (SIMD substr) | **`dq fuzzy`** (`.fmask` v2 bitmask) | `fff` (`neo_frizbee` fuzzy, 1.07M files) |
|---|---:|---:|---:|
| `Cargo.toml` | `1.39 ms` | **`2.47 ms`** (`0.80 ms` on 58k git index) | `13.62 ms` (**`5.5×` slower**) |
| `main.rs` | `1.59 ms` | **`2.37 ms`** (`0.72 ms` on 58k git index) | `77.54 ms` (**`32.7×` slower**) |
| `config` | `2.16 ms` | **`4.18 ms`** (`0.78 ms` on 58k git index) | `53.44 ms` (**`12.8×` slower**) |

*(In-process mmap timings; `fff` exact-parity full scan on the same 1.07M-file tree took `5.63s` with its Zig `zlob` walker vs `dq` `3.94s` walk / `4.31s` total.)*

### 4. Git Indexing, `git-status`, Content `grep`, and Ops Analytics (macOS **12 threads** / Linux **16 threads**)

| Operation | **`dq`** | Baseline (matched cores where applicable) | Notes |
|---|---:|---:|---|
| Git repo indexing (`Ethereum`, 58k tracked nodes, macOS) | **`10 ms` walk / `87 ms` total** (`--git --tracked-only`) | `fff` (`ripgrep`): `543 ms` / `fd -j 12`: `193 ms` | Zero-walk `.git/index` mmap |
| Git repo indexing (`rust-closure-proofs`, 60k tracked, Linux) | **`22 ms` walk / `46 ms` total** (`--tracked-only`) | full scan: `459 ms` (`--git`) | `2.93M entries/sec` |
| `git status` (`erigon` 8.5k macOS / 60k Linux repo) | **`38 ms` / `50 ms`** | `git status --porcelain`: `35–183 ms` | Exact parity |
| Content grep (`BlockHeader`, 46k files / `447 MiB`, macOS) | **`3.35 ms`** (`3.31 ms` on 60k Linux repo) | `rg -j 12`: `1,228–4,582 ms` | `.trigram` = **`20.47 MiB` (`4.58%` of source)** |
| Content grep (`ExecutionPayload`, macOS) | **`4.11 ms`** (`0.81 ms` absent symbol) | `rg -j 12`: `992–3,593 ms` | `~300×` faster via block postings |
| Snapshot `dq diff --json` (`1.23M` macOS / `8.75M` Linux) | **`3.12 ms` / `32.0 ms`** (`1.92 ms` / `20.7 ms` `--since 24h`) | full re-scan (`4.3–10.2s`) | Lockstep pruned DFS |
| `dq stale --days 7 --json` (`1.23M` macOS / `8.75M` Linux) | **`3.79 ms` / `34.5 ms`** | full `find -mtime` walk | Parallel dir rollup |
| `dq recent --since 24h --json` (`1.23M` macOS / `8.75M` Linux) | **`3.09 ms` / `23.9 ms`** | full `find -mtime` walk | Single-index recent writes |
| `dq reclaim --json` (macOS 81k APFS CoW / Linux 6.45M ZFS) | **`691 ms` / `207 ms`** | manual inode/CoW/snapshot dedup | Live APFS CoW (`1,569` clones caught) + ZFS snapshots (`427 GiB` pinned) |
