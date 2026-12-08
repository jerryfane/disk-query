//! Sidebar panes: file tree, git source control, code review notes, extensions — plus
//! diff pages, commit graph, and tree quick-preview.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::app::settings;
use crate::app::state::*;
use crate::core;
use crate::editor;
use crate::types::*;

impl App {
    // ── sidebar chrome ──

    pub(crate) fn show_sidebar_view(&mut self, view: SidebarView) {
        self.sidebar_view = view;
        self.sidebar_visible = true;
        self.focus = Focus::Tree;
        if view == SidebarView::Git && !self.git.loaded {
            self.refresh_git();
        } else if view == SidebarView::Servers && self.servers.entries.len() <= 1 && self.persist {
            self.refresh_servers();
        }
    }

    pub(crate) fn toggle_sidebar_view(&mut self, view: SidebarView) {
        if self.sidebar_visible && self.sidebar_view == view && self.focus == Focus::Tree {
            if view == SidebarView::Files {
                self.sidebar_visible = false;
                self.focus = Focus::Editor;
            } else {
                self.sidebar_view = SidebarView::Files;
            }
        } else {
            self.show_sidebar_view(view);
        }
    }

    pub(crate) fn toggle_sidebar(&mut self) {
        self.sidebar_visible = !self.sidebar_visible;
        if self.sidebar_visible {
            self.focus = Focus::Tree;
        } else {
            self.focus = Focus::Editor;
        }
    }

    pub(crate) fn sidebar_width_cols(&self) -> u16 {
        let w = core::config::sidebar_columns(self.config.sidebar_width, self.screen.0);
        let max = self.screen.0.saturating_sub(21).max(SIDEBAR_MIN);
        w.min(max)
    }

    pub(crate) fn nudge_sidebar(&mut self, delta: i32) {
        let cur = self.sidebar_width_cols();
        let val = settings::sidebar_nudge(cur, delta);
        self.patch_user("sidebarWidth", val);
    }

    // ── file tree ──

    pub(crate) fn tree_filter(&self) -> TreeFilter {
        TreeFilter {
            show_dotfiles: self.config.show_dotfiles,
            ignored: self.git.repo.ignored.clone(),
            respect_gitignore: self.config.respect_gitignore,
        }
    }

    pub(crate) fn refresh_tree(&mut self) {
        let prev_path = self.tree.rows.get(self.tree.cursor).map(|n| n.path.clone());
        let mut rows = if self.is_remote() {
            self.flatten_remote_tree()
        } else {
            let filter = self.tree_filter();
            core::fs::flatten_visible(&self.root, &self.tree.expanded, &filter)
        };
        for node in &mut rows {
            if let Some(&sz) = self.tree.dir_sizes.get(&node.path) {
                node.size_bytes = Some(sz);
            }
        }
        if self.tree.sort == TreeSort::SizeDesc {
            sort_tree_by_size_desc(&mut rows);
        }
        self.tree.rows = rows;
        if let Some(p) = prev_path
            && let Some(idx) = self.tree.rows.iter().position(|n| n.path == p)
        {
            self.tree.cursor = idx;
        } else if self.tree.cursor >= self.tree.rows.len() {
            self.tree.cursor = self.tree.rows.len().saturating_sub(1);
        }
        self.keep_tree_visible();
    }

    fn flatten_remote_tree(&self) -> Vec<TreeNode> {
        fn walk(
            dir: &Path,
            depth: usize,
            expanded: &HashSet<PathBuf>,
            children: &HashMap<PathBuf, Vec<TreeNode>>,
            show_dotfiles: bool,
            out: &mut Vec<TreeNode>,
        ) {
            let Some(list) = children.get(dir) else { return };
            for node in list {
                if !show_dotfiles && node.name.starts_with('.') {
                    continue;
                }
                let mut n = node.clone();
                n.depth = depth;
                let recurse = n.is_dir && expanded.contains(&n.path);
                let p = n.path.clone();
                out.push(n);
                if recurse {
                    walk(&p, depth + 1, expanded, children, show_dotfiles, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(
            &self.root,
            0,
            &self.tree.expanded,
            &self.tree.remote_children,
            self.config.show_dotfiles,
            &mut out,
        );
        out
    }

    pub(crate) fn tree_toggle_sort(&mut self) {
        self.tree.sort = match self.tree.sort {
            TreeSort::Name => TreeSort::SizeDesc,
            TreeSort::SizeDesc => TreeSort::Name,
        };
        if self.tree.sort == TreeSort::SizeDesc {
            let root = self.root.clone();
            self.request_dir_sizes(&root);
            let expanded: Vec<PathBuf> = self.tree.expanded.iter().cloned().collect();
            for dir in expanded {
                self.request_dir_sizes(&dir);
            }
        }
        self.refresh_tree();
        self.tree.cursor = 0;
        self.tree.scroll = 0;
        self.say(match self.tree.sort {
            TreeSort::Name => "Sorted by name",
            TreeSort::SizeDesc => "Sorted by size",
        });
    }

    pub(crate) fn request_dir_sizes(&mut self, dir: &Path) {
        if (!self.config.show_sizes && self.tree.sort != TreeSort::SizeDesc) || !self.persist {
            return;
        }
        let req = self.next_request();
        self.req.dir_sizes = req;
        let server_id = self.servers.active_id.clone();
        let host = self.remote_host().map(str::to_string);
        let dir = dir.to_path_buf();
        self.spawn(move || {
            let sizes = core::dq_sizes::query_dir_sizes(host.as_deref(), &dir);
            if sizes.is_empty() {
                None
            } else {
                Some(BgMessage::DirSizesLoaded { req, server_id, dir, sizes })
            }
        });
    }

    pub(crate) fn notify_dq_and_refresh_sizes(&mut self, dir: &Path) {
        if !self.persist {
            return;
        }
        let req = self.next_request();
        self.req.dir_sizes = req;
        let server_id = self.servers.active_id.clone();
        let host = self.remote_host().map(str::to_string);
        let show_sizes = self.config.show_sizes || self.tree.sort == TreeSort::SizeDesc;
        let dir = dir.to_path_buf();
        self.spawn(move || {
            core::dq_sizes::notify_dq_index(host.as_deref(), &dir);
            if !show_sizes {
                return None;
            }
            let sizes = core::dq_sizes::query_dir_sizes(host.as_deref(), &dir);
            if sizes.is_empty() {
                None
            } else {
                Some(BgMessage::DirSizesLoaded { req, server_id, dir, sizes })
            }
        });
    }

    pub(crate) fn reveal(&mut self, path: &Path) {
        let mut cur = path.parent();
        let mut changed = false;
        while let Some(dir) = cur {
            if dir == self.root {
                break;
            }
            if dir.starts_with(&self.root) {
                changed |= self.tree.expanded.insert(dir.to_path_buf());
                cur = dir.parent();
            } else {
                break;
            }
        }
        if changed {
            self.refresh_tree();
        }
        if let Some(idx) = self.tree.rows.iter().position(|n| n.path == path) {
            self.tree.cursor = idx;
            self.keep_tree_visible();
        }
    }

    pub(crate) fn selected_node(&self) -> Option<&TreeNode> {
        self.tree.rows.get(self.tree.cursor)
    }

    pub(crate) fn target_dir(&self) -> PathBuf {
        if let Some(node) = self.selected_node() {
            if node.is_dir {
                return node.path.clone();
            }
            if let Some(parent) = node.path.parent() {
                return parent.to_path_buf();
            }
        }
        self.root.clone()
    }

    pub(crate) fn action_targets(&self) -> Vec<PathBuf> {
        if !self.tree.marked.is_empty() {
            return self.tree.marked.clone();
        }
        self.selected_node().map(|n| vec![n.path.clone()]).unwrap_or_default()
    }

    pub(crate) fn tree_move(&mut self, delta: isize) {
        if self.tree.rows.is_empty() {
            return;
        }
        self.tree.anchor = None;
        self.tree.marked.clear();
        let next = (self.tree.cursor as isize + delta).clamp(0, self.tree.rows.len() as isize - 1) as usize;
        self.tree.cursor = next;
        self.keep_tree_visible();
        self.sync_preview_to_cursor();
    }

    pub(crate) fn tree_extend(&mut self, delta: isize) {
        if self.tree.rows.is_empty() {
            return;
        }
        let anchor = *self.tree.anchor.get_or_insert(self.tree.cursor);
        let next = (self.tree.cursor as isize + delta).clamp(0, self.tree.rows.len() as isize - 1) as usize;
        self.tree.cursor = next;
        let (lo, hi) = if anchor <= next { (anchor, next) } else { (next, anchor) };
        self.tree.marked = self.tree.rows[lo..=hi].iter().map(|n| n.path.clone()).collect();
        self.keep_tree_visible();
    }

    pub(crate) fn tree_clear_marks(&mut self) {
        self.tree.anchor = None;
        self.tree.marked.clear();
    }

    pub(crate) fn tree_toggle_expand(&mut self, dir: &Path) {
        if !self.tree.expanded.remove(dir) {
            self.tree.expanded.insert(dir.to_path_buf());
            if let Some(host) = self.remote_host().map(str::to_string) {
                let sid = self.servers.active_id.clone();
                if let Some(cached) = self.servers.remote_dir_cache.get(&(sid.clone(), dir.to_path_buf())).cloned() {
                    // 0 ms instant expand from cache + prefetch next level!
                    self.tree.remote_children.insert(dir.to_path_buf(), cached.clone());
                    self.prefetch_remote_children(&sid, &host, &cached);
                } else if !self.tree.remote_children.contains_key(dir) {
                    let req = self.next_request();
                    self.req.remote_dir = req;
                    let d = dir.to_path_buf();
                    let show_dotfiles = self.config.show_dotfiles;
                    self.spawn(move || match core::remote::list_dir(&host, &d, show_dotfiles) {
                        Ok(nodes) => Some(BgMessage::RemoteDirLoaded {
                            req,
                            server_id: sid,
                            dir: d,
                            nodes,
                            error: None,
                        }),
                        Err(e) => Some(BgMessage::RemoteDirLoaded {
                            req,
                            server_id: sid,
                            dir: d,
                            nodes: Vec::new(),
                            error: Some(e.to_string()),
                        }),
                    });
                }
            }
            self.request_dir_sizes(dir);
        }
        self.refresh_tree();
    }

    pub(crate) fn invalidate_remote_dir(&mut self, dir: &Path) {
        let sid = self.servers.active_id.clone();
        self.servers.remote_dir_cache.remove(&(sid, dir.to_path_buf()));
    }

    pub(crate) fn prefetch_remote_children(&self, server_id: &str, host: &str, nodes: &[TreeNode]) {
        if !self.persist {
            return;
        }
        let dirs: Vec<PathBuf> = nodes
            .iter()
            .filter(|n| {
                n.is_dir
                    && !self
                        .servers
                        .remote_dir_cache
                        .contains_key(&(server_id.to_string(), n.path.clone()))
            })
            .take(8)
            .map(|n| n.path.clone())
            .collect();
        if dirs.is_empty() {
            return;
        }
        let host = host.to_string();
        let sid = server_id.to_string();
        let show_dotfiles = self.config.show_dotfiles;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let map = core::remote::list_dirs_batch(&host, &dirs, show_dotfiles);
            for (dir, children) in map {
                let _ = tx.send(AppEvent::Bg(Box::new(BgMessage::RemoteDirLoaded {
                    req: 0,
                    server_id: sid.clone(),
                    dir,
                    nodes: children,
                    error: None,
                })));
            }
        });
    }

    pub(crate) fn tree_open_below(&mut self) {
        let Some(dir) = self.selected_node().filter(|n| n.is_dir).map(|n| n.path.clone()) else {
            return;
        };
        let mut stack = vec![dir];
        let mut count = 0usize;
        while let Some(d) = stack.pop() {
            if count > 500 {
                break;
            }
            self.tree.expanded.insert(d.clone());
            if let Ok(entries) = core::fs::list_dir(&d, 0) {
                for e in entries {
                    if e.is_dir && !e.symlink {
                        count += 1;
                        stack.push(e.path);
                    }
                }
            }
        }
        self.refresh_tree();
    }

    pub(crate) fn tree_close_below(&mut self) {
        let Some(dir) = self.selected_node().filter(|n| n.is_dir).map(|n| n.path.clone()) else {
            return;
        };
        self.tree.expanded.retain(|p| p != &dir && !p.starts_with(&dir));
        self.refresh_tree();
    }

    pub(crate) fn tree_collapse_all(&mut self) {
        self.tree.expanded.clear();
        self.refresh_tree();
    }

    pub(crate) fn tree_activate_cursor(&mut self) {
        let Some(node) = self.selected_node().cloned() else { return };
        if node.is_dir {
            self.tree_toggle_expand(&node.path);
        } else {
            self.preview = None;
            self.open_file(&node.path, true);
        }
    }

    pub(crate) fn tree_take_for_paste(&mut self, cut: bool) {
        let targets = self.action_targets();
        if targets.is_empty() {
            return;
        }
        let n = targets.len();
        self.tree.clip = targets;
        self.tree.clip_cut = cut;
        self.say(format!(
            "{} {} — press p in target folder",
            if cut { "Cut" } else { "Copied" },
            plural(n, "item")
        ));
    }

    pub(crate) fn tree_cancel_take(&mut self) {
        self.tree.clip.clear();
        self.tree.clip_cut = false;
        self.say("Cleared clipboard");
    }

    pub(crate) fn tree_paste(&mut self) {
        if self.tree.clip.is_empty() {
            self.warn("Nothing to paste — press c or x in the tree first");
            return;
        }
        let dest_dir = self.target_dir();
        let cut = self.tree.clip_cut;
        let sources = self.tree.clip.clone();
        let mut ok = 0usize;
        let mut last_dest = None;
        for src in &sources {
            if dest_dir == *src || dest_dir.starts_with(src) {
                self.error(format!("Cannot {} {} into itself", if cut { "move" } else { "copy" }, basename(src)));
                continue;
            }
            let res = if cut {
                core::fs::move_into(src, &dest_dir)
            } else {
                core::fs::copy_into(src, &dest_dir)
            };
            match res {
                Ok(dest) => {
                    if cut {
                        self.remap_paths(src, &dest);
                    }
                    ok += 1;
                    last_dest = Some(dest);
                }
                Err(e) => self.error(format!("Paste failed: {e}")),
            }
        }
        if cut {
            self.tree.clip.clear();
            self.tree.clip_cut = false;
        }
        self.tree_clear_marks();
        self.tree.expanded.insert(dest_dir.clone());
        self.refresh_tree();
        if let Some(d) = last_dest {
            self.reveal(&d);
        }
        if ok > 0 {
            self.say(format!("{} {}", if cut { "Moved" } else { "Copied" }, plural(ok, "item")));
            self.file_list = None;
            self.refresh_git();
            self.notify_dq_and_refresh_sizes(&dest_dir);
        }
    }

    fn load_preview_target(&self, path: PathBuf) -> PreviewTarget {
        let cached = if self.is_remote() {
            if let Some(buf) = self.buffers.get(&path) {
                let text = buf.doc.text();
                let doc = Box::new(editor::Document::new(&text));
                let hl = editor::highlight::highlight(&self.registry, &buf.lang, &text);
                PreviewCache::File { doc, hl }
            } else if let Some(children) = self.tree.remote_children.get(&path) {
                PreviewCache::Dir(children.clone())
            } else {
                PreviewCache::Image("Press Enter to open remote file".into())
            }
        } else if path.is_dir() {
            PreviewCache::Dir(core::fs::list_dir(&path, 0).unwrap_or_default())
        } else if core::fs::is_image(&path) {
            PreviewCache::Image("Image file".into())
        } else {
            match core::fs::read_text_file(&path) {
                Ok(loaded) => {
                    let doc = Box::new(editor::Document::new(&loaded.text));
                    let lang = self.registry.detect(&path);
                    let hl = editor::highlight::highlight(&self.registry, &lang, &loaded.text);
                    PreviewCache::File { doc, hl }
                }
                Err(e) => PreviewCache::Image(e.to_string()),
            }
        };
        PreviewTarget { path, scroll: 0, cached }
    }

    pub(crate) fn preview_toggle(&mut self) {
        if self.preview.is_some() {
            self.preview = None;
            return;
        }
        if let Some(node) = self.selected_node().cloned() {
            self.preview = Some(self.load_preview_target(node.path));
        }
    }

    pub(crate) fn preview_close(&mut self) {
        self.preview = None;
    }

    pub(crate) fn preview_scroll(&mut self, delta: isize) {
        if let Some(p) = &mut self.preview {
            let step = (self.hit.viewports.page_list.max(10) as isize) * delta;
            p.scroll = (p.scroll as isize + step).max(0) as usize;
        }
    }

    fn sync_preview_to_cursor(&mut self) {
        if let Some(cur_path) = self.preview.as_ref().map(|p| p.path.clone())
            && let Some(node) = self.selected_node().cloned()
            && node.path != cur_path
        {
            self.preview = Some(self.load_preview_target(node.path));
        }
    }

    pub(crate) fn keep_tree_visible(&mut self) {
        let h = self.hit.viewports.sidebar_list.max(1) as usize;
        follow_scroll(self.tree.cursor, &mut self.tree.scroll, h);
    }

    // ── git panel & diff pages ──

    pub(crate) fn refresh_git(&mut self) {
        if self.git.refreshing {
            self.git.refresh_again = true;
            return;
        }
        self.git.refreshing = true;
        let root = self.root.clone();
        if let Some(host) = self.remote_host().map(str::to_string) {
            self.spawn(move || Some(BgMessage::GitState(remote_git_state(&host, &root))));
        } else {
            self.spawn(move || Some(BgMessage::GitState(core::git::repo_state(&root))));
        }
    }

    pub(crate) fn request_line_marks(&mut self) {
        if !self.git.repo.in_repo {
            return;
        }
        let Some(path) = self.active_path().cloned() else { return };
        let Some(buf) = self.buffers.get(&path) else { return };
        let text = buf.doc.text();
        let root = self.root.clone();
        self.spawn(move || {
            let marks = core::git::line_marks(&root, &path, &text);
            Some(BgMessage::GitLineMarks { path, marks })
        });
    }

    pub(crate) fn rebuild_git_rows(&mut self) {
        self.git.rows = core::git::change_rows(
            &self.git.repo.changes,
            self.config.git_panel_view,
            &self.git.collapsed,
        );
        if self.git.cursor >= self.git.rows.len() {
            self.git.cursor = self.git.rows.len().saturating_sub(1);
        }
        self.keep_git_visible();
    }

    pub(crate) fn keep_git_visible(&mut self) {
        let h = self.hit.viewports.sidebar_list.max(1) as usize;
        follow_scroll(self.git.cursor, &mut self.git.scroll, h);
    }

    pub(crate) fn git_move(&mut self, delta: isize) {
        if self.git.rows.is_empty() {
            return;
        }
        self.git.cursor = (self.git.cursor as isize + delta).clamp(0, self.git.rows.len() as isize - 1) as usize;
        self.keep_git_visible();
    }

    pub(crate) fn git_row_key(row: &ChangeRow) -> Option<String> {
        match row {
            ChangeRow::Section { area, .. } => Some(area.title().to_string()),
            ChangeRow::Dir { area, path, .. } => Some(format!("{}:{path}", area.title())),
            ChangeRow::File { .. } => None,
        }
    }

    pub(crate) fn git_fold(&mut self, collapse: bool) {
        let Some(row) = self.git.rows.get(self.git.cursor).cloned() else { return };
        if let Some(key) = Self::git_row_key(&row) {
            if collapse {
                self.git.collapsed.insert(key);
            } else {
                self.git.collapsed.remove(&key);
            }
            self.rebuild_git_rows();
        } else if collapse {
            // Jump up to the enclosing dir/section.
            for i in (0..self.git.cursor).rev() {
                if !matches!(self.git.rows[i], ChangeRow::File { .. }) {
                    self.git.cursor = i;
                    self.keep_git_visible();
                    break;
                }
            }
        }
    }

    pub(crate) fn git_collapse_all(&mut self) {
        for row in &self.git.rows {
            if let Some(key) = Self::git_row_key(row) {
                self.git.collapsed.insert(key);
            }
        }
        self.rebuild_git_rows();
    }

    pub(crate) fn git_open_row(&mut self, idx: usize) {
        let Some(row) = self.git.rows.get(idx).cloned() else { return };
        self.git.cursor = idx;
        match row {
            ChangeRow::Section { area, collapsed, .. } => {
                let key = area.title().to_string();
                if collapsed {
                    self.git.collapsed.remove(&key);
                } else {
                    self.git.collapsed.insert(key);
                }
                self.rebuild_git_rows();
            }
            ChangeRow::Dir { area, path, collapsed, .. } => {
                let key = format!("{}:{path}", area.title());
                if collapsed {
                    self.git.collapsed.remove(&key);
                } else {
                    self.git.collapsed.insert(key);
                }
                self.rebuild_git_rows();
            }
            ChangeRow::File { change, .. } => {
                self.open_diff_page(
                    PageKind::AllChanges,
                    DiffSource::Working(Some(vec![change.path])),
                    None,
                );
            }
        }
    }

    pub(crate) fn git_selected_changes(&self) -> Vec<FileChange> {
        let Some(row) = self.git.rows.get(self.git.cursor) else {
            return Vec::new();
        };
        match row {
            ChangeRow::File { change, .. } => vec![change.clone()],
            ChangeRow::Section { area, .. } => {
                self.git.repo.changes.iter().filter(|c| c.area == *area).cloned().collect()
            }
            ChangeRow::Dir { area, path, .. } => {
                let prefix = format!("{path}/");
                self.git
                    .repo
                    .changes
                    .iter()
                    .filter(|c| c.area == *area && c.rel.starts_with(&prefix))
                    .cloned()
                    .collect()
            }
        }
    }

    pub(crate) fn git_toggle_stage(&mut self) {
        let changes = self.git_selected_changes();
        if changes.is_empty() {
            if let Some(path) = self.active_path().cloned() {
                let staged = self
                    .git
                    .repo
                    .changes
                    .iter()
                    .any(|c| c.path == path && c.area == ChangeArea::Staged);
                let root = self.root.clone();
                let label = if staged { "Unstaging" } else { "Staging" };
                self.git_run_op(label, move || {
                    if staged { core::git::unstage(&root, &[path]) } else { core::git::stage(&root, &[path]) }
                });
            }
            return;
        }
        let all_staged = changes.iter().all(|c| c.area == ChangeArea::Staged);
        let paths: Vec<PathBuf> = changes.into_iter().map(|c| c.path).collect();
        let root = self.root.clone();
        let label = if all_staged { "Unstaging" } else { "Staging" };
        self.git_run_op(label, move || {
            if all_staged { core::git::unstage(&root, &paths) } else { core::git::stage(&root, &paths) }
        });
    }

    pub(crate) fn git_discard_prompt(&mut self) {
        let changes = if self.focus == Focus::Tree && self.sidebar_view == SidebarView::Git {
            self.git_selected_changes()
        } else if let Some(path) = self.active_path() {
            self.git.repo.changes.iter().filter(|c| &c.path == path).cloned().collect()
        } else {
            Vec::new()
        };
        if changes.is_empty() {
            self.warn("Nothing to discard");
            return;
        }
        let msg = if changes.len() == 1 {
            format!(
                "Discard changes in \"{}\"? Staged and working-tree changes are lost.",
                changes[0].rel
            )
        } else {
            format!(
                "Discard changes in {} files? Staged and working-tree changes are lost, new files are deleted, and unsaved edits in their open buffers will also be lost.",
                changes.len()
            )
        };
        self.push_confirm(ConfirmKind::Discard(changes), "Discard changes", &msg, "discard", true);
    }

    pub(crate) fn git_run_op<F>(&mut self, label: &str, op: F)
    where
        F: FnOnce() -> Result<String, String> + Send + 'static,
    {
        if self.busy.is_some() {
            let cur = self.busy.as_ref().map(|b| b.label.clone()).unwrap_or_default();
            self.warn(format!("{cur} already — let it finish"));
            return;
        }
        self.git.busy = true;
        self.set_busy(label);
        let lbl = label.to_string();
        self.spawn(move || Some(BgMessage::GitDone { label: lbl, result: op() }));
    }

    pub(crate) fn git_commit_with_message(&mut self, message: String, amend: bool, then: CommitThen) {
        let msg = message.trim().to_string();
        if msg.is_empty() {
            self.warn("Enter a commit message first");
            return;
        }
        let has_staged = self.git.repo.changes.iter().any(|c| c.area == ChangeArea::Staged);
        if !has_staged && !amend {
            let count = self.git.repo.changes.len();
            if count == 0 {
                self.warn("Nothing to commit");
                return;
            }
            self.push_confirm(
                ConfirmKind::CommitAll { message: msg, amend, then },
                "No staged changes",
                &format!(
                    "Nothing is staged — commit all {} directly?",
                    plural(count, "changed file")
                ),
                "commit all",
                false,
            );
            return;
        }
        self.git_execute_commit(msg, None, amend, then);
    }

    pub(crate) fn git_execute_commit(
        &mut self,
        message: String,
        paths: Option<Vec<PathBuf>>,
        amend: bool,
        then: CommitThen,
    ) {
        self.git.history.retain(|m| m != &message);
        self.git.history.insert(0, message.clone());
        if self.git.history.len() > 20 {
            self.git.history.truncate(20);
        }
        self.git.history_at = None;
        self.git.message.value.clear();
        self.git.message.cursor = 0;
        self.git.editing = false;
        let root = self.root.clone();
        let label = match then {
            CommitThen::Nothing => if amend { "Amending commit" } else { "Committing" },
            CommitThen::Push => "Committing & pushing",
            CommitThen::Sync => "Committing & syncing",
        };
        self.git_run_op(label, move || {
            let res = core::git::commit(&root, &message, paths.as_deref(), amend)?;
            match then {
                CommitThen::Nothing => Ok(res),
                CommitThen::Push => {
                    core::git::push(&root)?;
                    Ok(format!("{res} & pushed"))
                }
                CommitThen::Sync => {
                    core::git::sync(&root)?;
                    Ok(format!("{res} & synced"))
                }
            }
        });
    }

    pub(crate) fn git_walk_message_history(&mut self, dir: isize) {
        if self.git.history.is_empty() {
            return;
        }
        let next = match self.git.history_at {
            None if dir > 0 => Some(0),
            None => None,
            Some(i) if dir > 0 => Some((i + 1).min(self.git.history.len() - 1)),
            Some(0) => None,
            Some(i) => Some(i - 1),
        };
        self.git.history_at = next;
        match next {
            Some(i) => {
                self.git.message.value = self.git.history[i].clone();
                self.git.message.cursor = self.git.message.value.chars().count();
            }
            None => {
                self.git.message.value.clear();
                self.git.message.cursor = 0;
            }
        }
    }

    pub(crate) fn resolved_diff_layout(&self) -> DiffLayout {
        match self.config.diff_view {
            DiffViewMode::Inline => DiffLayout::Inline,
            DiffViewMode::Split => DiffLayout::Split,
            DiffViewMode::Auto => {
                let slot_w = if self.sidebar_visible {
                    self.screen.0.saturating_sub(self.sidebar_width_cols() + 1)
                } else {
                    self.screen.0
                };
                if slot_w >= 120 { DiffLayout::Split } else { DiffLayout::Inline }
            }
        }
    }

    pub(crate) fn open_diff_page(&mut self, kind: PageKind, source: DiffSource, back: Option<TabId>) {
        let req = self.next_request();
        self.diff_pages.insert(
            kind,
            DiffPage {
                source: source.clone(),
                doc: None,
                rows: Vec::new(),
                layout: None,
                scroll: 0,
                cursor: 0,
                request: req,
                back,
            },
        );
        self.open_page(kind);
        let root = self.root.clone();
        let remote_host = self.remote_host().map(str::to_string);
        self.spawn(move || {
            let mut doc = if let Some(host) = remote_host {
                remote_diff_doc(&host, &root, &source, kind)
            } else {
                match source {
                    DiffSource::Working(paths) => core::git::working_diff(&root, paths.as_deref()),
                    DiffSource::Commit(oid) => core::git::commit_diff(&root, &oid),
                    DiffSource::Compare(base) => core::git::compare_diff(&root, &base),
                    DiffSource::PullRequest(pr) => core::git::pull_request_diff(&root, &pr),
                }
            };
            doc.kind = kind;
            Some(BgMessage::Diff { request: req, doc })
        });
    }

    pub(crate) fn rebuild_diff_rows(&mut self, kind: PageKind) {
        let default_layout = self.resolved_diff_layout();
        if let Some(page) = self.diff_pages.get_mut(&kind) {
            let layout = page.layout.unwrap_or(default_layout);
            if let Some(doc) = &page.doc {
                page.rows = core::diff::diff_rows(doc, layout);
                if page.cursor >= page.rows.len() {
                    page.cursor = page.rows.len().saturating_sub(1);
                }
            }
        }
    }

    pub(crate) fn open_commit_graph(&mut self) {
        let req = self.next_request();
        self.req.graph = req;
        self.graph.loading = true;
        self.graph.request = req;
        self.open_page(PageKind::Graph);
        let root = self.root.clone();
        self.spawn(move || Some(BgMessage::CommitGraph { request: req, rows: core::git::commit_graph(&root, 200) }));
    }

    // ── review panel ──

    #[allow(dead_code)]
    pub(crate) fn review_rows(&self) -> Vec<ReviewRow> {
        let mut by_file: BTreeMap<PathBuf, Vec<&ReviewNote>> = BTreeMap::new();
        let mut replies: BTreeMap<&str, Vec<&ReviewNote>> = BTreeMap::new();
        for note in &self.review.notes {
            if let Some(parent) = &note.parent {
                replies.entry(parent.as_str()).or_default().push(note);
            } else {
                by_file.entry(PathBuf::from(&note.path)).or_default().push(note);
            }
        }
        let mut out = Vec::new();
        for (path, mut roots) in by_file {
            roots.sort_by_key(|n| (n.line, n.at));
            let collapsed = self.review.collapsed.contains(&path);
            let count = roots.len();
            out.push(ReviewRow::File { rel: self.rel(&path), path: path.clone(), count, collapsed });
            if !collapsed {
                for note in roots {
                    let reps = replies.get(note.id.as_str()).cloned().unwrap_or_default();
                    out.push(ReviewRow::Note { note: note.clone(), depth: 0, replies: reps.len() });
                    for rep in reps {
                        out.push(ReviewRow::Note { note: rep.clone(), depth: 1, replies: 0 });
                    }
                }
            }
        }
        out
    }

    #[allow(dead_code)]
    pub(crate) fn review_move(&mut self, delta: isize) {
        let rows = self.review_rows();
        if rows.is_empty() {
            return;
        }
        self.review.cursor = (self.review.cursor as isize + delta).clamp(0, rows.len() as isize - 1) as usize;
        let h = self.hit.viewports.sidebar_list.max(1) as usize;
        follow_scroll(self.review.cursor, &mut self.review.scroll, h);
        if let Some(ReviewRow::Note { note, .. }) = rows.get(self.review.cursor) {
            let card_id = note.parent.clone().unwrap_or_else(|| note.id.clone());
            self.review.card = Some(card_id);
            self.bump_deco();
            let path = PathBuf::from(&note.path);
            if path.exists() {
                let focus_before = self.focus;
                if self.open_file(&path, true) {
                    self.goto_pos(note.line, 0);
                }
                self.focus = focus_before;
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn review_activate(&mut self, idx: usize) {
        let rows = self.review_rows();
        let Some(row) = rows.get(idx).cloned() else { return };
        self.review.cursor = idx;
        match row {
            ReviewRow::File { path, collapsed, .. } => {
                if collapsed {
                    self.review.collapsed.remove(&path);
                } else {
                    self.review.collapsed.insert(path);
                }
            }
            ReviewRow::Note { note, .. } => {
                let card_id = note.parent.clone().unwrap_or_else(|| note.id.clone());
                self.review.card = Some(card_id);
                self.bump_deco();
                self.open_at(&PathBuf::from(&note.path), note.line, 0);
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn review_fold(&mut self, collapse: bool) {
        let rows = self.review_rows();
        if let Some(ReviewRow::File { path, .. }) = rows.get(self.review.cursor) {
            if collapse {
                self.review.collapsed.insert(path.clone());
            } else {
                self.review.collapsed.remove(path);
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn review_collapse_all(&mut self) {
        for n in &self.review.notes {
            self.review.collapsed.insert(PathBuf::from(&n.path));
        }
    }

    pub(crate) fn review_add(&mut self, path: PathBuf, line: usize, end_line: usize, kind: NoteKind, body: String) {
        let id = core::review::new_note_id();
        let note = ReviewNote {
            id: id.clone(),
            path: path.to_string_lossy().into_owned(),
            line,
            end_line: end_line.max(line),
            kind,
            body,
            at: core::now_ms(),
            parent: None,
            author: None,
        };
        self.review.seen.insert(id.clone());
        self.review.notes.push(note);
        self.review.card = Some(id);
        self.bump_deco();
        self.save_review_notes();
        self.say(format!("Added {} note", kind.label().to_lowercase()));
    }

    pub(crate) fn review_reply(&mut self, parent_id: String, body: String) {
        let Some(parent) = self.review.notes.iter().find(|n| n.id == parent_id).cloned() else {
            self.warn("The remark this answers is gone");
            return;
        };
        let id = core::review::new_note_id();
        let reply = ReviewNote {
            id: id.clone(),
            path: parent.path,
            line: parent.line,
            end_line: parent.end_line,
            kind: parent.kind,
            body,
            at: core::now_ms(),
            parent: Some(parent_id.clone()),
            author: None,
        };
        self.review.seen.insert(id);
        self.review.notes.push(reply);
        self.review.card = Some(parent_id);
        self.bump_deco();
        self.save_review_notes();
        self.say("Added reply");
    }

    #[allow(dead_code)]
    pub(crate) fn review_remove_selected(&mut self) {
        let rows = self.review_rows();
        let Some(ReviewRow::Note { note, .. }) = rows.get(self.review.cursor) else { return };
        let id = note.id.clone();
        self.review.notes.retain(|n| n.id != id && n.parent.as_deref() != Some(id.as_str()));
        if self.review.card.as_deref() == Some(id.as_str()) {
            self.review.card = None;
        }
        self.bump_deco();
        self.save_review_notes();
        self.say("Removed review note");
    }

    pub(crate) fn review_clear(&mut self) {
        if self.review.notes.is_empty() {
            self.say("No review notes to clear");
            return;
        }
        self.review.notes.clear();
        self.review.card = None;
        self.bump_deco();
        self.save_review_notes();
        self.say("Cleared review notes");
    }

    pub(crate) fn save_review_notes(&mut self) {
        if !self.persist {
            return;
        }
        if let Err(e) = core::review::save_notes(
            &self.paths.review_file,
            &self.root,
            &self.review.notes,
            Some(&self.review.seen),
            core::now_ms(),
        ) {
            self.error(format!("Could not save review notes: {e}"));
        }
    }

    pub(crate) fn reload_review_notes(&mut self) {
        if let Some(notes) = core::review::read_notes(&self.paths.review_file, &self.root) {
            for n in &notes {
                self.review.seen.insert(n.id.clone());
            }
            self.review.notes = notes;
        }
    }

    // ── extensions panel ──

    pub(crate) fn ext_rows(&self) -> Vec<ExtensionRow> {
        let q = self.ext.query.as_ref().map(|f| f.value.trim().to_lowercase()).unwrap_or_default();
        let matches = |e: &Extension| {
            q.is_empty()
                || e.manifest.name.to_lowercase().contains(&q)
                || e.manifest.id.to_lowercase().contains(&q)
                || e.manifest.description.to_lowercase().contains(&q)
        };
        let mut installed: Vec<&Extension> = self.extensions.extensions.iter().filter(|e| !e.builtin && matches(e)).collect();
        let mut builtin: Vec<&Extension> = self.extensions.extensions.iter().filter(|e| e.builtin && matches(e)).collect();
        installed.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
        builtin.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
        let mut out = Vec::new();
        for (label, list) in [("Installed", installed), ("Built-in", builtin)] {
            if list.is_empty() {
                continue;
            }
            let collapsed = self.ext.collapsed.contains(label);
            out.push(ExtensionRow::Section { label: label.to_string(), count: list.len(), collapsed });
            if !collapsed {
                for e in list {
                    out.push(ExtensionRow::Item {
                        id: e.manifest.id.clone(),
                        name: e.manifest.name.clone(),
                        description: e.manifest.description.clone(),
                        version: e.manifest.version.clone(),
                        installed: !e.builtin,
                        enabled: !e.disabled,
                        builtin: e.builtin,
                        update_available: false,
                        categories: e.categories.clone(),
                    });
                }
            }
        }
        out
    }

    pub(crate) fn ext_move(&mut self, delta: isize) {
        let rows = self.ext_rows();
        if rows.is_empty() {
            return;
        }
        self.ext.cursor = (self.ext.cursor as isize + delta).clamp(0, rows.len() as isize - 1) as usize;
        let h = self.hit.viewports.sidebar_list.max(1) as usize;
        follow_scroll(self.ext.cursor, &mut self.ext.scroll, h);
    }

    pub(crate) fn ext_fold(&mut self, collapse: bool) {
        let rows = self.ext_rows();
        if let Some(ExtensionRow::Section { label, .. }) = rows.get(self.ext.cursor) {
            if collapse {
                self.ext.collapsed.insert(label.clone());
            } else {
                self.ext.collapsed.remove(label);
            }
        }
    }

    pub(crate) fn ext_activate(&mut self) {
        let rows = self.ext_rows();
        let Some(row) = rows.get(self.ext.cursor).cloned() else { return };
        match row {
            ExtensionRow::Section { label, collapsed, .. } => {
                if collapsed {
                    self.ext.collapsed.remove(&label);
                } else {
                    self.ext.collapsed.insert(label);
                }
            }
            ExtensionRow::Item { id, name, enabled, .. } => {
                let mut disabled = self.user_config.disabled_extensions.clone();
                if enabled {
                    if !disabled.contains(&id) {
                        disabled.push(id);
                    }
                    self.say(format!("Disabled {name}"));
                } else {
                    disabled.retain(|x| x != &id);
                    self.say(format!("Enabled {name}"));
                }
                self.patch_user("disabledExtensions", serde_json::json!(disabled));
            }
        }
    }

    // ── diagnostics helpers ──

    pub(crate) fn all_diagnostics(&self) -> Vec<Diagnostic> {
        let mut out: Vec<Diagnostic> = self
            .diagnostics
            .values()
            .flat_map(|by_srv| by_srv.values().flat_map(|v| v.iter().cloned()))
            .collect();
        out.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)).then(a.col.cmp(&b.col)));
        out
    }

    pub(crate) fn file_diagnostics(&self, path: &Path) -> Vec<Diagnostic> {
        let mut out: Vec<Diagnostic> = self
            .diagnostics
            .get(path)
            .map(|m| m.values().flat_map(|v| v.iter().cloned()).collect())
            .unwrap_or_default();
        out.sort_by(|a, b| a.line.cmp(&b.line).then(a.col.cmp(&b.col)).then(a.severity.cmp(&b.severity)));
        out
    }

    pub(crate) fn worst_severity(&self, path: &Path) -> Option<Severity> {
        self.diagnostics.get(path).and_then(|m| m.values().flatten().map(|d| d.severity).min())
    }

    // ── servers panel (file-explorer FLEET + LXC containers) & remote switching ──

    pub(crate) fn refresh_servers(&mut self) {
        let req = self.next_request();
        self.req.servers = req;
        let cfg_servers = self.config.servers.clone();
        self.spawn(move || {
            let servers = core::servers::discover_servers(&cfg_servers);
            Some(BgMessage::ServersDiscovered { req, servers })
        });
    }

    /// Probe all primary fleet hosts (Local, Herdr, Config) in parallel for disk capacity,
    /// reachability, and Proxmox LXC containers.
    pub(crate) fn probe_primary_fleet(&mut self) {
        if !self.persist {
            return;
        }
        let req = self.next_request();
        self.req.server_probe = req;
        let targets: Vec<(String, Option<String>)> = self
            .servers
            .entries
            .iter()
            .filter(|s| s.source != ServerSource::SshConfig)
            .map(|s| (s.id.clone(), s.host.clone()))
            .collect();
        for (server_id, host) in targets {
            let tx = self.tx.clone();
            std::thread::spawn(move || match host {
                None => {
                    let disk_summary = core::remote::query_capacity(None);
                    let _ = tx.send(AppEvent::Bg(Box::new(BgMessage::ServerProbed {
                        req,
                        server_id,
                        dq_available: true,
                        disk_summary,
                        error: None,
                    })));
                }
                Some(h) => match core::remote::probe(&h) {
                    Ok(probe) => {
                        let disk_summary = core::remote::query_capacity(Some(&h)).or(probe.disk_summary);
                        let _ = tx.send(AppEvent::Bg(Box::new(BgMessage::ServerProbed {
                            req,
                            server_id: server_id.clone(),
                            dq_available: probe.dq_available,
                            disk_summary,
                            error: None,
                        })));
                        if let Ok(containers) = core::remote::list_containers(&h)
                            && !containers.is_empty()
                        {
                            let _ = tx.send(AppEvent::Bg(Box::new(BgMessage::ServerContainersLoaded {
                                req,
                                server_id,
                                containers,
                            })));
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::Bg(Box::new(BgMessage::ServerProbed {
                            req,
                            server_id,
                            dq_available: false,
                            disk_summary: None,
                            error: Some(e),
                        })));
                    }
                },
            });
        }
    }

    /// Flattened FLEET items: primary fleet hosts (+ expanded LXC containers) followed by
    /// a collapsible `SSH CONFIG` section.
    pub(crate) fn server_panel_items(&self) -> Vec<ServerPanelItem> {
        let mut items = Vec::new();
        let mut ssh_hosts: Vec<&ServerEntry> = Vec::new();
        for s in &self.servers.entries {
            if s.source == ServerSource::SshConfig {
                ssh_hosts.push(s);
                continue;
            }
            let any_ct_active = s.id == self.servers.active_id
                && s.containers.iter().any(|c| {
                    c.mountpoint
                        .as_deref()
                        .is_some_and(|mp| !mp.is_empty() && self.root.starts_with(mp))
                });
            items.push(ServerPanelItem::Host(ServerRow {
                id: s.id.clone(),
                label: s.label.clone(),
                host: s.host.clone(),
                root: s.root.clone(),
                source: s.source,
                status: s.status.clone(),
                disk_summary: s.disk_summary.clone(),
                dq_available: s.dq_available,
                containers: s.containers.clone(),
                containers_expanded: s.containers_expanded,
                active: s.id == self.servers.active_id && !any_ct_active,
            }));
            if s.containers_expanded {
                for c in &s.containers {
                    let active = s.id == self.servers.active_id
                        && c.mountpoint
                            .as_deref()
                            .is_some_and(|mp| !mp.is_empty() && self.root.starts_with(mp));
                    items.push(ServerPanelItem::Container {
                        server_id: s.id.clone(),
                        host: s.host.clone(),
                        container: c.clone(),
                        active,
                    });
                }
            }
        }
        if !ssh_hosts.is_empty() {
            items.push(ServerPanelItem::Section {
                label: "SSH CONFIG".into(),
                count: ssh_hosts.len(),
                collapsed: self.servers.ssh_section_collapsed,
            });
            if !self.servers.ssh_section_collapsed {
                for s in ssh_hosts {
                    items.push(ServerPanelItem::Host(ServerRow {
                        id: s.id.clone(),
                        label: s.label.clone(),
                        host: s.host.clone(),
                        root: s.root.clone(),
                        source: s.source,
                        status: s.status.clone(),
                        disk_summary: s.disk_summary.clone(),
                        dq_available: s.dq_available,
                        containers: s.containers.clone(),
                        containers_expanded: s.containers_expanded,
                        active: s.id == self.servers.active_id,
                    }));
                }
            }
        }
        items
    }

    pub(crate) fn servers_move(&mut self, delta: isize) {
        let len = self.server_panel_items().len();
        if len == 0 {
            return;
        }
        self.servers.cursor = (self.servers.cursor as isize + delta).clamp(0, len as isize - 1) as usize;
        let h = self.hit.viewports.sidebar_list.max(1) as usize;
        follow_scroll(self.servers.cursor, &mut self.servers.scroll, h);
    }

    pub(crate) fn servers_activate(&mut self, idx: usize) {
        let items = self.server_panel_items();
        let Some(item) = items.get(idx).cloned() else { return };
        self.servers.cursor = idx;
        match item {
            ServerPanelItem::Section { .. } => {
                self.servers.ssh_section_collapsed = !self.servers.ssh_section_collapsed;
            }
            ServerPanelItem::Host(row) => {
                self.connect_server_at(&row.id, None);
            }
            ServerPanelItem::Container { server_id, container, .. } => {
                if let Some(mp) = container.mountpoint.filter(|m| !m.is_empty()) {
                    self.connect_server_at(&server_id, Some(PathBuf::from(mp)));
                } else {
                    self.warn(format!("Container {} ({}) has no host mountpoint", container.name, container.id));
                }
            }
        }
    }

    pub(crate) fn servers_toggle_expand(&mut self, idx: usize, force: Option<bool>) {
        let items = self.server_panel_items();
        let Some(item) = items.get(idx).cloned() else { return };
        match item {
            ServerPanelItem::Section { .. } => {
                let expand = force.unwrap_or(self.servers.ssh_section_collapsed);
                self.servers.ssh_section_collapsed = !expand;
            }
            ServerPanelItem::Host(row) => {
                if let Some(entry) = self.servers.entries.iter_mut().find(|e| e.id == row.id) {
                    if !entry.containers.is_empty() {
                        entry.containers_expanded = force.unwrap_or(!entry.containers_expanded);
                    }
                }
            }
            ServerPanelItem::Container { server_id, .. } => {
                if force == Some(false) {
                    if let Some(entry) = self.servers.entries.iter_mut().find(|e| e.id == server_id) {
                        entry.containers_expanded = false;
                    }
                    let next_items = self.server_panel_items();
                    if let Some(pos) = next_items
                        .iter()
                        .position(|i| matches!(i, ServerPanelItem::Host(r) if r.id == server_id))
                    {
                        self.servers.cursor = pos;
                    }
                }
            }
        }
    }

    pub(crate) fn connect_server(&mut self, server_id: &str) {
        self.connect_server_at(server_id, None);
    }

    pub(crate) fn connect_server_at(&mut self, server_id: &str, custom_root: Option<PathBuf>) {
        if server_id == self.servers.active_id && server_id == "local" && custom_root.is_none() {
            self.sidebar_view = SidebarView::Files;
            self.say("Already on local");
            return;
        }
        let Some(entry) = self.servers.entries.iter().find(|s| s.id == server_id).cloned() else {
            return;
        };
        if entry.host.is_none() {
            // Switch back to local machine.
            self.servers.active_id = entry.id.clone();
            self.servers.connecting = false;
            self.root = custom_root.unwrap_or_else(|| self.servers.local_root.clone());
            self.reset_server_workspace();
            if self.persist {
                if let Some(w) = core::fs::watch_tree(&self.root, self.tx.clone()) {
                    self.watchers.push(w);
                }
                if let Some(w) = core::review::watch_notes(&self.paths.review_file, self.tx.clone()) {
                    self.watchers.push(w);
                }
                if self.config.lsp {
                    self.start_lsp();
                }
            }
            self.refresh_tree();
            self.refresh_git();
            let root = self.root.clone();
            self.request_dir_sizes(&root);
            self.sidebar_view = SidebarView::Files;
            self.say(format!("Switched to {}", entry.label));
            return;
        }
        let Some(host) = entry.host.clone() else { return };

        // Instant 0 ms switch when switching to a cached root/container mountpoint on this host!
        if let Some(ref target_root) = custom_root
            && let Some(cached) = self.servers.remote_dir_cache.get(&(entry.id.clone(), target_root.clone())).cloned()
        {
            self.servers.active_id = entry.id.clone();
            self.root = target_root.clone();
            self.reset_server_workspace();
            self.tree.remote_children.insert(target_root.clone(), cached.clone());
            self.refresh_tree();
            self.prefetch_remote_children(&entry.id, &host, &cached);
            self.request_dir_sizes(target_root);
            self.refresh_git();
            self.sidebar_view = SidebarView::Files;
            self.focus = Focus::Tree;
            self.say(format!("Opened {} on {}", basename(target_root), entry.label));
            return;
        }

        let configured_root = custom_root
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| entry.root.clone());
        let req = self.next_request();
        self.req.server_connect = req;
        self.servers.connecting = true;
        if let Some(s) = self.servers.entries.iter_mut().find(|s| s.id == server_id)
            && !matches!(s.status, ServerStatus::Connected)
        {
            s.status = ServerStatus::Connecting;
        }
        let label = match &custom_root {
            Some(p) => format!("Opening {} on {}", basename(p), entry.label),
            None => format!("Connecting to {}", entry.label),
        };
        self.set_busy(label);
        let sid = entry.id.clone();
        let show_dotfiles = self.config.show_dotfiles;
        let already_connected = matches!(entry.status, ServerStatus::Connected);
        let prev_dq = entry.dq_available;
        let prev_disk = entry.disk_summary.clone();
        self.spawn(move || {
            if already_connected && !configured_root.is_empty() && configured_root != "~" {
                let root = PathBuf::from(&configured_root);
                return match core::remote::list_dir(&host, &root, show_dotfiles) {
                    Ok(nodes) => Some(BgMessage::ServerConnected {
                        req,
                        server_id: sid,
                        root,
                        nodes,
                        dq_available: prev_dq,
                        disk_summary: prev_disk,
                        error: None,
                    }),
                    Err(e) => Some(BgMessage::ServerConnected {
                        req,
                        server_id: sid,
                        root,
                        nodes: Vec::new(),
                        dq_available: prev_dq,
                        disk_summary: prev_disk,
                        error: Some(e.to_string()),
                    }),
                };
            }
            match core::remote::probe(&host) {
                Ok(probe) => {
                    let root = if !configured_root.is_empty() && configured_root != "~" {
                        PathBuf::from(&configured_root)
                    } else {
                        probe.root
                    };
                    let disk_summary = core::remote::query_capacity(Some(&host)).or(probe.disk_summary);
                    match core::remote::list_dir(&host, &root, show_dotfiles) {
                        Ok(nodes) => Some(BgMessage::ServerConnected {
                            req,
                            server_id: sid,
                            root,
                            nodes,
                            dq_available: probe.dq_available,
                            disk_summary,
                            error: None,
                        }),
                        Err(e) => Some(BgMessage::ServerConnected {
                            req,
                            server_id: sid,
                            root,
                            nodes: Vec::new(),
                            dq_available: probe.dq_available,
                            disk_summary,
                            error: Some(e.to_string()),
                        }),
                    }
                }
                Err(e) => Some(BgMessage::ServerConnected {
                    req,
                    server_id: sid,
                    root: PathBuf::from(&configured_root),
                    nodes: Vec::new(),
                    dq_available: false,
                    disk_summary: None,
                    error: Some(e),
                }),
            }
        });
    }

    pub(crate) fn reset_server_workspace(&mut self) {
        if let Some(mut lsp) = self.lsp.take() {
            lsp.shutdown();
        }
        self.watchers.clear();
        self.tabs.clear();
        self.active = None;
        self.preview_tab = None;
        self.preview = None;
        self.buffers.clear();
        self.rendered.clear();
        self.closed.clear();
        self.back.clear();
        self.forward.clear();
        self.diff_pages.clear();
        self.graph = GraphPage::default();
        self.diagnostics.clear();
        self.problem_card = None;
        self.file_list = None;
        self.editor_slot_cache = None;
        self.last_view = None;
        self.tree.expanded.clear();
        self.tree.rows.clear();
        self.tree.cursor = 0;
        self.tree.scroll = 0;
        self.tree.marked.clear();
        self.tree.dir_sizes.clear();
        self.tree.remote_children.clear();
        self.git = GitUi::default();
        self.bump_deco();
    }

    // ── git directory status precomputation (O(G * depth) once per git refresh) ──

    pub(crate) fn rebuild_git_dir_status(&mut self) {
        self.git.dir_status.clear();
        let rank = |s: FileStatus| match s {
            FileStatus::Untracked => 0,
            FileStatus::Added => 1,
            FileStatus::Deleted => 2,
            FileStatus::Modified => 3,
        };
        for (p, &st) in &self.git.repo.status {
            let mut cur = p.parent();
            while let Some(dir) = cur {
                if !dir.starts_with(&self.root) {
                    break;
                }
                self.git
                    .dir_status
                    .entry(dir.to_path_buf())
                    .and_modify(|best| {
                        if rank(st) < rank(*best) {
                            *best = st;
                        }
                    })
                    .or_insert(st);
                if dir == self.root {
                    break;
                }
                cur = dir.parent();
            }
        }
    }

    pub(crate) fn inherited_status(&self, dir: &Path) -> Option<FileStatus> {
        self.git.dir_status.get(dir).copied()
    }
}

/// Sort sibling groups in a flattened tree descending by `size_bytes`, keeping each
/// directory's descendants attached immediately beneath it.
fn sort_tree_by_size_desc(rows: &mut Vec<TreeNode>) {
    fn sort_range(nodes: &[TreeNode], out: &mut Vec<TreeNode>) {
        if nodes.is_empty() {
            return;
        }
        let base_depth = nodes[0].depth;
        let mut blocks: Vec<(u64, String, &[TreeNode])> = Vec::new();
        let mut i = 0;
        while i < nodes.len() {
            let start = i;
            i += 1;
            while i < nodes.len() && nodes[i].depth > base_depth {
                i += 1;
            }
            let sz = nodes[start].size_bytes.unwrap_or(0);
            blocks.push((sz, nodes[start].name.to_lowercase(), &nodes[start..i]));
        }
        blocks.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_, _, block) in blocks {
            out.push(block[0].clone());
            if block.len() > 1 {
                sort_range(&block[1..], out);
            }
        }
    }
    let mut sorted = Vec::with_capacity(rows.len());
    sort_range(rows, &mut sorted);
    *rows = sorted;
}

/// Parse remote `git status --porcelain=v1 -b` output into a `GitRepoState`.
fn remote_git_state(host: &str, root: &Path) -> GitRepoState {
    let Ok(out) = core::remote::git_run(host, root, &["status", "--porcelain=v1", "-b"]) else {
        return GitRepoState::default();
    };
    let mut state = GitRepoState {
        in_repo: true,
        toplevel: Some(root.to_path_buf()),
        ..Default::default()
    };
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("## ") {
            let branch = rest
                .split("...")
                .next()
                .unwrap_or(rest)
                .trim_start_matches("No commits yet on ")
                .trim();
            if !branch.is_empty() && !branch.starts_with("HEAD (") {
                state.branch = Some(branch.to_string());
            }
            continue;
        }
        if line.len() < 4 {
            continue;
        }
        let bytes = line.as_bytes();
        let (x, y) = (bytes[0] as char, bytes[1] as char);
        let rel = line[3..].trim().to_string();
        let abs = root.join(&rel);
        if x == '?' && y == '?' {
            state.status.insert(abs.clone(), FileStatus::Untracked);
            state.changes.push(FileChange {
                path: abs,
                rel,
                status: FileStatus::Untracked,
                area: ChangeArea::Untracked,
                old_rel: None,
            });
            continue;
        }
        if x != ' ' {
            let st = match x {
                'A' => FileStatus::Added,
                'D' => FileStatus::Deleted,
                _ => FileStatus::Modified,
            };
            state.status.insert(abs.clone(), st);
            state.changes.push(FileChange {
                path: abs.clone(),
                rel: rel.clone(),
                status: st,
                area: ChangeArea::Staged,
                old_rel: None,
            });
        }
        if y != ' ' {
            let st = match y {
                'D' => FileStatus::Deleted,
                _ => FileStatus::Modified,
            };
            state.status.entry(abs.clone()).or_insert(st);
            state.changes.push(FileChange {
                path: abs,
                rel,
                status: st,
                area: ChangeArea::Unstaged,
                old_rel: None,
            });
        }
    }
    state
}

fn remote_diff_doc(host: &str, root: &Path, source: &DiffSource, kind: PageKind) -> DiffDoc {
    let args: Vec<String> = match source {
        DiffSource::Working(Some(paths)) => {
            let mut a = vec!["diff".into(), "HEAD".into(), "--".into()];
            for p in paths {
                let rel = p.strip_prefix(root).unwrap_or(p);
                a.push(rel.to_string_lossy().into_owned());
            }
            a
        }
        DiffSource::Working(None) => vec!["diff".into(), "HEAD".into()],
        DiffSource::Commit(oid) => vec!["show".into(), "--format=".into(), oid.clone()],
        DiffSource::Compare(base) => vec!["diff".into(), format!("{base}...HEAD")],
        DiffSource::PullRequest(_) => vec!["diff".into(), "HEAD".into()],
    };
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let patch = core::remote::git_run(host, root, &refs).unwrap_or_default();
    let files = core::diff::parse_unified(root, &patch);
    DiffDoc {
        kind,
        title: kind.title().to_string(),
        subtitle: Some(format!("remote: {host}")),
        files,
        empty: "No file changes.".into(),
    }
}

pub(crate) fn follow_scroll(cursor: usize, scroll: &mut usize, height: usize) {
    if height == 0 {
        return;
    }
    if cursor < *scroll {
        *scroll = cursor;
    } else if cursor >= *scroll + height {
        *scroll = cursor + 1 - height;
    }
}

/// Remove collapsed keys whose file is gone.
#[allow(dead_code)]
pub(crate) fn prune_paths(set: &mut HashSet<PathBuf>, valid: &HashSet<PathBuf>) {
    set.retain(|p| valid.contains(p));
}
