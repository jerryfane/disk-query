//! `sessions.json`: per-project tabs, active file, expanded folders, sidebar.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::types::{DEFAULT_GIT_SCAN_DEPTH, MAX_SESSION_PROJECTS, Session, WorkspaceEntry};

fn read_all(file: &Path) -> serde_json::Map<String, Value> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default()
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn touched(v: &Value) -> u64 {
    v.get("touchedAt").and_then(Value::as_f64).map(|f| f.max(0.0) as u64).unwrap_or(0)
}

fn key_of(root: &Path) -> String {
    root.to_string_lossy().into_owned()
}

/// The session for `root` (tabs/expanded filtered to paths that still exist; an
/// `active_path` not among tabs falls back to the first tab). Default when absent.
pub fn load_session(file: &Path, root: &Path) -> Session {
    let all = read_all(file);
    let Some(entry) = all.get(&key_of(root)).filter(|e| e.is_object()) else { return Session::default() };
    let tabs: Vec<String> = strings(entry.get("tabs")).into_iter().filter(|p| Path::new(p).exists()).collect();
    let active = entry.get("activePath").and_then(Value::as_str).map(str::to_string);
    let active_path = match active {
        Some(a) if tabs.contains(&a) => Some(a),
        _ => tabs.first().cloned(),
    };
    Session {
        active_path,
        expanded: strings(entry.get("expanded")).into_iter().filter(|p| Path::new(p).exists()).collect(),
        sidebar: entry.get("sidebar") != Some(&Value::Bool(false)),
        tabs,
    }
}

/// Upsert `root` with `touchedAt = now`, keep the 50 most recent, write atomically.
pub fn save_session(file: &Path, root: &Path, session: &Session, now: u64) -> io::Result<()> {
    let mut all = read_all(file);
    let mut entry = serde_json::to_value(session).map_err(io::Error::other)?;
    if let Value::Object(m) = &mut entry {
        m.insert("touchedAt".into(), Value::from(now));
    }
    all.insert(key_of(root), entry);
    let mut entries: Vec<(String, Value)> = all.into_iter().collect();
    // Stable: equal stamps keep key order.
    entries.sort_by_key(|(_, v)| std::cmp::Reverse(touched(v)));
    entries.truncate(MAX_SESSION_PROJECTS);
    let trimmed: serde_json::Map<String, Value> = entries.into_iter().collect();
    let mut text = serde_json::to_string_pretty(&Value::Object(trimmed)).map_err(io::Error::other)?;
    text.push('\n');
    crate::core::fs::write_atomic(file, text.as_bytes())
}

/// Every remembered folder that still exists, most recent first.
pub fn recent_projects(file: &Path) -> Vec<(PathBuf, u64)> {
    let mut out: Vec<(PathBuf, u64)> = read_all(file)
        .into_iter()
        .filter(|(p, _)| Path::new(p).exists())
        .map(|(p, v)| (PathBuf::from(p), touched(&v)))
        .collect();
    out.sort_by_key(|(_, t)| std::cmp::Reverse(*t));
    out
}

/// Symlink-resolved, trailing-slash-free path (`git worktree list` prints real paths).
fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_repo_root(dir: &Path) -> bool {
    dir.join(".git").exists()
}

fn enclosing_repo(dir: &Path) -> Option<PathBuf> {
    dir.ancestors().find(|d| is_repo_root(d)).map(Path::to_path_buf)
}

const MAX_REPOS: usize = 64;
const MAX_SCAN_DIRS: usize = 2000;
const SCAN_SKIPPED: [&str; 6] = ["node_modules", "vendor", "target", "dist", "build", "out"];
/// Each repository is one synchronous `git worktree list`.
const MAX_WORKTREE_REPOS: usize = 8;

/// druk's `discoverRepos`: a root inside a checkout answers with itself; otherwise
/// breadth-first down to `depth` levels for nested repositories.
pub(crate) fn discover_repos(root: &Path, depth: u8) -> Vec<PathBuf> {
    if enclosing_repo(root).is_some() {
        return vec![root.to_path_buf()];
    }
    let mut found = Vec::new();
    let mut read = 0usize;
    let mut level = vec![root.to_path_buf()];
    for _ in 0..depth {
        if level.is_empty() || found.len() >= MAX_REPOS {
            break;
        }
        let mut next = Vec::new();
        for dir in &level {
            read += 1;
            if read > MAX_SCAN_DIRS {
                return found;
            }
            for node in crate::core::fs::list_dir(dir, 0).unwrap_or_default() {
                if !node.is_dir || node.symlink || node.name.starts_with('.') || SCAN_SKIPPED.contains(&node.name.as_str()) {
                    continue;
                }
                if is_repo_root(&node.path) {
                    found.push(node.path);
                } else {
                    next.push(node.path);
                }
                if found.len() >= MAX_REPOS {
                    return found;
                }
            }
        }
        level = next;
    }
    found
}

/// What `Switch workspace…` offers: every worktree of the repos under `root`, then
/// every recent folder (deduplicated), with `current` marking `root`.
pub fn workspace_entries(file: &Path, root: &Path) -> Vec<WorkspaceEntry> {
    let here = resolved(root);
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut entries: Vec<WorkspaceEntry> = Vec::new();
    let mut add = |path: &Path, note: String| {
        let at = resolved(path);
        if !seen.insert(at.clone()) {
            return;
        }
        entries.push(WorkspaceEntry {
            label: crate::core::fs::shorten_home(&at),
            current: at == here,
            path: at,
            note,
        });
    };
    for repo in discover_repos(root, DEFAULT_GIT_SCAN_DEPTH).into_iter().take(MAX_WORKTREE_REPOS) {
        for tree in crate::core::git::worktrees(&repo) {
            if tree.path.is_dir() {
                add(&tree.path, tree.branch.clone().unwrap_or_else(|| "worktree".into()));
            }
        }
    }
    for (path, _) in recent_projects(file) {
        add(&path, "recent".into());
    }
    // A folder with no repository, opened for the first time, is in neither list yet.
    add(root, "recent".into());
    // Current first, otherwise stable.
    entries.sort_by_key(|e| !e.current);
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn missing_and_garbage_files_give_default() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("sessions.json");
        assert_eq!(load_session(&f, d.path()), Session::default());
        fs::write(&f, "[1,2]").unwrap();
        assert_eq!(load_session(&f, d.path()), Session::default());
        fs::write(&f, "{broken").unwrap();
        assert_eq!(load_session(&f, d.path()), Session::default());
        assert!(recent_projects(&f).is_empty());
    }

    #[test]
    fn round_trip_and_filtering() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("proj");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("a.ts"), "").unwrap();
        fs::write(root.join("b.ts"), "").unwrap();
        let f = d.path().join("cfg/sessions.json");
        let p = |s: &str| root.join(s).to_string_lossy().into_owned();
        let s = Session {
            tabs: vec![p("a.ts"), p("b.ts"), p("gone.ts")],
            active_path: Some(p("gone.ts")),
            expanded: vec![p("src"), p("nope")],
            sidebar: false,
        };
        save_session(&f, &root, &s, 1234).unwrap();
        let raw: Value = serde_json::from_str(&fs::read_to_string(&f).unwrap()).unwrap();
        let entry = &raw[root.to_string_lossy().as_ref()];
        assert_eq!(entry["touchedAt"], 1234);
        assert_eq!(entry["activePath"], p("gone.ts"));
        assert!(entry["tabs"].is_array());
        let got = load_session(&f, &root);
        assert_eq!(got.tabs, vec![p("a.ts"), p("b.ts")]);
        assert_eq!(got.active_path, Some(p("a.ts")));
        assert_eq!(got.expanded, vec![p("src")]);
        assert!(!got.sidebar);
    }

    #[test]
    fn lenient_entries() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("s.json");
        let key = d.path().to_string_lossy().into_owned();
        let body = serde_json::json!({ key.clone(): { "tabs": [1, "x"], "activePath": 5 } });
        fs::write(&f, body.to_string()).unwrap();
        let s = load_session(&f, d.path());
        assert!(s.tabs.is_empty());
        assert_eq!(s.active_path, None);
        assert!(s.sidebar);
    }

    #[test]
    fn caps_at_fifty_most_recent_and_keeps_foreign_entries() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("s.json");
        let mut all = serde_json::Map::new();
        for i in 0..60u64 {
            all.insert(format!("/p{i}"), serde_json::json!({"tabs": [], "touchedAt": i, "custom": "kept"}));
        }
        fs::write(&f, Value::Object(all).to_string()).unwrap();
        save_session(&f, Path::new("/new"), &Session::default(), 1000).unwrap();
        let raw: Value = serde_json::from_str(&fs::read_to_string(&f).unwrap()).unwrap();
        let obj = raw.as_object().unwrap();
        assert_eq!(obj.len(), MAX_SESSION_PROJECTS);
        assert!(obj.contains_key("/new"));
        assert!(obj.contains_key("/p59"));
        assert!(!obj.contains_key("/p10"));
        assert_eq!(obj["/p59"]["custom"], "kept");
    }

    #[test]
    fn recent_sorted_existing_only() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("s.json");
        let a = d.path().join("a");
        let b = d.path().join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        save_session(&f, &a, &Session::default(), 10).unwrap();
        save_session(&f, &b, &Session::default(), 20).unwrap();
        save_session(&f, &d.path().join("gone"), &Session::default(), 30).unwrap();
        assert_eq!(recent_projects(&f), vec![(b, 20), (a, 10)]);
    }

    #[test]
    fn discovers_nested_repos() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        fs::create_dir_all(r.join("one/.git")).unwrap();
        fs::create_dir_all(r.join("group/two/.git")).unwrap();
        fs::create_dir_all(r.join("node_modules/x/.git")).unwrap();
        fs::create_dir_all(r.join(".hidden/y/.git")).unwrap();
        let mut found = discover_repos(r, 3);
        found.sort();
        assert_eq!(found, vec![r.join("group/two"), r.join("one")]);
        assert_eq!(discover_repos(r, 1), vec![r.join("one")]);
        assert_eq!(discover_repos(&r.join("one"), 3), vec![r.join("one")]);
    }

    #[test]
    fn workspace_entries_current_first() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("s.json");
        let a = d.path().join("a");
        let b = d.path().join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        save_session(&f, &a, &Session::default(), 10).unwrap();
        save_session(&f, &b, &Session::default(), 20).unwrap();
        let entries = workspace_entries(&f, &a);
        assert_eq!(entries.len(), 2);
        assert!(entries[0].current);
        assert_eq!(entries[0].path, resolved(&a));
        assert_eq!(entries[1].note, "recent");
        // A folder seen for the first time still appears (current).
        let c = d.path().join("c");
        fs::create_dir_all(&c).unwrap();
        let entries = workspace_entries(&f, &c);
        assert_eq!(entries.len(), 3);
        assert!(entries[0].current && entries[0].path == resolved(&c));
    }
}
