//! Parallel directory scanner, `.dqsyncignore`/`.stignore` matcher, and
//! bottom-up BLAKE3 Merkle directory tree for O(changed subtrees) 1-RTT diffing.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;

use crossbeam_deque::{Injector, Steal, Worker};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use crate::sync::chunker::{metadata_mode, metadata_mtime_ns};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
}

/// Normalized relative entry metadata (always forward-slash separated `rel_path`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncEntry {
    pub rel_path: String,
    pub kind: EntryKind,
    pub size: u64,
    pub mtime_ns: i64,
    pub mode: u32,
    pub symlink_target: Option<String>,
}

/// One node of the bottom-up directory Merkle tree.
/// Comparing `hash` skips an entire unchanged subtree of 100k+ files in 32 bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MerkleNode {
    /// Relative directory path (`""` for root).
    pub rel_dir: String,
    /// BLAKE3 hash over all direct entries + child directory hashes.
    pub hash: [u8; 32],
    /// Direct child directories and their subtree hashes.
    pub child_dirs: Vec<(String, [u8; 32])>,
    pub file_count: u64,
    pub total_bytes: u64,
}

/// Complete scanned tree + Merkle directory map.
#[derive(Debug, Clone, Default)]
pub struct SyncTree {
    pub entries: BTreeMap<String, SyncEntry>,
    pub merkle: FxHashMap<String, MerkleNode>,
}

impl SyncTree {
    /// Return direct files/symlinks/dirs inside `rel_dir` (empty string for root).
    pub fn direct_children(&self, rel_dir: &str) -> Vec<SyncEntry> {
        let prefix = if rel_dir.is_empty() {
            String::new()
        } else {
            format!("{rel_dir}/")
        };
        let mut out = Vec::new();
        for (k, v) in self.entries.range(prefix.clone()..) {
            if !prefix.is_empty() && !k.starts_with(&prefix) {
                break;
            }
            let rest = &k[prefix.len()..];
            if !rest.is_empty() && !rest.contains('/') {
                out.push(v.clone());
            }
        }
        out
    }

    /// Return all entries strictly under `rel_dir` (or all entries if `rel_dir.is_empty()`).
    pub fn subtree_entries(&self, rel_dir: &str) -> Vec<SyncEntry> {
        if rel_dir.is_empty() {
            return self.entries.values().cloned().collect();
        }
        let prefix = format!("{rel_dir}/");
        let mut out = Vec::new();
        if let Some(dir_entry) = self.entries.get(rel_dir) {
            out.push(dir_entry.clone());
        }
        for (k, v) in self.entries.range(prefix.clone()..) {
            if !k.starts_with(&prefix) {
                break;
            }
            out.push(v.clone());
        }
        out
    }
}

/// Pattern rule compatible with `.dqsyncignore`, `.stignore`, and CLI `--ignore`.
#[derive(Debug, Clone)]
struct IgnoreRule {
    negated: bool,
    dir_only: bool,
    anchored: bool,
    case_insensitive: bool,
    pattern: String,
}

#[derive(Debug, Clone, Default)]
pub struct IgnoreMatcher {
    rules: Vec<IgnoreRule>,
    pub include_ds_store: bool,
}

impl IgnoreMatcher {
    /// Load `.dqsyncignore`, `.stignore` (if present in `root`), plus extra CLI patterns.
    pub fn load(root: &Path, extra_patterns: &[String], include_ds_store: bool) -> Self {
        let mut m = Self {
            rules: Vec::new(),
            include_ds_store,
        };
        for fname in [".dqsyncignore", ".stignore"] {
            let p = root.join(fname);
            if let Ok(content) = fs::read_to_string(&p) {
                m.add_lines(&content);
            }
        }
        for pat in extra_patterns {
            m.add_pattern(pat);
        }
        m
    }

    pub fn add_lines(&mut self, text: &str) {
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            self.add_pattern(line);
        }
    }

    pub fn add_pattern(&mut self, raw: &str) {
        let mut s = raw.trim();
        if s.is_empty() {
            return;
        }
        let mut case_insensitive = false;
        let mut negated = false;
        // Strip Syncthing-style prefixes like (?i), (?d), !
        loop {
            if let Some(rest) = s.strip_prefix("(?i)") {
                case_insensitive = true;
                s = rest;
            } else if let Some(rest) = s.strip_prefix("(?d)") {
                s = rest;
            } else if let Some(rest) = s.strip_prefix('!') {
                negated = !negated;
                s = rest;
            } else {
                break;
            }
        }
        let anchored = s.starts_with('/');
        let s = s.trim_start_matches('/');
        let dir_only = s.ends_with('/');
        let s = s.trim_end_matches('/');
        if s.is_empty() {
            return;
        }
        self.rules.push(IgnoreRule {
            negated,
            dir_only,
            anchored,
            case_insensitive,
            pattern: if case_insensitive {
                s.to_ascii_lowercase()
            } else {
                s.to_string()
            },
        });
    }

    /// Returns true if `rel_path` (forward-slash relative path) should be skipped.
    pub fn is_ignored(&self, rel_path: &str, is_dir: bool) -> bool {
        let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
        // Always ignore internal sync/Syncthing temp & marker artifacts.
        if name.starts_with(".dq-sync-tmp-")
            || name == ".stfolder"
            || name == ".stversions"
            || name.starts_with(".syncthing.")
            || name.ends_with(".tmp.syncthing")
        {
            return true;
        }
        if !self.include_ds_store && name == ".DS_Store" {
            return true;
        }

        let mut ignored = false;
        for r in &self.rules {
            if r.dir_only && !is_dir {
                continue;
            }
            let matched = if r.anchored || r.pattern.contains('/') {
                let target = if r.case_insensitive {
                    rel_path.to_ascii_lowercase()
                } else {
                    rel_path.to_string()
                };
                glob_match(&r.pattern, &target)
            } else {
                let target = if r.case_insensitive {
                    name.to_ascii_lowercase()
                } else {
                    name.to_string()
                };
                glob_match(&r.pattern, &target)
            };
            if matched {
                ignored = !r.negated;
            }
        }
        ignored
    }
}

/// Simple, fast glob matcher supporting `*`, `**`, and `?` (no regex compile overhead).
pub fn glob_match(pat: &str, text: &str) -> bool {
    let p = pat.as_bytes();
    let t = text.as_bytes();
    glob_match_bytes(p, t)
}

fn glob_match_bytes(p: &[u8], t: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && p[pi] == b'*' {
            // Collapse consecutive `*` (`**` matches across `/`).
            let is_double = pi + 1 < p.len() && p[pi + 1] == b'*';
            if is_double {
                while pi < p.len() && p[pi] == b'*' {
                    pi += 1;
                }
                if pi < p.len() && p[pi] == b'/' {
                    // `**/` can match zero directories.
                    if glob_match_bytes(&p[pi + 1..], &t[ti..]) {
                        return true;
                    }
                }
                star_pi = Some(pi);
                star_ti = ti;
                continue;
            }
            // Single `*` does not cross `/`
            let rest_p = &p[pi + 1..];
            let mut k = ti;
            loop {
                if glob_match_bytes(rest_p, &t[k..]) {
                    return true;
                }
                if k >= t.len() || t[k] == b'/' {
                    return false;
                }
                k += 1;
            }
        } else if pi < p.len() && (p[pi] == b'?' && t[ti] != b'/' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// Parallel work-stealing directory scan that produces a complete `SyncTree` + bottom-up
/// BLAKE3 Merkle directory hashes.
pub fn scan_sync_tree(root: &Path, ignore: &IgnoreMatcher, threads: usize) -> io::Result<SyncTree> {
    let n_threads = threads.clamp(1, 32);
    let injector: Injector<(PathBuf, String)> = Injector::new();
    injector.push((root.to_path_buf(), String::new()));

    let workers: Vec<Worker<(PathBuf, String)>> = (0..n_threads).map(|_| Worker::new_fifo()).collect();
    let stealers: Vec<_> = workers.iter().map(|w| w.stealer()).collect();
    let active = std::sync::atomic::AtomicUsize::new(1);
    let collected: Mutex<Vec<SyncEntry>> = Mutex::new(Vec::new());

    thread::scope(|s| {
        for worker in workers {
            let injector = &injector;
            let stealers = &stealers;
            let active = &active;
            let collected = &collected;
            s.spawn(move || {
                let mut local_entries: Vec<SyncEntry> = Vec::with_capacity(256);
                loop {
                    let task = worker
                        .pop()
                        .or_else(|| loop {
                            match injector.steal_batch_and_pop(&worker) {
                                Steal::Success(t) => break Some(t),
                                Steal::Retry => continue,
                                Steal::Empty => break None,
                            }
                        })
                        .or_else(|| {
                            for st in stealers {
                                loop {
                                    match st.steal() {
                                        Steal::Success(t) => return Some(t),
                                        Steal::Retry => continue,
                                        Steal::Empty => break,
                                    }
                                }
                            }
                            None
                        });

                    let Some((abs_dir, rel_dir)) = task else {
                        if active.load(std::sync::atomic::Ordering::Acquire) == 0 {
                            break;
                        }
                        thread::yield_now();
                        continue;
                    };

                    if let Ok(rd) = fs::read_dir(&abs_dir) {
                        for dent in rd.flatten() {
                            let fname = dent.file_name();
                            let Some(name_str) = fname.to_str() else {
                                continue;
                            };
                            let rel_path = if rel_dir.is_empty() {
                                name_str.to_string()
                            } else {
                                format!("{rel_dir}/{name_str}")
                            };
                            let abs_path = dent.path();
                            let Ok(meta) = fs::symlink_metadata(&abs_path) else {
                                continue;
                            };
                            let ft = meta.file_type();
                            let is_dir = ft.is_dir();
                            if ignore.is_ignored(&rel_path, is_dir) {
                                continue;
                            }
                            if ft.is_symlink() {
                                let target = fs::read_link(&abs_path)
                                    .ok()
                                    .and_then(|p| p.to_str().map(String::from));
                                local_entries.push(SyncEntry {
                                    rel_path,
                                    kind: EntryKind::Symlink,
                                    size: 0,
                                    mtime_ns: metadata_mtime_ns(&meta),
                                    mode: 0o777,
                                    symlink_target: target,
                                });
                            } else if is_dir {
                                local_entries.push(SyncEntry {
                                    rel_path: rel_path.clone(),
                                    kind: EntryKind::Dir,
                                    size: 0,
                                    mtime_ns: metadata_mtime_ns(&meta),
                                    mode: metadata_mode(&meta),
                                    symlink_target: None,
                                });
                                active.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                                worker.push((abs_path, rel_path));
                            } else if ft.is_file() {
                                local_entries.push(SyncEntry {
                                    rel_path,
                                    kind: EntryKind::File,
                                    size: meta.len(),
                                    mtime_ns: metadata_mtime_ns(&meta),
                                    mode: metadata_mode(&meta),
                                    symlink_target: None,
                                });
                            }
                        }
                    }

                    active.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                }

                if !local_entries.is_empty() {
                    collected.lock().unwrap().extend(local_entries);
                }
            });
        }
    });

    let raw = collected.into_inner().unwrap();
    let mut entries = BTreeMap::new();
    for e in raw {
        entries.insert(e.rel_path.clone(), e);
    }
    let merkle = build_merkle(&entries);
    Ok(SyncTree { entries, merkle })
}

/// Build bottom-up BLAKE3 Merkle hashes over every directory in `entries`.
pub fn build_merkle(entries: &BTreeMap<String, SyncEntry>) -> FxHashMap<String, MerkleNode> {
    // Group direct entries by parent directory.
    let mut dir_children: FxHashMap<String, Vec<&SyncEntry>> = FxHashMap::default();
    let mut all_dirs: Vec<String> = vec![String::new()];
    dir_children.entry(String::new()).or_default();

    for entry in entries.values() {
        let parent = match entry.rel_path.rfind('/') {
            Some(i) => entry.rel_path[..i].to_string(),
            None => String::new(),
        };
        dir_children.entry(parent).or_default().push(entry);
        if entry.kind == EntryKind::Dir {
            all_dirs.push(entry.rel_path.clone());
            dir_children.entry(entry.rel_path.clone()).or_default();
        }
    }

    // Sort deepest directories first so children are hashed before parents.
    all_dirs.sort_by(|a, b| {
        let da = a.bytes().filter(|&c| c == b'/').count() + usize::from(!a.is_empty());
        let db = b.bytes().filter(|&c| c == b'/').count() + usize::from(!b.is_empty());
        db.cmp(&da).then_with(|| a.cmp(b))
    });
    all_dirs.dedup();

    let mut merkle: FxHashMap<String, MerkleNode> =
        FxHashMap::with_capacity_and_hasher(all_dirs.len(), Default::default());

    for dir in all_dirs {
        let mut children = dir_children.remove(&dir).unwrap_or_default();
        children.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

        let mut hasher = blake3::Hasher::new();
        hasher.update(b"DQ-MERKLE-V1\0");
        let mut child_dirs = Vec::new();
        let mut file_count = 0u64;
        let mut total_bytes = 0u64;

        for e in children {
            let name = e.rel_path.rsplit('/').next().unwrap_or(&e.rel_path);
            match e.kind {
                EntryKind::File => {
                    hasher.update(b"F\0");
                    hasher.update(name.as_bytes());
                    hasher.update(b"\0");
                    hasher.update(&e.size.to_le_bytes());
                    // Quantize mtime to whole seconds for cross-FS stability in Merkle check
                    // (APFS/ext4/NTFS sub-second rounding differences don't trigger false diffs).
                    let sec = e.mtime_ns.div_euclid(1_000_000_000);
                    hasher.update(&sec.to_le_bytes());
                    hasher.update(&(e.mode & 0o777).to_le_bytes());
                    file_count += 1;
                    total_bytes = total_bytes.saturating_add(e.size);
                }
                EntryKind::Symlink => {
                    hasher.update(b"L\0");
                    hasher.update(name.as_bytes());
                    hasher.update(b"\0");
                    if let Some(t) = &e.symlink_target {
                        hasher.update(t.as_bytes());
                    }
                    hasher.update(b"\0");
                    file_count += 1;
                }
                EntryKind::Dir => {
                    let sub = merkle.get(&e.rel_path);
                    let sub_hash = sub.map(|n| n.hash).unwrap_or([0u8; 32]);
                    hasher.update(b"D\0");
                    hasher.update(name.as_bytes());
                    hasher.update(b"\0");
                    hasher.update(&sub_hash);
                    if let Some(n) = sub {
                        file_count += n.file_count;
                        total_bytes = total_bytes.saturating_add(n.total_bytes);
                    }
                    child_dirs.push((e.rel_path.clone(), sub_hash));
                }
            }
        }

        merkle.insert(
            dir.clone(),
            MerkleNode {
                rel_dir: dir,
                hash: *hasher.finalize().as_bytes(),
                child_dirs,
                file_count,
                total_bytes,
            },
        );
    }

    merkle
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn merkle_detects_single_leaf_change_and_skips_unchanged_subtrees() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("alpha/sub")).unwrap();
        fs::create_dir_all(tmp.path().join("beta")).unwrap();
        fs::write(tmp.path().join("alpha/sub/a.txt"), b"hello").unwrap();
        fs::write(tmp.path().join("beta/b.txt"), b"world").unwrap();

        let ig = IgnoreMatcher::default();
        let t1 = scan_sync_tree(tmp.path(), &ig, 2).unwrap();

        fs::write(tmp.path().join("beta/b.txt"), b"world-changed").unwrap();
        let t2 = scan_sync_tree(tmp.path(), &ig, 2).unwrap();

        assert_ne!(t1.merkle[""].hash, t2.merkle[""].hash);
        assert_eq!(t1.merkle["alpha"].hash, t2.merkle["alpha"].hash);
        assert_ne!(t1.merkle["beta"].hash, t2.merkle["beta"].hash);
    }

    #[test]
    fn ignore_matcher_handles_stignore_and_globs() {
        let mut ig = IgnoreMatcher::default();
        ig.add_lines("(?i)*.log\nnode_modules/\n!important.log\nbuild/**\n");
        assert!(ig.is_ignored("debug.LOG", false));
        assert!(!ig.is_ignored("important.log", false));
        assert!(ig.is_ignored("web/node_modules", true));
        assert!(ig.is_ignored("build/out/a.o", false));
        assert!(ig.is_ignored(".dq-sync-tmp-123-1", false));
        assert!(ig.is_ignored(".DS_Store", false));
    }
}
