//! Exhaustive `Action` dispatcher, clipboard/OSC52 helper, settings controller,
//! merge-conflict resolver, and LSP request triggers.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::app::panes::follow_scroll;
use crate::app::settings::{self, SettingsCtx};
use crate::app::state::*;
use crate::core;
use crate::types::*;

/// Scan a document for git merge conflict blocks: `(ours_start, separator, theirs_end)`.
pub(crate) fn find_conflicts(lines: &[&str]) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].starts_with("<<<<<<<") {
            let start = i;
            let mut sep = None;
            let mut end = None;
            let mut j = i + 1;
            while j < lines.len() {
                if lines[j].starts_with("=======") && sep.is_none() {
                    sep = Some(j);
                } else if lines[j].starts_with(">>>>>>>") {
                    end = Some(j);
                    break;
                }
                j += 1;
            }
            if let (Some(s), Some(e)) = (sep, end) {
                out.push((start, s, e));
                i = e + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Extract a file path (and optional `:line[:col]`) around the cursor column on `line`.
fn path_token_at(line: &str, col: usize) -> Option<(String, Option<usize>, Option<usize>)> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let idx = col.min(chars.len().saturating_sub(1));
    let is_path_char = |c: char| {
        c.is_alphanumeric() || matches!(c, '/' | '\\' | '.' | '_' | '-' | '~' | ':' | '@')
    };
    if !is_path_char(chars[idx]) {
        return None;
    }
    let mut start = idx;
    while start > 0 && is_path_char(chars[start - 1]) {
        start -= 1;
    }
    let mut end = idx + 1;
    while end < chars.len() && is_path_char(chars[end]) {
        end += 1;
    }
    let raw: String = chars[start..end].iter().collect();
    let trimmed = raw.trim_matches(|c| matches!(c, ':' | '.' | ',' | ';'));
    if trimmed.is_empty() {
        return None;
    }
    // Check optional :line or :line:col suffix.
    let mut parts = trimmed.rsplitn(3, ':');
    let p1 = parts.next();
    let p2 = parts.next();
    let p3 = parts.next();
    if let (Some(a), Some(b), Some(base)) = (p1, p2, p3)
        && let (Ok(c), Ok(l)) = (a.parse::<usize>(), b.parse::<usize>())
    {
        return Some((base.to_string(), Some(l.saturating_sub(1)), Some(c.saturating_sub(1))));
    }
    if let (Some(a), Some(base)) = (p1, p2)
        && p3.is_none()
        && let Ok(l) = a.parse::<usize>()
    {
        return Some((base.to_string(), Some(l.saturating_sub(1)), None));
    }
    Some((trimmed.to_string(), None, None))
}

impl App {
    pub(crate) fn copy_text(&mut self, text: &str) {
        let _ = core::clipboard::copy(text);
        self.osc52 = Some(core::clipboard::osc52(text));
    }

    pub(crate) fn schedule_lsp_change(&mut self) {
        if self.lsp.is_some() {
            self.lsp_change_due = Some(Instant::now() + Duration::from_millis(120));
        }
    }

    pub(crate) fn flush_lsp_changes(&mut self) {
        self.lsp_change_due = None;
        let Some(lsp) = self.lsp.as_mut() else { return };
        for (path, buf) in self.buffers.iter_mut() {
            let v = buf.doc.version();
            if buf.lsp_version != v {
                lsp.change(path, &buf.doc.text());
                buf.lsp_version = v;
            }
        }
    }

    /// Execute any `Action`.
    pub fn dispatch(&mut self, action: Action) {
        match action {
            // ── Palette & Peek ──
            Action::Palette => self.open_palette(),
            Action::Peek => {
                self.peek = !self.peek;
            }

            // ── File open / save / nav ──
            Action::Open => self.open_file_picker(),
            Action::Save => self.save_active(true),
            Action::SaveAll => {
                self.save_all(false);
            }
            Action::SaveWithoutFormatting => self.save_active(false),
            Action::Goto => {
                if self.active_buffer().is_none() {
                    self.warn("Open a file first");
                    return;
                }
                self.push_prompt(PromptKind::GotoLine, "Go to line", "", "line or line:col");
            }

            // ── LSP & Goto ──
            Action::GotoDefinition => self.lsp_request_locations("definition"),
            Action::GotoReferences => self.lsp_request_locations("references"),
            Action::GotoImplementation => self.lsp_request_locations("implementation"),
            Action::GotoTypeDefinition => self.lsp_request_locations("typeDefinition"),
            Action::GotoSymbol => self.lsp_request_locations("documentSymbol"),
            Action::GotoCalls => self.lsp_request_locations("references"),
            Action::GotoHover => self.lsp_request_hover(),
            Action::GotoWorkspaceSymbol => {
                self.push_prompt(PromptKind::WorkspaceSymbol, "Go to symbol in project", "", "Symbol name…");
            }
            Action::GotoFile => self.open_file_under_cursor(),

            // ── Search & Replace ──
            Action::FindFile => {
                if self.active_buffer().is_some() {
                    self.open_search(SearchScope::File, false);
                } else {
                    self.open_file_picker();
                }
            }
            Action::FindProject => self.open_search(SearchScope::Project, false),
            Action::FindReplace => self.open_search(SearchScope::File, true),
            Action::FindReplaceProject => self.open_search(SearchScope::Project, true),

            // ── File operations ──
            Action::FileNew => {
                let dir = self.target_dir();
                self.push_prompt(PromptKind::NewFile(dir), "New file", "", "path/to/file.rs");
            }
            Action::FileNewDir => {
                let dir = self.target_dir();
                self.push_prompt(PromptKind::NewFolder(dir), "New folder", "", "folder-name");
            }
            Action::FileRename => {
                let target = if self.focus == Focus::Tree {
                    self.selected_node().map(|n| n.path.clone())
                } else {
                    self.active_path().cloned()
                };
                if let Some(p) = target {
                    let name = basename(&p);
                    self.push_prompt(PromptKind::Rename(p), "Rename", &name, "New name");
                } else {
                    self.warn("Nothing selected to rename");
                }
            }
            Action::FileCut => self.tree_take_for_paste(true),
            Action::FileCopy => self.tree_take_for_paste(false),
            Action::FilePaste => self.tree_paste(),
            Action::FileCopyPath => {
                let target = if self.focus == Focus::Tree {
                    self.selected_node().map(|n| n.path.clone())
                } else {
                    self.active_path().cloned()
                };
                if let Some(p) = target {
                    let s = p.to_string_lossy().into_owned();
                    self.copy_text(&s);
                    self.say(format!("Copied {s}"));
                } else {
                    self.warn("No file to copy path of");
                }
            }
            Action::FileCopyRelativePath => {
                let target = if self.focus == Focus::Tree {
                    self.selected_node().map(|n| n.path.clone())
                } else {
                    self.active_path().cloned()
                };
                if let Some(p) = target {
                    let rel = self.rel(&p);
                    self.copy_text(&rel);
                    self.say(format!("Copied {rel}"));
                } else {
                    self.warn("No file to copy path of");
                }
            }
            Action::FileDelete => {
                let targets = if self.focus == Focus::Tree {
                    self.action_targets()
                } else {
                    self.active_path().cloned().into_iter().collect()
                };
                if targets.is_empty() {
                    self.warn("Nothing selected to delete");
                    return;
                }
                let msg = if targets.len() == 1 {
                    format!("Delete \"{}\" permanently?", basename(&targets[0]))
                } else {
                    format!("Delete {} permanently?", plural(targets.len(), "item"))
                };
                self.push_confirm(ConfirmKind::Delete(targets), "Delete", &msg, "delete", true);
            }

            // ── Tabs & Navigation ──
            Action::TabsClose => {
                if let Some(id) = self.active.clone() {
                    self.close_tab(&id, false);
                }
            }
            Action::TabsReopen => self.reopen_tab(),
            Action::TabsSwitch => self.open_tab_picker(),
            Action::TabsPrev => self.switch_tab(-1),
            Action::TabsNext => self.switch_tab(1),
            Action::NavBack => self.nav(true),
            Action::NavForward => self.nav(false),
            Action::TabsCloseOthers => {
                let active = self.active.clone();
                let others: Vec<TabId> = self.tabs.iter().filter(|t| Some(*t) != active.as_ref()).cloned().collect();
                if others.is_empty() {
                    self.say("No other tabs");
                } else {
                    self.close_tabs(others, "Closed other tabs");
                }
            }
            Action::TabsCloseAll => {
                let all = self.tabs.clone();
                if all.is_empty() {
                    self.say("No open tabs");
                } else {
                    self.close_tabs(all, "Closed all tabs");
                }
            }

            // ── Editing ──
            Action::Undo => self.apply_editor_cmd(EditCommand::Undo),
            Action::Redo => self.apply_editor_cmd(EditCommand::Redo),
            Action::EditorLineStart => {
                self.apply_editor_cmd(EditCommand::Move { motion: Motion::LineStart, extend: false });
            }
            Action::EditorDeleteLine => self.apply_editor_cmd(EditCommand::DeleteLines),
            Action::EditorToggleComment => {
                let comment = self
                    .active_buffer()
                    .and_then(|b| b.lang.line_comment.clone())
                    .unwrap_or_else(|| "//".into());
                self.apply_editor_cmd(EditCommand::ToggleComment { line_comment: comment });
            }
            Action::EditorMoveLineUp => self.apply_editor_cmd(EditCommand::MoveLines { up: true }),
            Action::EditorMoveLineDown => self.apply_editor_cmd(EditCommand::MoveLines { up: false }),
            Action::EditorDuplicateLine => self.apply_editor_cmd(EditCommand::DuplicateLines { up: false }),
            Action::EditorFormat => {
                if let Some(path) = self.active_path().cloned() {
                    if self.buffers.get(&path).is_some_and(|b| b.dirty()) {
                        self.write_buffer(&path, false, true);
                    }
                    self.run_formatter(&path, true);
                }
            }
            Action::EditorFormatOpen => {
                let paths: Vec<PathBuf> = self
                    .tabs
                    .iter()
                    .filter_map(|t| match t {
                        TabId::File(p) => Some(p.clone()),
                        _ => None,
                    })
                    .collect();
                let mut ran = 0usize;
                for p in paths {
                    if self.buffers.get(&p).is_some_and(|b| b.dirty()) {
                        self.write_buffer(&p, false, true);
                    }
                    if self.run_formatter(&p, false) {
                        ran += 1;
                    }
                }
                if ran == 0 {
                    self.warn("No formatter configured for open files");
                } else {
                    self.say(format!("Formatting {}", plural(ran, "file")));
                }
            }
            Action::EditorComplete => self.lsp_request_completion(),
            Action::EditorFold => {
                let tab_size = self.config.tab_size;
                let folded = self.active_buffer_mut().is_some_and(|b| b.doc.fold_at_cursor(tab_size));
                if folded {
                    self.bump_deco();
                } else if self.active_buffer().is_some() {
                    self.say("Nothing foldable at cursor");
                }
            }
            Action::EditorUnfold => {
                if let Some(buf) = self.active_buffer_mut() {
                    buf.doc.unfold_at_cursor();
                    self.bump_deco();
                }
            }
            Action::EditorFoldAll => {
                let tab_size = self.config.tab_size;
                if let Some(buf) = self.active_buffer_mut() {
                    buf.doc.fold_all(tab_size);
                    self.bump_deco();
                }
            }
            Action::EditorUnfoldAll => {
                if let Some(buf) = self.active_buffer_mut() {
                    buf.doc.unfold_all();
                    self.bump_deco();
                }
            }

            // ── View & Sidebar ──
            Action::ViewSidebar => self.toggle_sidebar(),
            Action::ViewGit => self.toggle_sidebar_view(SidebarView::Git),
            Action::ViewReview => {}
            Action::ViewExtensions => self.toggle_sidebar_view(SidebarView::Extensions),
            Action::ViewCollapse => match self.sidebar_view {
                SidebarView::Files => self.tree_collapse_all(),
                SidebarView::Git => self.git_collapse_all(),
                SidebarView::Extensions => {
                    self.ext.collapsed.insert("Installed".into());
                    self.ext.collapsed.insert("Built-in".into());
                }
                SidebarView::Servers => {}
            },
            Action::TreeOpenBelow => self.tree_open_below(),
            Action::TreeCloseBelow => self.tree_close_below(),
            Action::ViewMarkdown => self.toggle_rendered(),
            Action::ViewWrap => {
                let next = !self.config.wrap;
                self.patch_user("wrap", serde_json::json!(next));
                self.say(if next { "Word wrap on" } else { "Word wrap off" });
            }
            Action::ViewSidebarPosition => {
                let next = match self.config.sidebar_position {
                    SidebarPosition::Left => "right",
                    SidebarPosition::Right => "left",
                };
                self.patch_user("sidebarPosition", serde_json::json!(next));
                self.say(format!("Sidebar moved to {next}"));
            }
            Action::ViewPreview => self.preview_toggle(),
            Action::ViewFocus => {
                if self.focus == Focus::Tree {
                    self.focus = Focus::Editor;
                } else {
                    self.sidebar_visible = true;
                    self.focus = Focus::Tree;
                }
            }

            // ── Git ──
            Action::GitDiffFile => {
                let Some(path) = self.active_path().cloned() else {
                    self.warn("Open a file to diff it");
                    return;
                };
                self.open_diff_page(PageKind::AllChanges, DiffSource::Working(Some(vec![path])), None);
            }
            Action::GitDiffAll => {
                self.open_diff_page(PageKind::AllChanges, DiffSource::Working(None), None);
            }
            Action::GitDiffLayout => {
                let cur_default = self.resolved_diff_layout();
                if let Some(kind) = self.active_page()
                    && let Some(page) = self.diff_pages.get_mut(&kind)
                {
                    let cur = page.layout.unwrap_or(cur_default);
                    let next = match cur {
                        DiffLayout::Inline => DiffLayout::Split,
                        DiffLayout::Split => DiffLayout::Inline,
                    };
                    page.layout = Some(next);
                    self.rebuild_diff_rows(kind);
                    self.say(match next {
                        DiffLayout::Inline => "Diff layout: inline",
                        DiffLayout::Split => "Diff layout: side-by-side",
                    });
                } else {
                    let next = match self.config.diff_view {
                        DiffViewMode::Split => "inline",
                        _ => "split",
                    };
                    self.patch_user("diffView", serde_json::json!(next));
                    self.say(format!("Diff layout: {next}"));
                }
            }
            Action::GitCommit => {
                self.push_prompt(
                    PromptKind::Commit { amend: false, then: CommitThen::Nothing },
                    "Commit message",
                    &self.git.message.value.clone(),
                    "Summary of changes…",
                );
            }
            Action::GitCommitPush => {
                self.push_prompt(
                    PromptKind::Commit { amend: false, then: CommitThen::Push },
                    "Commit & push",
                    &self.git.message.value.clone(),
                    "Summary of changes…",
                );
            }
            Action::GitCommitSync => {
                self.push_prompt(
                    PromptKind::Commit { amend: false, then: CommitThen::Sync },
                    "Commit & sync",
                    &self.git.message.value.clone(),
                    "Summary of changes…",
                );
            }
            Action::GitCommitAmend => {
                self.push_prompt(
                    PromptKind::Commit { amend: true, then: CommitThen::Nothing },
                    "Amend last commit",
                    &self.git.message.value.clone(),
                    "New commit message…",
                );
            }
            Action::GitUndoCommit => {
                self.push_confirm(
                    ConfirmKind::UndoCommit,
                    "Undo last commit",
                    "Soft-reset HEAD~1 and keep changes staged?",
                    "undo commit",
                    false,
                );
            }
            Action::GitStage => self.git_toggle_stage(),
            Action::GitDiscard => self.git_discard_prompt(),
            Action::GitPush => {
                let root = self.root.clone();
                if let Some(host) = self.remote_host().map(str::to_string) {
                    self.git_run_op("Pushing", move || core::remote::git_run(&host, &root, &["push"]));
                } else {
                    self.git_run_op("Pushing", move || core::git::push(&root));
                }
            }
            Action::GitFetch => {
                let root = self.root.clone();
                if let Some(host) = self.remote_host().map(str::to_string) {
                    self.git_run_op("Fetching", move || core::remote::git_run(&host, &root, &["fetch"]));
                } else {
                    self.git_run_op("Fetching", move || core::git::fetch(&root));
                }
            }
            Action::GitPull => {
                let root = self.root.clone();
                if let Some(host) = self.remote_host().map(str::to_string) {
                    self.git_run_op("Pulling", move || core::remote::git_run(&host, &root, &["pull", "--ff-only"]));
                } else {
                    self.git_run_op("Pulling", move || core::git::pull(&root));
                }
            }
            Action::GitSync => {
                let root = self.root.clone();
                if let Some(host) = self.remote_host().map(str::to_string) {
                    self.git_run_op("Syncing", move || {
                        core::remote::git_run(&host, &root, &["pull", "--ff-only"])?;
                        core::remote::git_run(&host, &root, &["push"])
                    });
                } else {
                    self.git_run_op("Syncing", move || core::git::sync(&root));
                }
            }
            Action::GitCompare => {
                if let Some(base) = self.git_compare_base.clone() {
                    self.open_diff_page(PageKind::Compare, DiffSource::Compare(base), None);
                } else {
                    self.open_branch_picker(ListPurpose::CompareBase, "Compare against branch");
                }
            }
            Action::GitCompareBranch => {
                self.open_branch_picker(ListPurpose::CompareBase, "Compare against branch");
            }
            Action::GitCompareHead => {
                self.git_compare_base = None;
                self.open_diff_page(PageKind::AllChanges, DiffSource::Working(None), None);
            }
            Action::GitGraph => self.open_commit_graph(),
            Action::GitOpenCommitWeb => {
                let oid = match self.active_page() {
                    Some(PageKind::Graph) => self.graph.rows.get(self.graph.cursor).map(|r| r.oid.clone()),
                    Some(PageKind::Commit) => self.diff_pages.get(&PageKind::Commit).and_then(|p| match &p.source {
                        DiffSource::Commit(o) => Some(o.clone()),
                        _ => None,
                    }),
                    _ => None,
                };
                if let Some(oid) = oid {
                    if let Some(url) = core::git::commit_web_url(&self.root, &oid) {
                        match core::git::open_url(&url) {
                            Ok(_) => self.say(format!("Opened {url}")),
                            Err(e) => self.error(e),
                        }
                    } else {
                        self.warn("Could not determine remote commit URL");
                    }
                } else {
                    self.warn("Open the commit graph or a commit diff first");
                }
            }
            Action::GitPullRequest => {
                let req = self.next_request();
                self.req.pr = req;
                self.set_busy("Loading pull request");
                let root = self.root.clone();
                self.spawn(move || Some(BgMessage::PullRequest { request: req, result: core::git::pull_request(&root) }));
            }
            Action::GitOpenPullRequestWeb => {
                if let Some(pr) = &self.last_pr {
                    let url = pr.url.clone();
                    match core::git::open_url(&url) {
                        Ok(_) => self.say(format!("Opened {url}")),
                        Err(e) => self.error(e),
                    }
                } else {
                    self.warn("Open a pull request first");
                }
            }
            Action::GitStash => {
                let root = self.root.clone();
                self.git_run_op("Stashing", move || core::git::stash(&root));
            }
            Action::GitStashPop => {
                let root = self.root.clone();
                self.git_run_op("Popping stash", move || core::git::stash_pop(&root));
            }
            Action::GitStashes => {
                let entries: Vec<ListEntry> = core::git::stashes(&self.root)
                    .into_iter()
                    .map(|s| ListEntry {
                        item: ListItem {
                            label: s.message,
                            detail: s.reference.clone(),
                            hint: String::new(),
                            checked: false,
                            has_children: false,
                            matched: Vec::new(),
                        },
                        payload: Payload::Text(s.reference),
                    })
                    .collect();
                self.open_list(ListKind::Stashes, ListPurpose::Stashes, "Stashes", entries, "No stashes");
            }
            Action::GitFileHistory => {
                let Some(path) = self.active_path().cloned() else {
                    self.warn("Open a file to view its history");
                    return;
                };
                let entries: Vec<ListEntry> = core::git::file_history(&self.root, &path, 100)
                    .into_iter()
                    .map(|(oid, subject)| ListEntry {
                        item: ListItem {
                            label: subject,
                            detail: oid.chars().take(8).collect(),
                            hint: String::new(),
                            checked: false,
                            has_children: false,
                            matched: Vec::new(),
                        },
                        payload: Payload::Text(oid),
                    })
                    .collect();
                self.open_list(
                    ListKind::Generic,
                    ListPurpose::FileHistory,
                    &format!("History: {}", basename(&path)),
                    entries,
                    "No commits for this file",
                );
            }
            Action::GitTagCreate => {
                self.push_prompt(PromptKind::NewTag, "Create tag", "", "v1.0.0");
            }
            Action::GitTagDelete => {
                let out = std::process::Command::new("git")
                    .args(["tag", "--sort=-creatordate"])
                    .current_dir(&self.root)
                    .output();
                let entries: Vec<ListEntry> = out
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| {
                        String::from_utf8_lossy(&o.stdout)
                            .lines()
                            .filter(|l| !l.trim().is_empty())
                            .map(|t| ListEntry {
                                item: ListItem {
                                    label: t.trim().to_string(),
                                    detail: String::new(),
                                    hint: String::new(),
                                    checked: false,
                                    has_children: false,
                                    matched: Vec::new(),
                                },
                                payload: Payload::Text(t.trim().to_string()),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.open_list(ListKind::Generic, ListPurpose::DeleteTag, "Delete tag", entries, "No tags");
            }
            Action::GitRemoteAdd => {
                self.push_prompt(PromptKind::RemoteAddName, "Add remote — name", "", "origin");
            }
            Action::GitRemoteRemove => {
                let out = std::process::Command::new("git")
                    .args(["remote"])
                    .current_dir(&self.root)
                    .output();
                let entries: Vec<ListEntry> = out
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| {
                        String::from_utf8_lossy(&o.stdout)
                            .lines()
                            .filter(|l| !l.trim().is_empty())
                            .map(|r| ListEntry {
                                item: ListItem {
                                    label: r.trim().to_string(),
                                    detail: String::new(),
                                    hint: String::new(),
                                    checked: false,
                                    has_children: false,
                                    matched: Vec::new(),
                                },
                                payload: Payload::Text(r.trim().to_string()),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.open_list(ListKind::Generic, ListPurpose::RemoveRemote, "Remove remote", entries, "No remotes");
            }
            Action::GitBranchSwitch => self.open_branch_picker(ListPurpose::SwitchBranch, "Switch branch"),
            Action::GitBranchNew => {
                self.push_prompt(PromptKind::NewBranch { from: None }, "New branch", "", "feature/name");
            }
            Action::GitBranchNewFrom => self.open_branch_picker(ListPurpose::NewBranchFrom, "New branch from"),
            Action::GitBranchMerge => self.open_branch_picker(ListPurpose::MergeBranch, "Merge branch into current"),
            Action::GitBranchRename => self.open_branch_picker(ListPurpose::RenameBranch, "Rename branch"),
            Action::GitBranchDelete => self.open_branch_picker(ListPurpose::DeleteBranch(false), "Delete branch"),
            Action::GitBranchDeleteForce => {
                self.open_branch_picker(ListPurpose::DeleteBranch(true), "Delete branch (force)")
            }

            // ── Merge conflicts ──
            Action::GitConflictResolve => self.prompt_resolve_conflict(),
            Action::GitConflictNext => self.jump_conflict(true),
            Action::GitConflictPrev => self.jump_conflict(false),
            Action::GitAcceptOurs => self.resolve_conflict_cursor("ours"),
            Action::GitAcceptTheirs => self.resolve_conflict_cursor("theirs"),
            Action::GitAcceptBoth => self.resolve_conflict_cursor("both"),

            // ── Review ──
            Action::ReviewNote => {
                let Some(path) = self.active_path().cloned() else {
                    self.warn("Open a file to add a review note");
                    return;
                };
                let (line, end_line) = if let Some(buf) = self.buffers.get(&path) {
                    if let Some(sel) = buf.doc.selection() {
                        let (a, b) = sel.ordered();
                        (a.line, b.line)
                    } else {
                        let l = buf.doc.cursor().line;
                        (l, l)
                    }
                } else {
                    return;
                };
                let choices = NoteKind::ALL
                    .iter()
                    .map(|k| ChoiceItem {
                        id: k.id().into(),
                        label: k.label().into(),
                        note: String::new(),
                    })
                    .collect();
                self.push_choice(
                    ChoiceKind::ReviewKind { path, line, end_line },
                    "Review note kind",
                    &format!("Line {}", line + 1),
                    choices,
                );
            }
            Action::ReviewReply => {
                let parent_id = if let Some(path) = self.active_path() {
                    let line = self.active_buffer().map(|b| b.doc.cursor().line).unwrap_or(0);
                    let path_str = path.to_string_lossy();
                    self.review
                        .notes
                        .iter()
                        .find(|n| n.parent.is_none() && n.path == path_str && line >= n.line && line <= n.end_line)
                        .map(|n| n.id.clone())
                } else {
                    None
                };
                if let Some(pid) = parent_id {
                    self.push_prompt(PromptKind::ReviewReply(pid), "Reply to review note", "", "Write reply…");
                } else {
                    self.warn("No review remark under the cursor");
                }
            }
            Action::ReviewClear => self.review_clear(),

            // ── Problems & LSP ──
            Action::ProblemsList => self.open_problems(),
            Action::ProblemsDetail => self.toggle_problem_detail(),
            Action::ProblemsNext => self.jump_problem(true),
            Action::ProblemsPrev => self.jump_problem(false),
            Action::ProblemsRestart => {
                if let Some(lsp) = self.lsp.as_mut() {
                    lsp.restart();
                    self.say("Restarted language servers");
                } else if self.config.lsp {
                    self.start_lsp();
                    self.say("Started language servers");
                } else {
                    self.warn("LSP is disabled in settings");
                }
            }
            Action::LspStatus => self.open_page(PageKind::LspStatus),

            // ── Extensions ──
            Action::ExtensionsCheck => {
                self.say("Extensions are up to date (offline mode)");
            }
            Action::ExtensionsUpdate => {
                self.load_extensions();
                self.apply_theme();
                self.say("Extensions reloaded");
            }
            Action::ExtensionsReload => {
                self.load_extensions();
                self.apply_theme();
                self.say("Reloaded extensions");
            }

            // ── Workspace & Worktrees ──
            Action::WorkspaceSwitch => {
                let entries: Vec<ListEntry> = core::session::workspace_entries(&self.paths.sessions_file, &self.root)
                    .into_iter()
                    .map(|w| ListEntry {
                        item: ListItem {
                            label: w.label,
                            detail: w.note,
                            hint: String::new(),
                            checked: w.current,
                            has_children: false,
                            matched: Vec::new(),
                        },
                        payload: Payload::Path(w.path),
                    })
                    .collect();
                self.open_list(
                    ListKind::Workspaces,
                    ListPurpose::Workspace,
                    "Switch workspace",
                    entries,
                    "No recent workspaces",
                );
            }
            Action::WorkspaceOpen => {
                self.push_prompt(
                    PromptKind::WorkspaceOpen,
                    "Open folder",
                    &core::fs::shorten_home(&self.root),
                    "/path/to/folder",
                );
            }
            Action::WorktreeSwitch => {
                let entries: Vec<ListEntry> = core::git::worktrees(&self.root)
                    .into_iter()
                    .map(|wt| ListEntry {
                        item: ListItem {
                            label: core::fs::shorten_home(&wt.path),
                            detail: wt.branch.unwrap_or_else(|| wt.head.chars().take(8).collect()),
                            hint: String::new(),
                            checked: wt.path == self.root,
                            has_children: false,
                            matched: Vec::new(),
                        },
                        payload: Payload::Path(wt.path),
                    })
                    .collect();
                self.open_list(
                    ListKind::Workspaces,
                    ListPurpose::WorktreeSwitch,
                    "Switch worktree",
                    entries,
                    "No worktrees",
                );
            }
            Action::WorktreeNew => {
                self.push_prompt(PromptKind::NewWorktree, "New worktree — branch name", "", "branch-name");
            }
            Action::WorktreeRemove => {
                let entries: Vec<ListEntry> = core::git::worktrees(&self.root)
                    .into_iter()
                    .filter(|wt| wt.path != self.root)
                    .map(|wt| ListEntry {
                        item: ListItem {
                            label: core::fs::shorten_home(&wt.path),
                            detail: wt.branch.unwrap_or_default(),
                            hint: String::new(),
                            checked: false,
                            has_children: false,
                            matched: Vec::new(),
                        },
                        payload: Payload::Path(wt.path),
                    })
                    .collect();
                self.open_list(
                    ListKind::Workspaces,
                    ListPurpose::WorktreeRemove,
                    "Remove worktree",
                    entries,
                    "No removable worktrees",
                );
            }

            // ── Settings, Help, Quit ──
            Action::Settings => {
                self.settings.scope = ConfigScope::User;
                self.ensure_settings_cursor();
                self.open_page(PageKind::Settings);
            }
            Action::SettingsProject => {
                self.settings.scope = ConfigScope::Project;
                self.ensure_settings_cursor();
                self.open_page(PageKind::Settings);
            }
            Action::Help => self.open_help(),
            Action::Quit => self.request_quit(),
            Action::ViewServers => self.toggle_sidebar_view(SidebarView::Servers),
            Action::SwitchServer => self.open_server_picker(),
            Action::TreeToggleSort => self.tree_toggle_sort(),
        }
    }

    pub(crate) fn apply_editor_cmd(&mut self, cmd: EditCommand) {
        let Some(buf) = self.active_buffer_mut() else { return };
        buf.scroll.free_scroll = false;
        let outcome = buf.doc.apply(cmd);
        if outcome.text_changed {
            self.schedule_lsp_change();
        }
    }

    // ── LSP triggers ──

    fn lsp_request_hover(&mut self) {
        let Some(path) = self.active_path().cloned() else { return };
        let Some(pos) = self.buffers.get(&path).map(|b| b.doc.cursor()) else { return };
        let req = self.next_request();
        self.req.hover = req;
        if let Some(lsp) = self.lsp.as_mut() {
            lsp.hover(req, &path, pos);
        } else {
            self.warn("Language server not running");
        }
    }

    fn lsp_request_locations(&mut self, kind: &str) {
        let Some(path) = self.active_path().cloned() else { return };
        let Some(pos) = self.buffers.get(&path).map(|b| b.doc.cursor()) else { return };
        let req = self.next_request();
        self.req.locations = req;
        if let Some(lsp) = self.lsp.as_mut() {
            lsp.locations(req, kind, &path, pos);
        } else {
            self.warn("Language server not running");
        }
    }

    fn lsp_request_completion(&mut self) {
        if !self.config.lsp_completion {
            return;
        }
        let Some(path) = self.active_path().cloned() else { return };
        let Some(pos) = self.buffers.get(&path).map(|b| b.doc.cursor()) else { return };
        let req = self.next_request();
        self.req.completion = req;
        if let Some(lsp) = self.lsp.as_mut() {
            lsp.completion(req, &path, pos);
        }
    }

    // ── Goto file under cursor ──

    fn open_file_under_cursor(&mut self) {
        let Some(cur_path) = self.active_path().cloned() else { return };
        let Some(buf) = self.buffers.get(&cur_path) else { return };
        let pos = buf.doc.cursor();
        let line = buf.doc.line(pos.line);
        let Some((token, target_line, target_col)) = path_token_at(line, pos.col) else {
            self.warn("No file path under cursor");
            return;
        };
        let parent = cur_path.parent().unwrap_or(&self.root);
        let candidates = [
            PathBuf::from(&token),
            parent.join(&token),
            self.root.join(&token),
        ];
        for cand in candidates {
            if cand.is_file() {
                if self.open_file(&cand, false) {
                    if let Some(l) = target_line {
                        self.goto_pos(l, target_col.unwrap_or(0));
                    }
                }
                return;
            }
        }
        self.warn(format!("File not found: {token}"));
    }

    // ── Problems ──

    fn toggle_problem_detail(&mut self) {
        if self.problem_card.is_some() {
            self.problem_card = None;
            self.bump_deco();
            return;
        }
        let Some(path) = self.active_path().cloned() else { return };
        let Some(line) = self.buffers.get(&path).map(|b| b.doc.cursor().line) else { return };
        let diags = self.file_diagnostics(&path);
        if let Some(d) = diags.into_iter().find(|d| line >= d.line && line <= d.end_line) {
            self.problem_card = Some(d);
            self.bump_deco();
        } else {
            self.say("No problem on this line");
        }
    }

    fn jump_problem(&mut self, next: bool) {
        let diags = if let Some(path) = self.active_path() {
            let file_d = self.file_diagnostics(path);
            if file_d.is_empty() { self.all_diagnostics() } else { file_d }
        } else {
            self.all_diagnostics()
        };
        if diags.is_empty() {
            self.say("No problems");
            return;
        }
        let cur = self
            .active_path()
            .and_then(|p| self.buffers.get(p).map(|b| (p.clone(), b.doc.cursor())));
        let target = if let Some((path, pos)) = cur {
            if next {
                diags
                    .iter()
                    .find(|d| (&d.path, d.line, d.col) > (&path, pos.line, pos.col))
                    .or_else(|| diags.first())
                    .cloned()
            } else {
                diags
                    .iter()
                    .rev()
                    .find(|d| (&d.path, d.line, d.col) < (&path, pos.line, pos.col))
                    .or_else(|| diags.last())
                    .cloned()
            }
        } else {
            diags.first().cloned()
        };
        if let Some(d) = target {
            self.open_at(&d.path, d.line, d.col);
        }
    }

    // ── Merge conflicts ──

    pub(crate) fn buffer_conflicts(&self, path: &Path) -> Vec<(usize, usize, usize)> {
        let Some(buf) = self.buffers.get(path) else { return Vec::new() };
        let lines: Vec<&str> = (0..buf.doc.line_count()).map(|i| buf.doc.line(i)).collect();
        find_conflicts(&lines)
    }

    fn prompt_resolve_conflict(&mut self) {
        let Some(path) = self.active_path().cloned() else { return };
        let line = self.buffers.get(&path).map(|b| b.doc.cursor().line).unwrap_or(0);
        let conflicts = self.buffer_conflicts(&path);
        let Some(idx) = conflicts.iter().position(|&(s, _, e)| line >= s && line <= e) else {
            self.warn("Cursor is not inside a merge conflict");
            return;
        };
        let choices = vec![
            ChoiceItem { id: "ours".into(), label: "Accept current change (ours)".into(), note: String::new() },
            ChoiceItem { id: "theirs".into(), label: "Accept incoming change (theirs)".into(), note: String::new() },
            ChoiceItem { id: "both".into(), label: "Accept both changes".into(), note: String::new() },
        ];
        self.push_choice(ChoiceKind::Conflict(idx), "Resolve merge conflict", "Choose which side to keep", choices);
    }

    fn resolve_conflict_cursor(&mut self, side: &str) {
        let Some(path) = self.active_path().cloned() else { return };
        let line = self.buffers.get(&path).map(|b| b.doc.cursor().line).unwrap_or(0);
        let conflicts = self.buffer_conflicts(&path);
        if let Some(idx) = conflicts.iter().position(|&(s, _, e)| line >= s && line <= e) {
            self.resolve_conflict_at(idx, side);
        } else {
            self.warn("Cursor is not inside a merge conflict");
        }
    }

    pub(crate) fn resolve_conflict_at(&mut self, idx: usize, side: &str) {
        let Some(path) = self.active_path().cloned() else { return };
        let conflicts = self.buffer_conflicts(&path);
        let Some(&(start, sep, end)) = conflicts.get(idx) else { return };
        let Some(buf) = self.buffers.get_mut(&path) else { return };
        let mut lines: Vec<String> = (0..buf.doc.line_count()).map(|i| buf.doc.line(i).to_string()).collect();
        let ours: Vec<String> = lines[start + 1..sep].to_vec();
        let theirs: Vec<String> = lines[sep + 1..end].to_vec();
        let replacement = match side {
            "ours" => ours,
            "theirs" => theirs,
            _ => [ours, theirs].concat(),
        };
        lines.splice(start..=end, replacement);
        buf.doc.apply(EditCommand::ReplaceAll(lines.join("\n")));
        buf.doc.apply(EditCommand::SetCursor { pos: CursorPos::new(start, 0), extend: false });
        self.schedule_lsp_change();
        self.say(format!("Resolved conflict ({side})"));
    }

    fn jump_conflict(&mut self, next: bool) {
        let Some(path) = self.active_path().cloned() else { return };
        let conflicts = self.buffer_conflicts(&path);
        if conflicts.is_empty() {
            self.say("No merge conflicts in this file");
            return;
        }
        let line = self.buffers.get(&path).map(|b| b.doc.cursor().line).unwrap_or(0);
        let target = if next {
            conflicts.iter().find(|&&(s, _, _)| s > line).or_else(|| conflicts.first()).copied()
        } else {
            conflicts.iter().rev().find(|&&(s, _, _)| s < line).or_else(|| conflicts.last()).copied()
        };
        if let Some((s, _, _)) = target {
            self.goto_pos(s, 0);
        }
    }

    // ── Settings controller ──

    pub(crate) fn settings_rows(&self) -> Vec<SettingRow> {
        let themes: Vec<(String, String)> = self.themes.iter().map(|t| (t.id.clone(), t.name.clone())).collect();
        let mut icons: Vec<(String, String)> = vec![(NO_ICONS.into(), "None".into())];
        icons.extend(self.icon_themes.iter().map(|t| (t.id.clone(), t.name.clone())));
        let ctx = SettingsCtx { themes: &themes, icon_themes: &icons };
        settings::rows(&self.user_config, &self.project_layer, self.settings.scope, &ctx)
    }

    pub(crate) fn ensure_settings_cursor(&mut self) {
        let rows = self.settings_rows();
        if rows.is_empty() {
            return;
        }
        if self.settings.cursor >= rows.len() || rows[self.settings.cursor].section {
            if let Some(idx) = rows.iter().position(|r| !r.section) {
                self.settings.cursor = idx;
            }
        }
    }

    pub(crate) fn settings_move(&mut self, delta: isize) {
        let rows = self.settings_rows();
        if rows.is_empty() {
            return;
        }
        let mut cur = self.settings.cursor as isize;
        let step = if delta >= 0 { 1 } else { -1 };
        let steps = delta.unsigned_abs().max(1);
        for _ in 0..steps {
            let mut next = cur + step;
            while next >= 0 && (next as usize) < rows.len() && rows[next as usize].section {
                next += step;
            }
            if next >= 0 && (next as usize) < rows.len() {
                cur = next;
            } else {
                break;
            }
        }
        self.settings.cursor = cur as usize;
        let h = self.hit.viewports.page_list.max(1) as usize;
        follow_scroll(self.settings.cursor, &mut self.settings.scroll, h);
    }

    pub(crate) fn settings_step(&mut self, dir: i32) {
        let rows = self.settings_rows();
        let Some(row) = rows.get(self.settings.cursor) else { return };
        if row.section {
            return;
        }
        let themes: Vec<(String, String)> = self.themes.iter().map(|t| (t.id.clone(), t.name.clone())).collect();
        let mut icons: Vec<(String, String)> = vec![(NO_ICONS.into(), "None".into())];
        icons.extend(self.icon_themes.iter().map(|t| (t.id.clone(), t.name.clone())));
        let ctx = SettingsCtx { themes: &themes, icon_themes: &icons };
        let base = match self.settings.scope {
            ConfigScope::User => &self.user_config,
            ConfigScope::Project => &self.config,
        };
        if let Some(val) = settings::step_value(&row.key, base, dir, &ctx) {
            let key = row.key.clone();
            self.set_setting_value(&key, val);
        }
    }

    pub(crate) fn settings_activate(&mut self) {
        let rows = self.settings_rows();
        let Some(row) = rows.get(self.settings.cursor).cloned() else { return };
        if row.section {
            return;
        }
        match row.kind {
            SettingKind::Toggle => self.settings_step(1),
            SettingKind::Cycle | SettingKind::Pick => {
                let themes: Vec<(String, String)> = self.themes.iter().map(|t| (t.id.clone(), t.name.clone())).collect();
                let mut icons: Vec<(String, String)> = vec![(NO_ICONS.into(), "None".into())];
                icons.extend(self.icon_themes.iter().map(|t| (t.id.clone(), t.name.clone())));
                let ctx = SettingsCtx { themes: &themes, icon_themes: &icons };
                let base = match self.settings.scope {
                    ConfigScope::User => &self.user_config,
                    ConfigScope::Project => &self.config,
                };
                let opts = settings::pick_options(&row.key, base, &ctx);
                if opts.is_empty() {
                    self.say("Nothing configured to edit");
                    return;
                }
                let entries: Vec<ListEntry> = opts
                    .into_iter()
                    .map(|(val, label, note)| ListEntry {
                        item: ListItem {
                            label,
                            detail: note,
                            hint: String::new(),
                            checked: false,
                            has_children: false,
                            matched: Vec::new(),
                        },
                        payload: Payload::Json(val),
                    })
                    .collect();
                self.open_list(
                    ListKind::Generic,
                    ListPurpose::SettingPick(row.key),
                    &row.label,
                    entries,
                    "No options",
                );
            }
            SettingKind::Number | SettingKind::Text => {
                let base = match self.settings.scope {
                    ConfigScope::User => &self.user_config,
                    ConfigScope::Project => &self.config,
                };
                let initial = settings::text_initial(&row.key, base);
                self.push_prompt(PromptKind::SettingText(row.key), &row.label, &initial, &row.description);
            }
        }
    }

    pub(crate) fn settings_reset(&mut self) {
        let rows = self.settings_rows();
        let Some(row) = rows.get(self.settings.cursor).cloned() else { return };
        if row.section {
            return;
        }
        match self.settings.scope {
            ConfigScope::Project => {
                if let Some(id) = row.key.strip_prefix("keybindings.") {
                    if let Some(serde_json::Value::Object(map)) = self.project_layer.get_mut("keybindings") {
                        map.remove(id);
                        if map.is_empty() {
                            self.project_layer.remove("keybindings");
                        }
                    }
                } else {
                    self.project_layer.remove(&row.key);
                }
                self.reconfigure();
                self.save_layer(ConfigScope::Project);
                self.say(format!("Reset project override for {}", row.label));
            }
            ConfigScope::User => {
                if let Some(id) = row.key.strip_prefix("keybindings.") {
                    self.user_config.keybindings.remove(id);
                    self.reconfigure();
                    self.save_layer(ConfigScope::User);
                    self.say(format!("Reset {} to default", row.label));
                } else {
                    let default_val = serde_json::to_value(Config::default())
                        .ok()
                        .and_then(|v| v.get(&row.key).cloned());
                    if let Some(val) = default_val {
                        self.set_setting_value(&row.key, val);
                    }
                }
            }
        }
    }

    pub(crate) fn set_setting_value(&mut self, key: &str, value: serde_json::Value) {
        match self.settings.scope {
            ConfigScope::User => {
                if settings::apply_value(&mut self.user_config, key, &value) {
                    if key == "theme" {
                        self.user_config.theme_sync = false;
                    } else if key == "iconTheme" {
                        self.user_config.icon_theme_sync = false;
                    }
                    self.reconfigure();
                    self.save_layer(ConfigScope::User);
                }
            }
            ConfigScope::Project => {
                if let Some(id) = key.strip_prefix("keybindings.") {
                    let entry = self
                        .project_layer
                        .entry("keybindings".to_string())
                        .or_insert_with(|| serde_json::json!({}));
                    if let Some(map) = entry.as_object_mut() {
                        map.insert(id.to_string(), value);
                    }
                } else {
                    core::config::set_key(&mut self.project_layer, key, Some(value));
                }
                self.reconfigure();
                self.save_layer(ConfigScope::Project);
            }
        }
    }
}
