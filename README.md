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
| **`dq -j 12`** | **`3.19s–5.18s` walk / `3.45s–6.06s` total** | **Persistent `.dqi` + `.meta` + `.fmask` mmap index** | **`~40 µs` `top` / `1.1 ms` `find`** |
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
| **`dq -j 16`** | **`9.82s` walk (`889k/s`) / `13.06s` total** | **Persistent `.dqi` + `.meta` + `.fmask` (`681 MiB`)** | **`60 µs` `top` / `19.9 ms` `find` / `21.8 ms` `fuzzy`** |
| `gdu` (`GOMAXPROCS=16`, v5.39.0) | `21.15s` | In-memory tree only | re-walk |
| `diskus -j 16` (v0.9.0) | `24.10s` | Single total size only | re-walk |
| `dua -t 16` (v3.1.0) | `34.86s` | Top-level aggregate only | re-walk |
| `dust -t 16` (v1.2.8) | `189.99s` | Printed tree only | re-walk |
| `GNU du -skx` (1 thread) | `225.40s` | Single total size | re-walk |

### 3. File Search & Fuzzy Search — macOS APFS (1.23M nodes, **12 threads**)

| Query | `dq find` (SIMD substr) | **`dq fuzzy`** (`.fmask` bitmask) | `fff` (`neo_frizbee` fuzzy, 1.07M files) |
|---|---:|---:|---:|
| `Cargo.toml` | `1.07 ms` | **`2.93 ms`** (`0.36 ms` on 58k git index) | `13.62 ms` (**`4.6×` slower**) |
| `main.rs` | `1.09 ms` | **`2.67 ms`** (`0.52 ms` on 58k git index) | `77.54 ms` (**`29.1×` slower**) |
| `config` | `1.42 ms` | **`3.67 ms`** (`0.38 ms` on 58k git index) | `53.44 ms` (**`14.6×` slower**) |

*(In-process mmap timings; `fff` exact-parity full scan on the same 1.07M-file tree took `5.63s` with its Zig `zlob` walker vs `dq` `4.99s` walk / `5.24s` total.)*

### 4. Git Indexing, `git-status`, Trigram `grep`, and Ops Analytics — macOS (**12 threads**)

| Operation | **`dq` (`-j 12`)** | Baseline (`12` threads where applicable) | Notes |
|---|---:|---:|---|
| Git repo indexing (`Ethereum`, 58k tracked nodes) | **`9–31 ms`** (`--git --tracked-only`) | `fff` (`ripgrep`): `543 ms` / `fd -j 12`: `193 ms` | Zero-walk `.git/index` mmap |
| `git status` (`erigon`, 8,479 tracked files) | **`10–62 ms`** (`26–84 ms` CLI) | `git status --porcelain`: `35–183 ms` | Exact `M=0 D=0 ?=0` parity |
| Content grep (`BlockHeader`, 46k files / `447 MiB`) | **`4.15 ms`** (`24 ms` CLI) | `rg -j 12`: `1,228–4,582 ms` | `.trigram` = **`20.47 MiB` (`4.58%` of source)** |
| Content grep (`ExecutionPayload`) | **`3.17 ms`** (`23 ms` CLI) | `rg -j 12`: `1,001–3,593 ms` | `~300×` faster via block postings |
| Content grep (absent symbol, 0 hits) | **`0.17 ms`** (`20 ms` CLI) | `rg -j 12`: `992–2,149 ms` | `0` candidate files opened |
| Snapshot `dq diff --json` (`1.23M` / `8.70M` nodes) | **`20.5 ms` / `36.8 ms`** (`26.5 ms` `--since 24h`) | full re-scan (`3.5–13s`) | Instant growth/shrink diff |
| `dq stale --days 7 --json` (`1.23M` / `8.70M` nodes) | **`7.1 ms` / `72.2 ms`** | full `find -mtime` walk | Non-overlapping stale roots |
| `dq recent --since 24h --json` (`8.70M` nodes) | **`53.2 ms`** | full `find -mtime` walk | Single-index recent writes |
| `dq reclaim --json` (`1.23M` nodes) | **`5.1 ms`** | manual inode/CoW dedup | Hardlink + APFS CoW + Btrfs/XFS + ZFS snapshot aware |
