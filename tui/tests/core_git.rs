//! Integration tests for `core::git` and `core::diff` using real temporary git repositories.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::slice;

use dq_tui::core::diff::{CONTEXT_LINES, diff_rows, diff_texts, parse_unified, word_spans};
use dq_tui::core::git::{
    branches, change_rows, commit, commit_diff, commit_graph, commit_web_url, compare_diff,
    create_branch, delete_branch, discard, fetch, file_history, head_text, line_marks,
    merge_branch, pull, pull_request, pull_request_diff, push, rename_branch, repo_state,
    set_pr_file_viewed, stage, stash, stash_pop, stashes, switch_branch, sync, undo_commit,
    unstage, working_diff, worktrees,
};
use dq_tui::types::{
    ChangeArea, ChangeRow, DiffLayout, DiffLineKind, DiffRow, FileStatus, GitPanelView,
    LineChangeKind, PageKind, WordSpan,
};
use tempfile::TempDir;

fn git_cmd(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .output()
        .expect("git command should run");
    assert!(
        out.status.success(),
        "git {:?} failed: stdout={} stderr={}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git_cmd(dir.path(), &["init", "-b", "main"]);
    git_cmd(dir.path(), &["config", "user.name", "Tester"]);
    git_cmd(dir.path(), &["config", "user.email", "tester@example.com"]);
    git_cmd(dir.path(), &["config", "commit.gpgsign", "false"]);
    dir
}

fn write_file(dir: &Path, rel: &str, content: &str) -> PathBuf {
    let p = dir.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&p, content).unwrap();
    p
}

#[test]
fn non_repo_returns_empty_state() {
    let dir = tempfile::tempdir().unwrap();
    let st = repo_state(dir.path());
    assert!(!st.in_repo);
    assert!(st.toplevel.is_none());
    assert!(st.branch.is_none());
    assert!(st.changes.is_empty());
    assert!(branches(dir.path()).is_empty());
    assert!(commit_graph(dir.path(), 10).is_empty());
    assert!(head_text(dir.path(), &dir.path().join("a.txt")).is_none());
    assert!(line_marks(dir.path(), &dir.path().join("a.txt"), "hi\n").is_empty());
    let doc = working_diff(dir.path(), None);
    assert!(doc.files.is_empty());
}

#[test]
fn repo_state_rebases_paths_tracks_areas_ignored_and_unborn() {
    let repo = init_repo();
    let root = repo.path();

    // Unborn branch still reports branch name and untracked files with rebased paths.
    let a = write_file(root, "a.txt", "one\ntwo\n");
    write_file(root, ".gitignore", "ignored_dir/\n*.log\n");
    write_file(root, "ignored_dir/secret.txt", "nope\n");
    write_file(root, "debug.log", "log\n");

    let st0 = repo_state(root);
    assert!(st0.in_repo);
    assert_eq!(st0.toplevel.as_deref(), Some(root));
    assert_eq!(st0.branch.as_deref(), Some("main"));
    assert_eq!(st0.status.get(&a), Some(&FileStatus::Untracked));
    assert!(st0.ignored.contains(&root.join("ignored_dir")));
    assert!(st0.ignored.contains(&root.join("debug.log")));

    // Stage & unstage on unborn repo.
    assert!(stage(root, slice::from_ref(&a)).is_ok());
    let st1 = repo_state(root);
    assert!(st1.changes.iter().any(|c| c.rel == "a.txt" && c.area == ChangeArea::Staged));
    // Working diff on unborn repo sees staged file.
    let unborn_diff = working_diff(root, None);
    assert!(unborn_diff.files.iter().any(|f| f.rel == "a.txt" && f.added == 2));

    assert!(unstage(root, slice::from_ref(&a)).is_ok());
    let st2 = repo_state(root);
    assert!(st2.changes.iter().any(|c| c.rel == "a.txt" && c.area == ChangeArea::Untracked));

    // Commit initial files.
    assert!(commit(root, "initial commit", Some(&[a.clone(), root.join(".gitignore")]), false).is_ok());

    // Modify a.txt, stage it, then modify again so it appears in BOTH Staged and Unstaged!
    write_file(root, "a.txt", "one\ntwo-staged\n");
    stage(root, slice::from_ref(&a)).unwrap();
    write_file(root, "a.txt", "one\ntwo-unstaged\n");
    let u = write_file(root, "sub/new.rs", "fn hi() {}\n");

    let st3 = repo_state(root);
    assert!(st3.changes.iter().any(|c| c.path == a && c.area == ChangeArea::Staged));
    assert!(st3.changes.iter().any(|c| c.path == a && c.area == ChangeArea::Unstaged));
    assert!(st3.changes.iter().any(|c| c.path == u && c.area == ChangeArea::Untracked));

    // Verify change_rows on real changes.
    let rows = change_rows(&st3.changes, GitPanelView::Tree, &HashSet::new());
    assert!(rows.iter().any(|r| matches!(r, ChangeRow::Section { area: ChangeArea::Staged, .. })));
    assert!(rows.iter().any(|r| matches!(r, ChangeRow::Section { area: ChangeArea::Unstaged, .. })));
    assert!(rows.iter().any(|r| matches!(r, ChangeRow::Section { area: ChangeArea::Untracked, .. })));
    assert!(rows.iter().any(|r| matches!(r, ChangeRow::Dir { area: ChangeArea::Untracked, path, .. } if path == "sub")));
}

#[test]
fn head_text_and_line_marks_detect_added_modified_and_deleted() {
    let repo = init_repo();
    let root = repo.path();
    let p = write_file(root, "code.rs", "a\nb\nc\nd\ne\n");
    commit(root, "add code.rs", Some(slice::from_ref(&p)), false).unwrap();

    assert_eq!(head_text(root, &p).as_deref(), Some("a\nb\nc\nd\ne\n"));

    // Modify line 1 (b -> B), delete line 3 (d), insert line at end (f).
    let live = "a\nB\nc\ne\nf\n";
    let marks = line_marks(root, &p, live);
    assert!(marks.iter().any(|m| m.line == 1 && m.kind == LineChangeKind::Modified));
    assert!(marks.iter().any(|m| m.line == 3 && m.kind == LineChangeKind::DeletedAbove));
    assert!(marks.iter().any(|m| m.line == 4 && m.kind == LineChangeKind::Added));

    // Untracked file has no head_text and no line marks.
    let u = write_file(root, "untracked.rs", "x\ny\n");
    assert!(head_text(root, &u).is_none());
    assert!(line_marks(root, &u, "x\ny\n").is_empty());

    // Once staged, line_marks marks all lines as Added.
    stage(root, slice::from_ref(&u)).unwrap();
    let staged_marks = line_marks(root, &u, "x\ny\n");
    assert_eq!(staged_marks.len(), 2);
    assert!(staged_marks.iter().all(|m| m.kind == LineChangeKind::Added));
}

#[test]
fn discard_restores_tracked_and_deletes_untracked_and_staged_new() {
    let repo = init_repo();
    let root = repo.path();
    let tracked = write_file(root, "tracked.txt", "original\n");
    commit(root, "init", Some(slice::from_ref(&tracked)), false).unwrap();

    write_file(root, "tracked.txt", "dirty\n");
    stage(root, slice::from_ref(&tracked)).unwrap();
    write_file(root, "tracked.txt", "dirtier\n");

    let untracked = write_file(root, "temp.txt", "ephemeral\n");
    let staged_new = write_file(root, "brand_new.txt", "hello\n");
    stage(root, slice::from_ref(&staged_new)).unwrap();

    let st = repo_state(root);
    assert!(discard(root, &st.changes).is_ok());

    assert_eq!(fs::read_to_string(&tracked).unwrap(), "original\n");
    assert!(!untracked.exists());
    assert!(!staged_new.exists());
    assert!(repo_state(root).changes.is_empty());
}

#[test]
fn commit_amend_undo_commit_diff_and_working_diff_with_binary() {
    let repo = init_repo();
    let root = repo.path();
    let f1 = write_file(root, "hello.txt", "line 1\nline 2\nline 3\n");
    let msg1 = commit(root, "first commit", Some(slice::from_ref(&f1)), false).unwrap();
    assert!(msg1.contains("Committed 1 file"), "got: {msg1}");

    let oid1 = git_cmd(root, &["rev-parse", "HEAD"]);
    let root_diff = commit_diff(root, &oid1);
    assert_eq!(root_diff.kind, PageKind::Commit);
    assert!(root_diff.title.contains("first commit"));
    assert_eq!(root_diff.files.len(), 1);
    assert_eq!(root_diff.files[0].status, FileStatus::Added);
    assert_eq!(root_diff.files[0].added, 3);

    // Second commit + amend + undo.
    write_file(root, "hello.txt", "line 1\nline TWO\nline 3\n");
    commit(root, "second commit", Some(slice::from_ref(&f1)), false).unwrap();
    commit(root, "second commit amended", None, true).unwrap();
    let oid2 = git_cmd(root, &["rev-parse", "HEAD"]);
    let d2 = commit_diff(root, &oid2);
    assert!(d2.title.contains("second commit amended"));
    assert_eq!(d2.files[0].added, 1);
    assert_eq!(d2.files[0].removed, 1);

    // Undo second commit -> changes remain staged.
    undo_commit(root).unwrap();
    assert_eq!(git_cmd(root, &["rev-parse", "HEAD"]), oid1);
    let st = repo_state(root);
    assert!(st.changes.iter().any(|c| c.rel == "hello.txt" && c.area == ChangeArea::Staged));

    // Add untracked text + binary file, check working_diff full and path-filtered.
    let bin_path = root.join("pic.bin");
    fs::write(&bin_path, b"\x89PNG\r\n\x1a\n\x00\x00\x00IHDR").unwrap();
    let txt_path = write_file(root, "notes.txt", "note a\nnote b\n");

    let all = working_diff(root, None);
    assert_eq!(all.files.len(), 3);
    assert!(all.files.iter().any(|f| f.rel == "pic.bin" && f.binary));
    assert!(all.files.iter().any(|f| f.rel == "notes.txt" && f.added == 2));

    let only_notes = working_diff(root, Some(slice::from_ref(&txt_path)));
    assert_eq!(only_notes.files.len(), 1);
    assert_eq!(only_notes.files[0].rel, "notes.txt");

    let rows = diff_rows(&all, DiffLayout::Split);
    assert!(rows.iter().any(|r| matches!(r, DiffRow::Binary { .. })));
    assert!(rows.iter().any(|r| matches!(r, DiffRow::Split { left: Some(_), right: Some(_), .. })));
}

#[test]
fn branches_merge_compare_diff_graph_and_file_history() {
    let repo = init_repo();
    let root = repo.path();
    let f = write_file(root, "app.txt", "base\n");
    commit(root, "base commit", Some(slice::from_ref(&f)), false).unwrap();

    create_branch(root, "feature", None).unwrap();
    let feat_file = write_file(root, "feat.txt", "feat line 1\nfeat line 2\n");
    commit(root, "add feature", Some(slice::from_ref(&feat_file)), false).unwrap();

    // Diverge main too so merge-base differs from main tip.
    switch_branch(root, "main").unwrap();
    let main_file = write_file(root, "main_only.txt", "main change\n");
    commit(root, "main advance", Some(slice::from_ref(&main_file)), false).unwrap();

    // Switch back to feature and compare against main (merge-base): should show ONLY feat.txt!
    switch_branch(root, "feature").unwrap();
    let cmp = compare_diff(root, "main");
    assert_eq!(cmp.kind, PageKind::Compare);
    assert_eq!(cmp.title, "Changes against main");
    assert_eq!(cmp.files.len(), 1);
    assert_eq!(cmp.files[0].rel, "feat.txt");

    // Rename, merge, delete branch.
    rename_branch(root, "feature", "feat-renamed").unwrap();
    switch_branch(root, "main").unwrap();
    merge_branch(root, "feat-renamed").unwrap();
    delete_branch(root, "feat-renamed", false).unwrap();

    let brs = branches(root);
    assert_eq!(brs.len(), 1);
    assert_eq!(brs[0].name, "main");
    assert!(brs[0].current);
    assert!(!brs[0].remote);

    // Commit graph contains box-drawing glyphs and commit subjects.
    let graph = commit_graph(root, 20);
    assert!(graph.iter().any(|r| r.subject == "add feature"));
    assert!(graph.iter().any(|r| r.graph.contains('●')));
    assert!(graph.iter().any(|r| r.refs.iter().any(|rf| rf.contains("main"))));

    // File history follows renames.
    git_cmd(root, &["mv", "app.txt", "app_moved.txt"]);
    commit(root, "rename app", None, false).unwrap();
    let hist = file_history(root, &root.join("app_moved.txt"), 10);
    assert_eq!(hist.len(), 2);
    assert_eq!(hist[0].1, "rename app");
    assert_eq!(hist[1].1, "base commit");
}

#[test]
fn push_pull_fetch_sync_remote_branch_and_web_url() {
    let bare = tempfile::tempdir().unwrap();
    git_cmd(bare.path(), &["init", "--bare", "-b", "main"]);

    let repo = init_repo();
    let root = repo.path();
    let f = write_file(root, "a.txt", "v1\n");
    commit(root, "v1", Some(slice::from_ref(&f)), false).unwrap();
    git_cmd(root, &["remote", "add", "origin", bare.path().to_str().unwrap()]);

    // No upstream yet.
    let st0 = repo_state(root);
    assert_eq!(st0.upstream.as_ref().and_then(|u| u.name.as_deref()), None);

    // Push sets upstream!
    push(root).unwrap();
    let st1 = repo_state(root);
    assert_eq!(st1.upstream.as_ref().and_then(|u| u.name.as_deref()), Some("origin/main"));
    assert_eq!(st1.upstream.as_ref().map(|u| (u.ahead, u.behind)), Some((0, 0)));

    // Second clone pushes another commit to bare remote.
    let clone2 = tempfile::tempdir().unwrap();
    git_cmd(clone2.path(), &["clone", bare.path().to_str().unwrap(), "."]);
    git_cmd(clone2.path(), &["config", "user.name", "Other"]);
    git_cmd(clone2.path(), &["config", "user.email", "other@example.com"]);
    git_cmd(clone2.path(), &["config", "commit.gpgsign", "false"]);
    let f2 = write_file(clone2.path(), "b.txt", "from remote\n");
    commit(clone2.path(), "remote commit", Some(&[f2]), false).unwrap();
    push(clone2.path()).unwrap();

    // Also push a feature branch from clone2 so we can test switching to a remote branch.
    create_branch(clone2.path(), "topic", None).unwrap();
    let f3 = write_file(clone2.path(), "topic.txt", "topic\n");
    commit(clone2.path(), "topic commit", Some(&[f3]), false).unwrap();
    push(clone2.path()).unwrap();

    // Fetch in repo1 -> behind by 1.
    fetch(root).unwrap();
    let st2 = repo_state(root);
    assert_eq!(st2.upstream.as_ref().map(|u| (u.ahead, u.behind)), Some((0, 1)));

    // Pull brings it up to date.
    pull(root).unwrap();
    assert!(root.join("b.txt").exists());
    assert_eq!(repo_state(root).upstream.as_ref().map(|u| (u.ahead, u.behind)), Some((0, 0)));

    // Make a local commit and sync.
    write_file(root, "a.txt", "v2\n");
    commit(root, "v2", Some(&[f]), false).unwrap();
    sync(root).unwrap();
    assert_eq!(repo_state(root).upstream.as_ref().map(|u| (u.ahead, u.behind)), Some((0, 0)));

    // Switch to remote branch `origin/topic` -> creates tracking local branch `topic`.
    let brs = branches(root);
    assert!(brs.iter().any(|b| b.name == "origin/topic" && b.remote));
    switch_branch(root, "origin/topic").unwrap();
    assert_eq!(repo_state(root).branch.as_deref(), Some("topic"));

    // commit_web_url with GitHub remote.
    git_cmd(root, &["remote", "set-url", "origin", "git@github.com:letstri/druk.git"]);
    let head = git_cmd(root, &["rev-parse", "HEAD"]);
    assert_eq!(
        commit_web_url(root, &head).as_deref(),
        Some(format!("https://github.com/letstri/druk/commit/{head}").as_str())
    );
}

#[test]
fn stash_and_worktrees_work_end_to_end() {
    let repo = init_repo();
    let root = repo.path();
    let f = write_file(root, "file.txt", "clean\n");
    commit(root, "init", Some(slice::from_ref(&f)), false).unwrap();

    write_file(root, "file.txt", "wip\n");
    let extra = write_file(root, "untracked_wip.txt", "also stashed\n");
    stash(root).unwrap();
    assert_eq!(fs::read_to_string(&f).unwrap(), "clean\n");
    assert!(!extra.exists());
    assert_eq!(stashes(root).len(), 1);
    assert_eq!(stashes(root)[0].reference, "stash@{0}");

    stash_pop(root).unwrap();
    assert_eq!(fs::read_to_string(&f).unwrap(), "wip\n");
    assert!(extra.exists());
    assert!(stashes(root).is_empty());

    // Linked worktree.
    let wt_parent = tempfile::tempdir().unwrap();
    let wt_dir = wt_parent.path().join("wt-branch");
    git_cmd(root, &["worktree", "add", "-b", "wt-branch", wt_dir.to_str().unwrap()]);
    let wts = worktrees(root);
    assert_eq!(wts.len(), 2);
    assert!(wts.iter().any(|w| w.path == root && w.branch.as_deref() == Some("main")));
    assert!(wts.iter().any(|w| w.branch.as_deref() == Some("wt-branch") && !w.head.is_empty()));
}

#[test]
fn conflict_detection_sets_merging_and_conflicted_area() {
    let repo = init_repo();
    let root = repo.path();
    let f = write_file(root, "conflict.txt", "line\n");
    commit(root, "init", Some(slice::from_ref(&f)), false).unwrap();

    create_branch(root, "other", None).unwrap();
    write_file(root, "conflict.txt", "theirs\n");
    commit(root, "theirs", Some(slice::from_ref(&f)), false).unwrap();

    switch_branch(root, "main").unwrap();
    write_file(root, "conflict.txt", "ours\n");
    commit(root, "ours", Some(slice::from_ref(&f)), false).unwrap();

    let err = merge_branch(root, "other").unwrap_err();
    assert!(err.contains("Conflicts"), "unexpected error: {err}");

    let st = repo_state(root);
    assert!(st.merging);
    assert!(st.changes.iter().any(|c| c.rel == "conflict.txt" && c.area == ChangeArea::Conflicted));
}

#[test]
#[cfg(unix)]
fn pull_request_and_diff_and_viewed_via_mock_gh() {
    use std::os::unix::fs::PermissionsExt;

    let repo = init_repo();
    let root = repo.path();
    let f = write_file(root, "a.rs", "fn a() {}\n");
    commit(root, "init", Some(&[f]), false).unwrap();

    let mock_dir = tempfile::tempdir().unwrap();
    let script = mock_dir.path().join("fake-gh");
    fs::write(
        &script,
        r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  echo '{"id":"PR_kwDO123","number":42,"url":"https://github.com/letstri/druk/pull/42","title":"Fix the thing","state":"OPEN","isDraft":false,"author":{"login":"octocat"},"baseRefName":"main","headRefName":"feat/fix","baseRefOid":"1111","headRefOid":"2222"}'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "diff" ]; then
  cat <<'PATCH'
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1 +1 @@
-fn a() {}
+fn a() { return; }
PATCH
  exit 0
fi
if [ "$1" = "api" ] && [ "$2" = "graphql" ]; then
  case "$*" in
    *markFileAsViewed*|*unmarkFileAsViewed*)
      echo '{"data":{"markFileAsViewed":{"clientMutationId":"1"}}}'
      exit 0
      ;;
    *)
      echo '{"data":{"repository":{"pullRequest":{"files":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{"path":"a.rs","additions":1,"deletions":1,"viewerViewedState":"VIEWED"}]}}}}}'
      exit 0
      ;;
  esac
fi
echo "unknown args: $*" >&2
exit 1
"#,
    )
    .unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();

    // SAFETY: single test setting DQ_TUI_GH to an executable temp script.
    unsafe {
        std::env::set_var("DQ_TUI_GH", &script);
    }
    let pr = pull_request(root).expect("mock gh pr view should succeed");
    assert_eq!(pr.number, 42);
    assert_eq!(pr.title, "Fix the thing");
    assert_eq!(pr.state, "OPEN");
    assert_eq!(pr.author, "octocat");
    assert_eq!(pr.files.len(), 1);
    assert_eq!(pr.files[0].rel, "a.rs");
    assert!(pr.files[0].viewed);

    let doc = pull_request_diff(root, &pr);
    assert_eq!(doc.kind, PageKind::PullRequest);
    assert_eq!(doc.title, "#42 Fix the thing");
    assert_eq!(doc.files.len(), 1);
    assert_eq!(doc.files[0].viewed, Some(true));

    let res = set_pr_file_viewed(root, &pr, "a.rs", false);
    assert!(res.is_ok(), "set_pr_file_viewed failed: {res:?}");
    unsafe {
        std::env::remove_var("DQ_TUI_GH");
    }
}

#[test]
fn diff_module_contract_checks() {
    assert_eq!(CONTEXT_LINES, 3);
    let (w_old, w_new) = word_spans("alpha beta gamma", "alpha delta gamma");
    assert_eq!(w_old, vec![WordSpan { start: 6, end: 10 }]);
    assert_eq!(w_new, vec![WordSpan { start: 6, end: 11 }]);

    let file = diff_texts(
        Path::new("/tmp/f.rs"),
        "f.rs",
        FileStatus::Modified,
        "a\nb\nc\n",
        "a\nB\nc\n",
    );
    assert_eq!(file.added, 1);
    assert_eq!(file.removed, 1);
    assert_eq!(file.hunks.len(), 1);
    assert_eq!(file.hunks[0].lines[1].kind, DiffLineKind::Removed);
    assert_eq!(file.hunks[0].lines[2].kind, DiffLineKind::Added);

    let patch = "--- a/x.txt\n+++ b/x.txt\n@@ -1,2 +1,2 @@\n same\n-old\n+new\n";
    let parsed = parse_unified(Path::new("/tmp"), patch);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].rel, "x.txt");
    assert_eq!(parsed[0].added, 1);
    assert_eq!(parsed[0].removed, 1);
}
