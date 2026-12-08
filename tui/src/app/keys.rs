//! druk's `ui/keys.ts`: the one table behind the help overlay, the key peek, the
//! status-bar hints and the welcome screen — with the user's rebinds folded in.

use std::collections::{BTreeMap, HashSet};

use crate::app::keymap::{BINDABLE, Keymap};
use crate::core::keybindings::alt_label;
use crate::types::{Action, HelpSection, Hint, KeyScope};

pub(crate) struct HintSpec {
    pub pane: &'static str,
    pub label: &'static str,
    pub rank: u8,
    pub key: Option<&'static str>,
}

pub(crate) struct WelcomeSpec {
    pub label: &'static str,
    pub rank: u8,
    pub key: Option<&'static str>,
}

pub(crate) struct KeyInfo {
    pub key: &'static str,
    pub label: &'static str,
    pub section: &'static str,
    /// `all`, `help`, `tree`, `editor`, `git`, `review`, `extensions`.
    pub where_: &'static str,
    pub ids: &'static [&'static str],
    pub hint: Option<HintSpec>,
    pub welcome: Option<WelcomeSpec>,
}

pub(crate) const KEYS: &[KeyInfo] = &[
    KeyInfo { key: "F1 · Ctrl+{ALT}+P", label: "Command palette (+ themes)", section: "General", where_: "all", ids: &["palette"], hint: Some(HintSpec{ pane: "all", label: "commands", rank: 0, key: Some("F1") }), welcome: Some(WelcomeSpec{ label: "Run any command", rank: 2, key: Some("F1") }) },
    KeyInfo { key: "Ctrl+K", label: "Peek at every key for this pane", section: "General", where_: "all", ids: &["peek"], hint: Some(HintSpec{ pane: "all", label: "keys", rank: 1, key: None }), welcome: Some(WelcomeSpec{ label: "Peek at every key", rank: 5, key: None }) },
    KeyInfo { key: "Ctrl+P · Ctrl+O", label: "Open file (fuzzy)", section: "General", where_: "all", ids: &["open"], hint: Some(HintSpec{ pane: "all", label: "open", rank: 8, key: Some("Ctrl+P") }), welcome: Some(WelcomeSpec{ label: "Open a file by name", rank: 1, key: Some("Ctrl+P") }) },
    KeyInfo { key: "Ctrl+G", label: "Go to line", section: "General", where_: "all", ids: &["goto"], hint: None, welcome: None },
    KeyInfo { key: "F12 / Ctrl+{ALT}+O", label: "Definition / file under cursor", section: "General", where_: "editor", ids: &["goto.definition", "goto.file"], hint: None, welcome: None },
    KeyInfo { key: "F8 / Ctrl+{ALT}+I", label: "Next problem / read it", section: "General", where_: "editor", ids: &["problems.next", "problems.detail"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+W", label: "Switch workspace", section: "General", where_: "help", ids: &["workspace.switch"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+Q", label: "Quit", section: "General", where_: "all", ids: &["quit"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+S", label: "Save file", section: "Editing", where_: "editor", ids: &["save"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+Z / Ctrl+Y", label: "Undo / redo", section: "Editing", where_: "editor", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+A", label: "Select all", section: "Editing", where_: "editor", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+B", label: "Line start · Ctrl+U deletes", section: "Editing", where_: "editor", ids: &["editor.lineStart"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+C", label: "Copy selection — quits if none", section: "Editing", where_: "all", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+X / Ctrl+V", label: "Cut / paste", section: "Editing", where_: "editor", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+/ · Ctrl+L", label: "Toggle comment", section: "Editing", where_: "editor", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "{ALT}+↑ / ↓", label: "Move line or selection", section: "Editing", where_: "editor", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "{ALT}+Shift+↑ / ↓", label: "Duplicate line or selection", section: "Editing", where_: "editor", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+D", label: "Delete line or selection", section: "Editing", where_: "editor", ids: &["editor.deleteLine"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+L", label: "Format document", section: "Editing", where_: "editor", ids: &["editor.format"], hint: None, welcome: None },
    KeyInfo { key: "Shift+Tab", label: "Outdent", section: "Editing", where_: "editor", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+Space", label: "Autocomplete (Tab accepts)", section: "Editing", where_: "editor", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+S / E", label: "Fold / unfold block at cursor", section: "Editing", where_: "editor", ids: &["editor.fold", "editor.unfold"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+F", label: "Find in file (Tab to replace)", section: "Search & replace", where_: "editor", ids: &["find.file"], hint: Some(HintSpec{ pane: "editor", label: "find", rank: 3, key: None }), welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+F", label: "Find in project", section: "Search & replace", where_: "all", ids: &["find.project"], hint: None, welcome: Some(WelcomeSpec{ label: "Search the project", rank: 3, key: None }) },
    KeyInfo { key: "Enter / Ctrl+A", label: "Replace this match / all (in replace)", section: "Search & replace", where_: "help", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+C / W / R", label: "Case / whole word / regex (in search)", section: "Search & replace", where_: "help", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+N", label: "New file", section: "Files & tabs", where_: "all", ids: &["file.new"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+N", label: "New folder", section: "Files & tabs", where_: "all", ids: &["file.newDir"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+C", label: "Copy path of this file", section: "Files & tabs", where_: "all", ids: &["file.copyPath"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+W", label: "Close tab", section: "Files & tabs", where_: "all", ids: &["tabs.close"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+T", label: "Reopen closed tab", section: "Files & tabs", where_: "all", ids: &["tabs.reopen"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+T", label: "Switch to open tab", section: "Files & tabs", where_: "all", ids: &["tabs.switch"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+← / →", label: "Previous / next tab", section: "Files & tabs", where_: "all", ids: &["tabs.prev", "tabs.next"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+Z / Y", label: "Go back / forward (← → on the strip)", section: "Files & tabs", where_: "all", ids: &["nav.back", "nav.forward"], hint: None, welcome: None },
    KeyInfo { key: "Enter", label: "Open file / toggle folder", section: "File tree", where_: "tree", ids: &[], hint: None, welcome: Some(WelcomeSpec{ label: "Open what the tree has selected", rank: 0, key: None }) },
    KeyInfo { key: "↑↓", label: "Move in tree / popup", section: "File tree", where_: "tree", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Shift+↑ / ↓", label: "Select a range (in tree)", section: "File tree", where_: "tree", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "→ / ←", label: "Expand / collapse ({ALT}: all)", section: "File tree", where_: "tree", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "h j k l", label: "Move / collapse / expand (vim mode)", section: "File tree", where_: "tree", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Space · PgUp/Dn", label: "Preview file, no tab · scroll it", section: "File tree", where_: "tree", ids: &[], hint: Some(HintSpec{ pane: "tree", label: "preview", rank: 3, key: Some("Space") }), welcome: None },
    KeyInfo { key: "a / A", label: "New file / folder (in tree)", section: "File tree", where_: "tree", ids: &[], hint: Some(HintSpec{ pane: "tree", label: "new", rank: 4, key: Some("a") }), welcome: None },
    KeyInfo { key: "r / d", label: "Rename / delete (in tree)", section: "File tree", where_: "tree", ids: &[], hint: Some(HintSpec{ pane: "tree", label: "rename", rank: 5, key: Some("r") }), welcome: None },
    KeyInfo { key: "x / c / p", label: "Cut / copy / paste here (in tree)", section: "File tree", where_: "tree", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "[ / ]", label: "Narrow / widen sidebar (in tree)", section: "File tree", where_: "tree", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "S", label: "Toggle sort: name / size (in tree)", section: "File tree", where_: "tree", ids: &["tree.toggleSort"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+V", label: "Servers panel (local / SSH)", section: "General", where_: "all", ids: &["view.servers"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+G", label: "Source control panel (git)", section: "Source control", where_: "all", ids: &["view.git"], hint: None, welcome: Some(WelcomeSpec{ label: "Review changes and commit", rank: 4, key: None }) },
    KeyInfo { key: "↑↓ · Enter · →←", label: "Diff a change · open it · fold", section: "Source control", where_: "git", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Space a c d p s b B P Esc", label: "Stage/commit/discard/push/sync/branch/compare/PR/back", section: "Source control", where_: "git", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+U / J", label: "Resolve conflict · next one", section: "Source control", where_: "editor", ids: &["git.conflictResolve", "git.conflictNext"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+A", label: "Note this line", section: "Review", where_: "all", ids: &["review.note"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+B", label: "Show / hide sidebar", section: "View", where_: "all", ids: &["view.sidebar"], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+M", label: "Markdown: rendered / source", section: "View", where_: "editor", ids: &["view.markdown"], hint: None, welcome: None },
    KeyInfo { key: "PgUp/Dn · Ctrl+D", label: "Scroll a page", section: "View", where_: "editor", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Tab / Shift+Tab", label: "Tree → editor · walk views", section: "View", where_: "all", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Esc", label: "Editor → tree", section: "View", where_: "editor", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "Ctrl+{ALT}+X", label: "Extensions panel", section: "Extensions", where_: "all", ids: &["view.extensions"], hint: None, welcome: None },
    KeyInfo { key: "Enter · →←", label: "On/off or install · fold", section: "Extensions", where_: "extensions", ids: &[], hint: None, welcome: None },
    KeyInfo { key: "/ · Bksp · u", label: "Find · uninstall · update", section: "Extensions", where_: "extensions", ids: &[], hint: None, welcome: None },
];

/// Pane-only hints (`Space stage`, …) — not in the help table.
const PANEL_HINTS: &[(&str, &str, &str, u8)] = &[
    ("Space", "stage", "git", 2),
    ("c", "commit", "git", 3),
    ("d", "discard", "git", 5),
    ("s", "sync", "git", 6),
    ("B", "compare", "git", 7),
    ("g", "graph", "git", 8),
    ("P", "pull request", "git", 9),
    ("/", "find", "extensions", 2),
    ("Enter", "install", "extensions", 3),
    ("u", "update", "extensions", 4),
];

const UNBOUND: &str = "—";

fn alt(s: &str) -> String {
    s.replace("{ALT}", alt_label())
}

pub(crate) fn scope_name(scope: KeyScope) -> &'static str {
    match scope {
        KeyScope::Tree => "tree",
        KeyScope::Editor => "editor",
        KeyScope::Git => "git",
        KeyScope::Review => "review",
        KeyScope::Extensions => "extensions",
    }
}

/// What the user changed: per bindable id, (display chord, label, changed).
pub(crate) struct Overrides {
    entries: Vec<(&'static str, String, &'static str, bool)>,
}

impl Overrides {
    pub fn new(keymap: &Keymap, custom: &BTreeMap<String, String>) -> Self {
        let entries = BINDABLE
            .iter()
            .map(|b| {
                (b.action.id(), keymap.display_for(b.action).to_string(), b.label, custom.contains_key(b.action.id()))
            })
            .collect();
        Overrides { entries }
    }

    fn get(&self, id: &str) -> Option<&(&'static str, String, &'static str, bool)> {
        self.entries.iter().find(|e| e.0 == id)
    }

    fn changed(&self, id: &str) -> bool {
        self.get(id).is_some_and(|e| e.3)
    }

    /// '' when unbound, None while the default stands.
    pub fn rebound(&self, id: &str) -> Option<String> {
        self.get(id).filter(|e| e.3).map(|e| e.1.clone())
    }
}

fn join_keys(spellings: &[String]) -> String {
    if spellings.len() == 1 {
        return spellings[0].clone();
    }
    let split: Vec<(String, String)> = spellings
        .iter()
        .map(|s| match s.rfind('+') {
            None => (String::new(), s.clone()),
            Some(at) => (s[..=at].to_string(), s[at + 1..].to_string()),
        })
        .collect();
    let prefix = &split[0].0;
    if !prefix.is_empty() && split.iter().all(|(p, _)| p == prefix) {
        return format!("{prefix}{}", split.iter().map(|(_, k)| k.as_str()).collect::<Vec<_>>().join(" / "));
    }
    spellings.join(" / ")
}

struct Entry {
    key: String,
    label: String,
    section: String,
    where_: &'static str,
    info: Option<&'static KeyInfo>,
}

fn display_key(info: &KeyInfo, ov: &Overrides) -> String {
    if !info.ids.iter().any(|id| ov.changed(id)) {
        return alt(info.key);
    }
    let spellings: Vec<String> = info
        .ids
        .iter()
        .map(|id| ov.get(id).map(|e| e.1.clone()).filter(|k| !k.is_empty()).unwrap_or_else(|| UNBOUND.into()))
        .collect();
    join_keys(&spellings)
}

fn entries(ov: &Overrides) -> Vec<Entry> {
    let advertised: HashSet<&str> = KEYS.iter().flat_map(|k| k.ids.iter().copied()).collect();
    let mut out: Vec<Entry> = KEYS
        .iter()
        .map(|info| Entry {
            key: display_key(info, ov),
            label: alt(info.label),
            section: info.section.to_string(),
            where_: info.where_,
            info: Some(info),
        })
        .collect();
    for (id, key, label, changed) in &ov.entries {
        if *changed && !key.is_empty() && !advertised.contains(id) {
            out.push(Entry {
                key: key.clone(),
                label: label.to_string(),
                section: "Custom keys".into(),
                where_: "all",
                info: None,
            });
        }
    }
    out
}

fn sections_of(rows: impl Iterator<Item = Entry>) -> Vec<HelpSection> {
    let mut out: Vec<HelpSection> = Vec::new();
    for e in rows {
        if out.last().map(|s| s.title.as_str()) != Some(e.section.as_str()) {
            out.push(HelpSection { title: e.section.clone(), rows: Vec::new() });
        }
        out.last_mut().expect("pushed").rows.push((e.key, e.label));
    }
    out
}

/// The whole table (help overlay).
pub(crate) fn help_sections(ov: &Overrides) -> Vec<HelpSection> {
    sections_of(entries(ov).into_iter())
}

/// Keys for one pane (`Ctrl+K` peek).
pub(crate) fn key_sections_for(scope: KeyScope, ov: &Overrides) -> Vec<HelpSection> {
    let pane = scope_name(scope);
    sections_of(entries(ov).into_iter().filter(|e| e.where_ == pane || e.where_ == "all"))
}

fn short_key(e: &Entry, short: Option<&str>, ov: &Overrides) -> String {
    let info = e.info.expect("table entry");
    if info.ids.iter().any(|id| ov.changed(id)) { e.key.clone() } else { short.map(alt).unwrap_or_else(|| e.key.clone()) }
}

/// Status-bar hints for a pane, rank order.
pub(crate) fn hints_for(scope: KeyScope, ov: &Overrides, extra: Vec<Hint>) -> Vec<Hint> {
    let pane = scope_name(scope);
    let mut out: Vec<Hint> = entries(ov)
        .iter()
        .filter_map(|e| {
            let h = e.info?.hint.as_ref()?;
            (h.pane == pane || h.pane == "all").then(|| Hint {
                key: short_key(e, h.key, ov),
                label: h.label.to_string(),
                action: e.info.and_then(|i| i.ids.first()).and_then(|id| Action::from_id(id)),
                rank: h.rank,
            })
        })
        .collect();
    out.extend(PANEL_HINTS.iter().filter(|h| h.2 == pane).map(|h| Hint {
        key: h.0.into(),
        label: h.1.into(),
        action: None,
        rank: h.3,
    }));
    out.extend(extra);
    out.sort_by_key(|h| h.rank);
    out
}

/// Welcome-screen rows, rank order.
pub(crate) fn welcome_keys(ov: &Overrides) -> Vec<(String, String)> {
    let mut rows: Vec<(u8, String, String)> = entries(ov)
        .iter()
        .filter_map(|e| {
            let w = e.info?.welcome.as_ref()?;
            Some((w.rank, short_key(e, w.key, ov), w.label.to_string()))
        })
        .collect();
    rows.sort_by_key(|r| r.0);
    rows.into_iter().map(|(_, k, l)| (k, l)).collect()
}
