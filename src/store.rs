use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::format::{
    delta_path_for, fmask_path_for, history_path_for, meta_path_for, prev_path_for,
    trigram_path_for, FileHeader, MAGIC, VERSION,
};
use crate::platform::{bytes_to_os_string, canonicalize_clean, home_dir, path_bytes};

/// Metadata read quickly from the first few KB of a `.dqi` file (zero full-file mmap).
#[derive(Debug, Clone)]
pub struct IndexEntry {
    pub path: PathBuf,
    pub root: PathBuf,
    pub is_repo: bool,
    pub node_count: u64,
    pub built_at_unix: i64,
    pub size_bytes: u64,
}

/// Strategy chosen automatically by `dq scan <root>` so scans never accidentally clobber
/// another root or create duplicate overlapping indexes.
#[derive(Debug, Clone)]
pub enum ScanPlan {
    /// `<root>` lies strictly inside an existing tree index -> surgically splice `<root>` in place!
    SpliceSubtree {
        existing_index: PathBuf,
        existing_root: PathBuf,
        target_subpath: PathBuf,
    },
    /// `<root>` matches an existing tree index root -> refresh in place (rotates `.prev` + appends `.history`).
    ReplaceSameRoot { index_path: PathBuf },
    /// `<root>` is a broader parent of 1+ existing tree indexes -> build unified broader index and prune subsumed ones.
    SubsumeChildren {
        new_index_path: PathBuf,
        subsumed: Vec<IndexEntry>,
    },
    /// Disjoint root (e.g. external drive or sibling directory) -> dedicated non-overlapping index.
    NewRoot { index_path: PathBuf },
}

/// Base cache directory (`$DQ_CACHE_DIR` if set, else `~/.cache/dq`).
pub fn cache_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("DQ_CACHE_DIR") {
        if !custom.is_empty() {
            return PathBuf::from(custom);
        }
    }
    if let Some(home) = home_dir() {
        return home.join(".cache").join("dq");
    }
    PathBuf::from(".cache").join("dq")
}

pub fn trees_dir() -> PathBuf {
    cache_dir().join("trees")
}

pub fn repos_dir() -> PathBuf {
    cache_dir().join("repos")
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Deterministic human-readable index filename for a canonical root path, e.g. `revofusion-3a7f9c12.dqi`.
pub fn index_filename_for_root(canonical_root: &Path) -> String {
    let bytes_cow = path_bytes(canonical_root);
    let bytes = bytes_cow.as_ref();
    let hash = (fnv1a_64(bytes) as u32) ^ ((fnv1a_64(bytes) >> 32) as u32);
    let raw_slug = if bytes == b"/" {
        "root".to_string()
    } else if bytes.len() >= 2 && bytes[1] == b':' && bytes.len() <= 3 {
        format!("drive-{}", (bytes[0] as char).to_ascii_lowercase())
    } else {
        canonical_root
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "dir".to_string())
    };
    let mut slug: String = raw_slug
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    if slug.is_empty() {
        slug = "dir".to_string();
    }
    format!("{slug}-{hash:08x}.dqi")
}

pub fn tree_index_path_for(canonical_root: &Path) -> PathBuf {
    trees_dir().join(index_filename_for_root(canonical_root))
}

pub fn repo_index_path_for(canonical_root: &Path) -> PathBuf {
    repos_dir().join(index_filename_for_root(canonical_root))
}

/// Quickly read only the 128-byte header + root path of a `.dqi` file (zero full-file mmap).
pub fn read_index_entry(path: &Path, is_repo: bool) -> Option<IndexEntry> {
    let mut f = File::open(path).ok()?;
    let meta = f.metadata().ok()?;
    let hdr_sz = std::mem::size_of::<FileHeader>();
    if (meta.len() as usize) < hdr_sz {
        return None;
    }
    let mut hbuf = [0u8; 128];
    f.read_exact(&mut hbuf).ok()?;
    let hdr: FileHeader = unsafe { std::ptr::read_unaligned(hbuf.as_ptr() as *const FileHeader) };
    if hdr.magic != MAGIC || hdr.version != VERSION {
        return None;
    }
    let rlen = hdr.root_path_len as usize;
    if rlen == 0 || rlen > 16_384 || hdr.root_path_offset as usize != hdr_sz {
        return None;
    }
    let mut rbuf = vec![0u8; rlen];
    f.read_exact(&mut rbuf).ok()?;
    let root = PathBuf::from(bytes_to_os_string(&rbuf));
    Some(IndexEntry {
        path: path.to_path_buf(),
        root,
        is_repo,
        node_count: hdr.node_count,
        built_at_unix: hdr.built_at_unix,
        size_bytes: meta.len(),
    })
}

fn scan_dir_for_dqi(dir: &Path, is_repo: bool, out: &mut Vec<IndexEntry>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.extension().and_then(|e| e.to_str()) != Some("dqi") {
            continue;
        }
        if let Some(item) = read_index_entry(&p, is_repo) {
            out.push(item);
        }
    }
}

/// Discover all valid cached indexes under `~/.cache/dq/trees/` (plus legacy `~/.cache/dq/disk.dqi`)
/// and optionally `~/.cache/dq/repos/`.
pub fn discover_indexes(include_repos: bool) -> Vec<IndexEntry> {
    let mut out = Vec::new();
    let legacy = cache_dir().join("disk.dqi");
    if legacy.is_file() {
        if let Some(item) = read_index_entry(&legacy, false) {
            out.push(item);
        }
    }
    scan_dir_for_dqi(&trees_dir(), false, &mut out);
    if include_repos {
        scan_dir_for_dqi(&repos_dir(), true, &mut out);
    }
    // Sort newest first for deterministic tie-breaking
    out.sort_by(|a, b| b.built_at_unix.cmp(&a.built_at_unix));
    out
}

/// True iff `ancestor` is a proper parent/ancestor of `child` (`ancestor != child && child.starts_with(ancestor)`).
#[inline]
pub fn is_proper_ancestor(ancestor: &Path, child: &Path) -> bool {
    ancestor != child && child.starts_with(ancestor)
}

/// Decide how `dq scan <canonical_root>` should interact with existing tree indexes:
/// 1. Exact same root -> refresh in place (`.prev` + `.history` preserved).
/// 2. Strictly inside an existing tree index -> splice just that subtree in place (never clobbers parent!).
/// 3. Strictly broader than 1+ existing tree indexes -> replace/subsume narrower ones cleanly.
/// 4. Disjoint root -> create its own non-overlapping tree index.
pub fn plan_disk_scan(canonical_root: &Path) -> ScanPlan {
    let existing = discover_indexes(false);

    // 1. Exact root match
    if let Some(exact) = existing.iter().find(|e| e.root == canonical_root) {
        return ScanPlan::ReplaceSameRoot {
            index_path: exact.path.clone(),
        };
    }

    // 2. Covered by an existing broader tree index (pick deepest covering ancestor)
    let covering = existing
        .iter()
        .filter(|e| is_proper_ancestor(&e.root, canonical_root))
        .max_by_key(|e| e.root.as_os_str().len());
    if let Some(parent) = covering {
        return ScanPlan::SpliceSubtree {
            existing_index: parent.path.clone(),
            existing_root: parent.root.clone(),
            target_subpath: canonical_root.to_path_buf(),
        };
    }

    // 3. Broader than one or more existing narrower tree indexes
    let subsumed: Vec<IndexEntry> = existing
        .into_iter()
        .filter(|e| is_proper_ancestor(canonical_root, &e.root))
        .collect();
    if !subsumed.is_empty() {
        return ScanPlan::SubsumeChildren {
            new_index_path: tree_index_path_for(canonical_root),
            subsumed,
        };
    }

    // 4. Disjoint new root
    ScanPlan::NewRoot {
        index_path: tree_index_path_for(canonical_root),
    }
}

/// Remove a `.dqi` index and all of its sidecars (`.meta`, `.fmask`, `.delta`, `.prev`, `.history`, `.trigram`).
pub fn remove_index_and_sidecars(index_path: &Path) -> io::Result<()> {
    let prev = prev_path_for(index_path);
    for p in [
        index_path.to_path_buf(),
        meta_path_for(index_path),
        fmask_path_for(index_path),
        delta_path_for(index_path),
        history_path_for(index_path),
        trigram_path_for(index_path),
        prev.clone(),
        meta_path_for(&prev),
    ] {
        let _ = fs::remove_file(p);
    }
    Ok(())
}

/// Automatically select the best cached index for a query when the user did NOT pass `-i <path>`.
/// - If `prefer_repo == true` (e.g. `fuzzy`, `grep`, `grep-index`), prefers a matching Git repo
///   index covering `hint_path` first, then falls back to a covering disk tree index.
/// - Picks the deepest (longest-prefix) covering index; if none covers `hint_path`, falls back
///   to the most recently built index.
pub fn resolve_index_for_query(
    explicit_index: Option<&Path>,
    target_path_hint: Option<&Path>,
    prefer_repo: bool,
) -> Result<PathBuf, String> {
    if let Some(p) = explicit_index {
        return Ok(p.to_path_buf());
    }

    let raw_hint = match target_path_hint {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    let hint = canonicalize_clean(&raw_hint);

    let all = discover_indexes(true);
    if all.is_empty() {
        return Err(format!(
            "no dq indexes found in {} (run `dq scan ~` or `dq scan <dir>` first)",
            cache_dir().display()
        ));
    }

    if prefer_repo {
        if let Some(best_repo) = all
            .iter()
            .filter(|e| e.is_repo && (e.root == hint || hint.starts_with(&e.root)))
            .max_by_key(|e| e.root.as_os_str().len())
        {
            return Ok(best_repo.path.clone());
        }
    }

    // Best covering disk tree index (deepest ancestor)
    if let Some(best_tree) = all
        .iter()
        .filter(|e| !e.is_repo && (e.root == hint || hint.starts_with(&e.root)))
        .max_by_key(|e| e.root.as_os_str().len())
    {
        return Ok(best_tree.path.clone());
    }

    // Also allow covering repo index for general queries when user only ran `dq scan --git`
    if let Some(best_repo) = all
        .iter()
        .filter(|e| e.is_repo && (e.root == hint || hint.starts_with(&e.root)))
        .max_by_key(|e| e.root.as_os_str().len())
    {
        return Ok(best_repo.path.clone());
    }

    // If user asked for a specific target path that isn't covered by any index, still pick
    // the newest tree index (or repo index) so `resolve_target` reports the exact missing path cleanly.
    if let Some(newest_tree) = all.iter().find(|e| !e.is_repo) {
        return Ok(newest_tree.path.clone());
    }
    Ok(all[0].path.clone())
}
