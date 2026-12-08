//! `review.json`: review notes keyed by project, shared with external writers (agents).

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use serde_json::Value;

use crate::types::{AppEvent, BgMessage, MAX_REVIEW_PROJECTS, NoteKind, ReviewNote};

fn parse_kind(raw: &Value) -> Option<NoteKind> {
    match raw.as_str()? {
        "issue" => Some(NoteKind::Issue),
        "suggestion" => Some(NoteKind::Suggestion),
        "question" => Some(NoteKind::Question),
        "note" => Some(NoteKind::Note),
        _ => None,
    }
}

fn parse_note(raw: &Value) -> Option<ReviewNote> {
    let obj = raw.as_object()?;
    let id = obj.get("id")?.as_str()?.to_string();
    let path = obj.get("path")?.as_str()?.to_string();
    let line = obj.get("line")?.as_f64()?.floor().max(0.0) as usize;
    let body = obj.get("body")?.as_str()?.to_string();
    let kind = parse_kind(obj.get("kind")?)?;
    let end_line = obj
        .get("endLine")
        .and_then(Value::as_f64)
        .map(|f| (f.floor().max(0.0) as usize).max(line))
        .unwrap_or(line);
    let at = obj.get("at").and_then(Value::as_f64).map(|f| f.max(0.0) as u64).unwrap_or(0);
    let opt_text = |k: &str| obj.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    Some(ReviewNote {
        id,
        path,
        line,
        end_line,
        kind,
        body,
        at,
        parent: opt_text("parent"),
        author: opt_text("author"),
    })
}

/// `Some(map)` when missing (empty) or valid JSON object; `None` when the file exists
/// but cannot be read or parsed as a JSON object.
fn read_all(file: &Path) -> Option<serde_json::Map<String, Value>> {
    let raw = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(serde_json::Map::new()),
        Err(_) => return None,
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

fn notes_of(entry: Option<&Value>) -> Vec<ReviewNote> {
    entry
        .and_then(|e| e.get("notes"))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_note).collect())
        .unwrap_or_default()
}

fn key_of(root: &Path) -> String {
    root.to_string_lossy().into_owned()
}

/// Notes for `root`. `None` when the file exists but is unreadable JSON (must not be
/// treated as empty — that would wipe it on the next save). `Some(vec![])` when missing.
pub fn read_notes(file: &Path, root: &Path) -> Option<Vec<ReviewNote>> {
    let all = read_all(file)?;
    Some(notes_of(all.get(&key_of(root))))
}

/// `read_notes(..).unwrap_or_default()`.
pub fn load_notes(file: &Path, root: &Path) -> Vec<ReviewNote> {
    read_notes(file, root).unwrap_or_default()
}

/// Merge-save: with `seen` (ids this session accounted for), file-side notes not in
/// `seen` are another writer's and kept; for ids on both sides the file's copy wins.
/// Empty result deletes the project key. A corrupt file is renamed to
/// `<file>.corrupt-<now>` first. Keeps the 20 most recent projects. Atomic.
pub fn save_notes(
    file: &Path,
    root: &Path,
    notes: &[ReviewNote],
    seen: Option<&HashSet<String>>,
    now: u64,
) -> io::Result<()> {
    let mut all = match read_all(file) {
        Some(map) => map,
        None => {
            let mut backup = file.as_os_str().to_os_string();
            backup.push(format!(".corrupt-{now}"));
            let _ = std::fs::rename(file, Path::new(&backup));
            serde_json::Map::new()
        }
    };

    let root_key = key_of(root);
    let held = notes_of(all.get(&root_key));
    let by_id: HashMap<String, ReviewNote> = held.iter().cloned().map(|n| (n.id.clone(), n)).collect();
    // The file's copy wins an id both sides hold: druk never changes a note after creating it.
    let merged: Vec<ReviewNote> = match seen {
        Some(seen_ids) => {
            let mut out: Vec<ReviewNote> = notes
                .iter()
                .map(|n| by_id.get(&n.id).cloned().unwrap_or_else(|| n.clone()))
                .collect();
            for n in held {
                if !seen_ids.contains(&n.id) {
                    out.push(n);
                }
            }
            out
        }
        None => notes.to_vec(),
    };

    if merged.is_empty() {
        all.remove(&root_key);
    } else {
        let mut entry = serde_json::Map::new();
        entry.insert("notes".into(), serde_json::to_value(&merged).map_err(io::Error::other)?);
        entry.insert("touchedAt".into(), Value::from(now));
        all.insert(root_key, Value::Object(entry));
    }

    // A writer that omits touchedAt gets this save's clock: epoch zero would be trimmed first.
    let touched = |v: &Value| v.get("touchedAt").and_then(Value::as_f64).map(|f| f.max(0.0) as u64).unwrap_or(now);
    let mut entries: Vec<(String, Value)> = all.into_iter().collect();
    entries.sort_by_key(|(_, v)| std::cmp::Reverse(touched(v)));
    entries.truncate(MAX_REVIEW_PROJECTS);
    let trimmed: serde_json::Map<String, Value> = entries.into_iter().collect();

    let mut text = serde_json::to_string_pretty(&Value::Object(trimmed)).map_err(io::Error::other)?;
    text.push('\n');
    crate::core::fs::write_atomic(file, text.as_bytes())
}

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

fn base36(mut n: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut buf = Vec::new();
    while n > 0 {
        buf.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap_or_else(|_| "0".into())
}

/// A fresh unique note id (time + random-ish suffix, e.g. `n-m1abc-7f3k`).
pub fn new_note_id() -> String {
    let ts = crate::core::now_ms();
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mix = (std::process::id() as u64).wrapping_mul(2654435761) ^ seq.wrapping_mul(2246822519);
    format!("n-{}-{}{}", base36(ts), base36(mix & 0xFFFFF), base36(seq))
}

struct ReviewWatch {
    _watcher: notify::RecommendedWatcher,
}

/// Watch the file's *directory* (renames strand file watchers); coalesce 80 ms;
/// send `BgMessage::ReviewChanged`. Dropping the handle stops watching.
pub fn watch_notes(file: &Path, tx: Sender<AppEvent>) -> Option<Box<dyn std::any::Any + Send>> {
    use notify::{RecursiveMode, Watcher};
    let dir = file.parent().filter(|p| !p.as_os_str().is_empty())?;
    let name = file.file_name()?.to_os_string();
    let _ = std::fs::create_dir_all(dir);

    let (raw_tx, raw_rx) = mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher = notify::recommended_watcher(move |res| {
        let _ = raw_tx.send(res);
    })
    .ok()?;
    watcher.watch(dir, RecursiveMode::NonRecursive).ok()?;

    std::thread::Builder::new()
        .name("dq-tui-watch-review".into())
        .spawn(move || {
            let matches_file = |res: notify::Result<notify::Event>| -> bool {
                let Ok(ev) = res else { return false };
                if matches!(ev.kind, notify::EventKind::Access(_)) {
                    return false;
                }
                if ev.paths.is_empty() {
                    return true;
                }
                ev.paths.iter().any(|p| p.file_name() == Some(name.as_os_str()))
            };

            while let Ok(first) = raw_rx.recv() {
                if !matches_file(first) {
                    continue;
                }
                // Coalesce bursts over 80 ms.
                loop {
                    match raw_rx.recv_timeout(Duration::from_millis(80)) {
                        Ok(_) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                if tx.send(AppEvent::Bg(Box::new(BgMessage::ReviewChanged))).is_err() {
                    return;
                }
            }
        })
        .ok()?;

    Some(Box::new(ReviewWatch { _watcher: watcher }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn note(id: &str, body: &str) -> ReviewNote {
        ReviewNote {
            id: id.into(),
            path: "/proj/a.rs".into(),
            line: 5,
            end_line: 7,
            kind: NoteKind::Issue,
            body: body.into(),
            at: 100,
            parent: None,
            author: None,
        }
    }

    #[test]
    fn missing_vs_corrupt_read() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("review.json");
        let root = Path::new("/proj");
        assert_eq!(read_notes(&f, root), Some(vec![]));
        fs::write(&f, "{not valid json").unwrap();
        assert_eq!(read_notes(&f, root), None);
        assert!(load_notes(&f, root).is_empty());
        fs::write(&f, "[1,2,3]").unwrap();
        assert_eq!(read_notes(&f, root), None);
    }

    #[test]
    fn merge_save_preserves_external_notes_and_file_copy() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("review.json");
        let root = Path::new("/proj");

        // Initial save with n1 and n2.
        save_notes(&f, root, &[note("n1", "orig 1"), note("n2", "orig 2")], None, 100).unwrap();

        // External agent modifies n1, adds n3.
        let external = vec![note("n1", "agent edited 1"), note("n2", "orig 2"), note("n3", "from agent")];
        save_notes(&f, root, &external, None, 150).unwrap();

        // Session had seen {n1, n2}, deleted n2, added n4.
        let seen: HashSet<String> = ["n1", "n2", "n4"].into_iter().map(str::to_string).collect();
        let local = vec![note("n1", "orig 1"), note("n4", "local new")];
        save_notes(&f, root, &local, Some(&seen), 200).unwrap();

        let loaded = read_notes(&f, root).unwrap();
        let ids: Vec<&str> = loaded.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, vec!["n1", "n4", "n3"]);
        // File's copy wins for n1.
        assert_eq!(loaded[0].body, "agent edited 1");
    }

    #[test]
    fn empty_merged_deletes_project_key() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("review.json");
        let root = Path::new("/proj");
        save_notes(&f, root, &[note("n1", "x")], None, 100).unwrap();
        let seen: HashSet<String> = ["n1"].into_iter().map(str::to_string).collect();
        save_notes(&f, root, &[], Some(&seen), 200).unwrap();
        let raw: Value = serde_json::from_str(&fs::read_to_string(&f).unwrap()).unwrap();
        assert!(raw.as_object().unwrap().is_empty());
    }

    #[test]
    fn corrupt_file_backed_up_before_save() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("review.json");
        fs::write(&f, "corrupt!").unwrap();
        save_notes(&f, Path::new("/proj"), &[note("n1", "fresh")], None, 999).unwrap();
        let backup = d.path().join("review.json.corrupt-999");
        assert_eq!(fs::read_to_string(&backup).unwrap(), "corrupt!");
        assert_eq!(read_notes(&f, Path::new("/proj")).unwrap().len(), 1);
    }

    #[test]
    fn caps_at_twenty_projects() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("review.json");
        for i in 0..25u64 {
            save_notes(&f, Path::new(&format!("/p{i}")), &[note("n1", "b")], None, i + 1).unwrap();
        }
        let raw: Value = serde_json::from_str(&fs::read_to_string(&f).unwrap()).unwrap();
        let obj = raw.as_object().unwrap();
        assert_eq!(obj.len(), MAX_REVIEW_PROJECTS);
        assert!(obj.contains_key("/p24"));
        assert!(!obj.contains_key("/p0"));
    }

    #[test]
    fn unique_note_ids() {
        let mut set = HashSet::new();
        for _ in 0..100 {
            let id = new_note_id();
            assert!(id.starts_with("n-"));
            assert!(set.insert(id));
        }
    }

    #[test]
    fn watch_notes_notifies_on_rename() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("review.json");
        let (tx, rx) = mpsc::channel();
        let handle = watch_notes(&f, tx);
        assert!(handle.is_some());
        std::thread::sleep(Duration::from_millis(250));
        save_notes(&f, Path::new("/proj"), &[note("n1", "hi")], None, 100).unwrap();
        let mut got = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Ok(AppEvent::Bg(msg)) = rx.recv_timeout(Duration::from_millis(200))
                && matches!(*msg, BgMessage::ReviewChanged)
            {
                got = true;
                break;
            }
        }
        assert!(got, "expected BgMessage::ReviewChanged");
        drop(handle);
    }
}
