//! The global keymap as data (druk's `BINDABLE`): which commands a chord can run, with
//! default chords. `config.keybindings` replaces a command's chords; custom bindings
//! claim keys before defaults, and between two custom bindings the earlier entry wins.
//! Pane keys (tree `a r d x c p`, git `Space a c d p s b B g P`, …) are *not* here —
//! they are bare letters read only after global chords had their turn.
use std::collections::{BTreeMap, HashMap, HashSet};

use crossterm::event::KeyEvent;

use crate::core::keybindings::{alt_label, binding_problem, chord_id, format_chord, matches, parse_chord};
use crate::types::{Action, KeyChord};

/// `ALT` in chord strings is spelled `Alt`; `core::keybindings::parse_chord` accepts
/// `Opt` too, and display uses `core::keybindings::alt_label()`.
#[derive(Debug, Clone, Copy)]
pub struct Bindable {
    pub action: Action,
    pub label: &'static str,
    /// Chords menus advertise.
    pub defaults: &'static [&'static str],
    /// Extra spellings terminals need (not advertised).
    pub also: &'static [&'static str],
}

const fn b(
    action: Action,
    label: &'static str,
    defaults: &'static [&'static str],
    also: &'static [&'static str],
) -> Bindable {
    Bindable { action, label, defaults, also }
}

/// Order is precedence between two custom bindings.
pub const BINDABLE: &[Bindable] = &[
    b(Action::Palette, "Command palette", &["F1", "Ctrl+Alt+P"], &[]),
    b(Action::Peek, "Peek at every key", &["Ctrl+K"], &[]),
    b(Action::Open, "Open file…", &["Ctrl+P", "Ctrl+O"], &["Ctrl+Alt+F"]),
    b(Action::Save, "Save file", &["Ctrl+S"], &[]),
    b(Action::SaveAll, "Save all", &[], &[]),
    b(Action::SaveWithoutFormatting, "Save without formatting", &[], &[]),
    b(Action::Goto, "Go to line…", &["Ctrl+G"], &[]),
    b(Action::GotoDefinition, "Go to definition", &["F12"], &[]),
    b(Action::GotoReferences, "Find references", &[], &[]),
    b(Action::GotoImplementation, "Go to implementation", &[], &[]),
    b(Action::GotoTypeDefinition, "Go to type definition", &[], &[]),
    b(Action::GotoSymbol, "Go to symbol in file", &[], &[]),
    b(Action::GotoCalls, "Peek calls", &["Ctrl+Alt+H"], &[]),
    b(Action::GotoHover, "Show documentation at cursor", &["Ctrl+Alt+K"], &[]),
    b(Action::GotoWorkspaceSymbol, "Go to symbol in project", &[], &[]),
    b(Action::GotoFile, "Open file under cursor", &["Ctrl+Alt+O"], &[]),
    b(Action::FindFile, "Find in current file", &["Ctrl+F"], &[]),
    // Ctrl+R is vim's redo in normal mode, so it is never the advertised chord.
    b(Action::FindProject, "Find in project", &[], &["Ctrl+R"]),
    b(Action::FindReplace, "Replace in current file", &[], &[]),
    b(Action::FindReplaceProject, "Replace in project", &[], &[]),
    b(Action::FileNew, "New file", &["Ctrl+N"], &[]),
    b(Action::FileNewDir, "New folder", &["Ctrl+Alt+N"], &[]),
    b(Action::FileCopyPath, "Copy path", &["Ctrl+Alt+C"], &[]),
    b(Action::FileCopyRelativePath, "Copy relative path", &[], &[]),
    b(Action::TabsClose, "Close tab", &["Ctrl+W"], &[]),
    b(Action::TabsReopen, "Reopen closed tab", &["Ctrl+Alt+T"], &[]),
    b(Action::TabsSwitch, "Switch to open tab", &["Ctrl+T"], &["Ctrl+Up"]),
    // No bare Ctrl+←/→: that is word motion.
    b(Action::TabsPrev, "Previous tab", &["Ctrl+Alt+Left"], &["Ctrl+PgUp"]),
    b(Action::TabsNext, "Next tab", &["Ctrl+Alt+Right"], &["Ctrl+PgDn"]),
    b(Action::NavBack, "Go back", &["Ctrl+Alt+Z"], &[]),
    b(Action::NavForward, "Go forward", &["Ctrl+Alt+Y"], &[]),
    b(Action::TabsCloseOthers, "Close other tabs", &[], &[]),
    b(Action::TabsCloseAll, "Close all tabs", &[], &[]),
    b(Action::EditorLineStart, "Go to beginning of line", &["Ctrl+Alt+B"], &[]),
    b(Action::EditorDeleteLine, "Delete line", &["Ctrl+Alt+D"], &[]),
    b(Action::EditorFormat, "Format document", &["Ctrl+Alt+L"], &[]),
    b(Action::EditorFormatOpen, "Format open files", &[], &[]),
    b(Action::EditorFold, "Fold block at cursor", &["Ctrl+Alt+S"], &[]),
    b(Action::EditorUnfold, "Unfold block at cursor", &["Ctrl+Alt+E"], &[]),
    b(Action::EditorFoldAll, "Fold everything", &[], &[]),
    b(Action::EditorUnfoldAll, "Unfold everything", &[], &[]),
    b(Action::ViewSidebar, "Show / hide sidebar", &["Ctrl+B"], &[]),
    b(Action::ViewGit, "Source control panel", &["Ctrl+Alt+G"], &[]),
    b(Action::ViewExtensions, "Extensions panel", &["Ctrl+Alt+X"], &[]),
    b(Action::ViewServers, "Servers panel", &["Ctrl+Alt+V"], &[]),
    b(Action::SwitchServer, "Switch server…", &[], &[]),
    b(Action::TreeToggleSort, "Toggle tree sort (name / size)", &[], &[]),
    b(Action::ViewCollapse, "Collapse folders in sidebar", &[], &[]),
    b(Action::TreeOpenBelow, "Expand folder and its subfolders", &[], &[]),
    b(Action::TreeCloseBelow, "Collapse folder and its subfolders", &[], &[]),
    b(Action::ViewMarkdown, "Markdown: rendered / source", &["Ctrl+Alt+M"], &[]),
    b(Action::ViewWrap, "Toggle word wrap", &[], &[]),
    b(Action::ViewSidebarPosition, "Toggle sidebar position", &[], &[]),
    b(Action::ViewPreview, "Preview file (no tab)", &[], &[]),
    b(Action::ViewFocus, "Focus tree / editor", &[], &[]),
    b(Action::GitDiffFile, "Diff current file", &[], &[]),
    b(Action::GitDiffAll, "Show all changes", &[], &[]),
    b(Action::GitDiffLayout, "Toggle diff layout", &[], &[]),
    b(Action::GitCommit, "Commit…", &[], &[]),
    b(Action::GitStage, "Stage / unstage selection", &[], &[]),
    b(Action::GitDiscard, "Discard changes", &[], &[]),
    b(Action::GitPush, "Push", &[], &[]),
    b(Action::GitCompare, "Show branch diff", &[], &[]),
    b(Action::GitGraph, "Commit graph", &[], &[]),
    b(Action::GitOpenCommitWeb, "Open commit on remote", &[], &[]),
    b(Action::GitPullRequest, "Open pull request", &[], &[]),
    b(Action::GitConflictResolve, "Resolve conflict at cursor", &["Ctrl+Alt+U"], &[]),
    b(Action::GitConflictNext, "Next conflict", &["Ctrl+Alt+J"], &[]),
    b(Action::GitConflictPrev, "Previous conflict", &[], &[]),
    b(Action::GitAcceptOurs, "Accept current change (ours)", &[], &[]),
    b(Action::GitAcceptTheirs, "Accept incoming change (theirs)", &[], &[]),
    b(Action::GitAcceptBoth, "Accept both changes", &[], &[]),
    b(Action::ReviewNote, "Note this line for a review", &["Ctrl+Alt+A"], &[]),
    b(Action::ProblemsList, "List problems", &[], &[]),
    b(Action::ProblemsDetail, "Show problem at cursor", &["Ctrl+Alt+I"], &[]),
    b(Action::ProblemsNext, "Next problem", &["F8"], &[]),
    // Shift and Alt share the secondary bucket, so this also answers Shift+F8.
    b(Action::ProblemsPrev, "Previous problem", &["Alt+F8"], &[]),
    b(Action::ProblemsRestart, "Restart language servers", &[], &[]),
    b(Action::WorkspaceSwitch, "Switch workspace…", &["Ctrl+Alt+W"], &[]),
    b(Action::WorkspaceOpen, "Open folder…", &[], &[]),
    b(Action::Settings, "Settings", &[], &[]),
    b(Action::Help, "Keyboard shortcuts", &[], &[]),
    b(Action::Quit, "Quit", &["Ctrl+Q"], &[]),
];

/// The effective keymap after applying `config.keybindings`.
#[derive(Debug, Clone, Default)]
pub struct Keymap {
    /// In `BINDABLE` order.
    pub chords: Vec<(Action, Vec<KeyChord>)>,
    /// Advertised spelling per action (`Ctrl+S`, `F1 · Ctrl+Opt+P`, "" when unbound).
    pub display: Vec<(Action, String)>,
    /// (chord, winner label, loser label, loser was a custom binding).
    pub conflicts: Vec<(String, String, String, bool)>,
    /// (action id, value, reason) for values that are not usable chords.
    pub invalid: Vec<(String, String, String)>,
}

const UNBOUND_WORDS: [&str; 4] = ["none", "off", "unbound", "-"];

/// `""`, `none`, `off`, `unbound`, `-` (any case) unbind a command.
pub fn is_unbound(value: &str) -> bool {
    let v = value.trim().to_lowercase();
    v.is_empty() || UNBOUND_WORDS.contains(&v.as_str())
}

/// The `BINDABLE` entry for an action (None for palette-only actions).
pub fn bindable(action: Action) -> Option<&'static Bindable> {
    BINDABLE.iter().find(|b| b.action == action)
}

fn chords_of(spellings: &[&str]) -> Vec<KeyChord> {
    spellings.iter().filter_map(|s| parse_chord(s)).collect()
}

/// The defaults as menus advertise them (`F1 · Ctrl+Opt+P`).
pub fn default_display(spec: &Bindable) -> String {
    chords_of(spec.defaults).iter().map(|c| format_chord(c, alt_label())).collect::<Vec<_>>().join(" · ")
}

impl Keymap {
    /// druk's `resolveKeymap`: custom bindings replace a command's chords, claim keys
    /// first (earlier entry wins between two custom ones), and losers are reported.
    pub fn resolve(custom: &BTreeMap<String, String>) -> Keymap {
        let alt = alt_label();
        let mut chords: HashMap<Action, Vec<KeyChord>> = HashMap::new();
        let mut custom_ids: HashSet<Action> = HashSet::new();
        let mut invalid = Vec::new();
        for spec in BINDABLE {
            let Some(raw) = custom.get(spec.action.id()) else { continue };
            if is_unbound(raw) {
                chords.insert(spec.action, Vec::new());
                custom_ids.insert(spec.action);
                continue;
            }
            match parse_chord(raw.trim()) {
                None => invalid.push((
                    spec.action.id().to_string(),
                    raw.trim().to_string(),
                    format!("not a key chord — try Ctrl+{alt}+K or F5"),
                )),
                Some(chord) => match binding_problem(&chord) {
                    Some(reason) => {
                        invalid.push((spec.action.id().to_string(), raw.trim().to_string(), reason))
                    }
                    None => {
                        chords.insert(spec.action, vec![chord]);
                        custom_ids.insert(spec.action);
                    }
                },
            }
        }
        for spec in BINDABLE {
            chords.entry(spec.action).or_insert_with(|| {
                let mut all = chords_of(spec.defaults);
                all.extend(chords_of(spec.also));
                all
            });
        }
        let mut owner: HashMap<String, &Bindable> = HashMap::new();
        let mut conflicts = Vec::new();
        for pass in [true, false] {
            for spec in BINDABLE {
                if custom_ids.contains(&spec.action) != pass {
                    continue;
                }
                let mut kept = Vec::new();
                for chord in chords.get(&spec.action).cloned().unwrap_or_default() {
                    let id = chord_id(&chord);
                    match owner.get(&id) {
                        None => {
                            owner.insert(id, spec);
                            kept.push(chord);
                        }
                        Some(held) => conflicts.push((
                            format_chord(&chord, alt),
                            held.label.to_string(),
                            spec.label.to_string(),
                            pass,
                        )),
                    }
                }
                chords.insert(spec.action, kept);
            }
        }
        let mut out_chords = Vec::new();
        let mut display = Vec::new();
        for spec in BINDABLE {
            let list = chords.remove(&spec.action).unwrap_or_default();
            let advertised: HashSet<String> = chords_of(spec.defaults).iter().map(chord_id).collect();
            let shown: Vec<String> = list
                .iter()
                .filter(|c| custom_ids.contains(&spec.action) || advertised.contains(&chord_id(c)))
                .map(|c| format_chord(c, alt))
                .collect();
            display.push((spec.action, shown.join(" · ")));
            out_chords.push((spec.action, list));
        }
        Keymap { chords: out_chords, display, conflicts, invalid }
    }

    /// The first action (in `BINDABLE` order) one of whose chords `event` presses.
    pub fn match_key(&self, event: &KeyEvent) -> Option<Action> {
        self.chords.iter().find(|(_, cs)| cs.iter().any(|c| matches(c, event))).map(|(a, _)| *a)
    }

    /// Advertised chord text for an action ("" when unbound or palette-only).
    pub fn display_for(&self, action: Action) -> &str {
        self.display.iter().find(|(a, _)| *a == action).map(|(_, s)| s.as_str()).unwrap_or("")
    }

    /// Was `action` rebound (or unbound) by the user? Then menus show `display_for`.
    pub fn is_custom(&self, action: Action, custom: &BTreeMap<String, String>) -> bool {
        bindable(action).is_some() && custom.contains_key(action.id())
    }

    /// One-line warnings for the status bar after a (re)load.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (id, value, reason) in &self.invalid {
            out.push(format!("keybindings.{id}: \"{value}\" — {reason}"));
        }
        for (key, winner, loser, rejected) in &self.conflicts {
            if *rejected {
                out.push(format!("{key} is bound to both {winner} and {loser} — {winner} wins"));
            }
        }
        out
    }
}
