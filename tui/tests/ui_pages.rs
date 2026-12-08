//! Render tests for editor-slot pages: diff_page, commit_graph, settings_view, lsp_status.
mod ui_support;

use dq_tui::types::*;
use dq_tui::ui::theme::blend;
use ui_support::*;

fn diff_line(
    kind: DiffLineKind,
    old_no: Option<usize>,
    new_no: Option<usize>,
    text: &str,
    words: Vec<WordSpan>,
) -> DiffLine {
    DiffLine { kind, old_no, new_no, text: text.into(), words }
}

fn sample_inline_diff() -> DiffPageState {
    DiffPageState {
        kind: PageKind::PullRequest,
        title: "#42 Fix token parser".into(),
        subtitle: Some("alice wants to merge 3 commits into main".into()),
        layout: DiffLayout::Inline,
        rows: vec![
            DiffRow::FileHeader {
                file: 0,
                rel: "src/parser.rs".into(),
                old_rel: None,
                status: FileStatus::Modified,
                added: 4,
                removed: 2,
                folded: false,
                viewed: Some(true),
            },
            DiffRow::HunkHeader { file: 0, text: "@@ -10,4 +10,6 @@ fn parse_token()".into() },
            DiffRow::Line {
                file: 0,
                line: diff_line(DiffLineKind::Context, Some(10), Some(10), "let mut idx = 0;", vec![]),
            },
            DiffRow::Line {
                file: 0,
                line: diff_line(
                    DiffLineKind::Removed,
                    Some(11),
                    None,
                    "let token = old_scan(src);",
                    vec![WordSpan { start: 12, end: 20 }],
                ),
            },
            DiffRow::Line {
                file: 0,
                line: diff_line(
                    DiffLineKind::Added,
                    None,
                    Some(11),
                    "let token = new_scan(src);",
                    vec![WordSpan { start: 12, end: 20 }],
                ),
            },
            DiffRow::Gap { file: 0, hidden: 24 },
            DiffRow::Blank,
            DiffRow::FileHeader {
                file: 1,
                rel: "assets/logo.png".into(),
                old_rel: None,
                status: FileStatus::Added,
                added: 0,
                removed: 0,
                folded: false,
                viewed: Some(false),
            },
            DiffRow::Binary { file: 1 },
            DiffRow::FileHeader {
                file: 2,
                rel: "src/old.rs".into(),
                old_rel: None,
                status: FileStatus::Deleted,
                added: 0,
                removed: 15,
                folded: true,
                viewed: None,
            },
        ],
        scroll: 0,
        cursor: 0,
        empty: "No file changes.".into(),
        loading: false,
        keys: vec![("Space".into(), "viewed".into()), ("o".into(), "web".into())],
        esc_label: "back".into(),
        wrap: false,
    }
}

fn sample_split_diff() -> DiffPageState {
    DiffPageState {
        kind: PageKind::AllChanges,
        title: "Uncommitted changes".into(),
        subtitle: None,
        layout: DiffLayout::Split,
        rows: vec![
            DiffRow::FileHeader {
                file: 0,
                rel: "src/lib.rs".into(),
                old_rel: Some("src/main.rs".into()),
                status: FileStatus::Modified,
                added: 2,
                removed: 1,
                folded: false,
                viewed: None,
            },
            DiffRow::HunkHeader { file: 0, text: "@@ -1,2 +1,3 @@ pub fn run()".into() },
            DiffRow::Split {
                file: 0,
                left: Some(diff_line(
                    DiffLineKind::Removed,
                    Some(1),
                    None,
                    "let a = foo_old();",
                    vec![WordSpan { start: 8, end: 15 }],
                )),
                right: Some(diff_line(
                    DiffLineKind::Added,
                    None,
                    Some(1),
                    "let a = foo_new();",
                    vec![WordSpan { start: 8, end: 15 }],
                )),
            },
            DiffRow::Split {
                file: 0,
                left: None,
                right: Some(diff_line(DiffLineKind::Added, None, Some(2), "let b = 42;", vec![])),
            },
            DiffRow::Gap { file: 0, hidden: 1 },
        ],
        scroll: 0,
        cursor: 0,
        empty: "No file changes.".into(),
        loading: false,
        keys: vec![],
        esc_label: "close".into(),
        wrap: false,
    }
}

fn sample_graph() -> CommitGraphState {
    CommitGraphState {
        rows: vec![
            CommitRow {
                oid: "a1b2c3d4e5f60000".into(),
                short: "a1b2c3d".into(),
                subject: "feat: render commit graph lanes".into(),
                author: "Ada Lovelace".into(),
                date: "2 hours ago".into(),
                refs: vec![
                    "HEAD -> main".into(),
                    "origin/main".into(),
                    "tag: v1.2.0".into(),
                    "origin/HEAD".into(),
                ],
                graph: "* ".into(),
                lane: 0,
            },
            CommitRow {
                oid: "b2c3d4e5f6a70000".into(),
                short: "b2c3d4e".into(),
                subject: "fix: split diff alignment".into(),
                author: "Grace Hopper".into(),
                date: "1 day ago".into(),
                refs: vec!["refs/heads/feat/diff".into()],
                graph: "|\\".into(),
                lane: 0,
            },
            CommitRow {
                oid: "c3d4e5f6a7b80000".into(),
                short: "c3d4e5f".into(),
                subject: "chore: initial commit".into(),
                author: "Alan Turing".into(),
                date: "3 days ago".into(),
                refs: vec![],
                graph: "| * ".into(),
                lane: 1,
            },
        ],
        cursor: 1,
        scroll: 0,
        loading: false,
        esc_label: "close".into(),
    }
}

fn sample_settings(scope: ConfigScope) -> SettingsPageState {
    SettingsPageState {
        scope,
        config_file: "/Users/ada/.config/dq-tui/config.json".into(),
        rows: vec![
            SettingRow {
                key: "".into(),
                label: "Editor".into(),
                value: "".into(),
                description: "".into(),
                kind: SettingKind::Text,
                overridden: false,
                section: true,
            },
            SettingRow {
                key: "wordWrap".into(),
                label: "Word wrap".into(),
                value: "on".into(),
                description: "Wrap long lines inside the editor viewport.".into(),
                kind: SettingKind::Toggle,
                overridden: true,
                section: false,
            },
            SettingRow {
                key: "diffView".into(),
                label: "Diff layout".into(),
                value: "auto".into(),
                description: "Choose inline, split, or automatic diff layout.".into(),
                kind: SettingKind::Cycle,
                overridden: false,
                section: false,
            },
            SettingRow {
                key: "theme".into(),
                label: "Color theme".into(),
                value: "dark".into(),
                description: "Active UI and syntax color theme.".into(),
                kind: SettingKind::Pick,
                overridden: false,
                section: false,
            },
            SettingRow {
                key: "tabSize".into(),
                label: "Tab size".into(),
                value: "4".into(),
                description: "Spaces per indentation stop.".into(),
                kind: SettingKind::Number,
                overridden: false,
                section: false,
            },
            SettingRow {
                key: "font".into(),
                label: "Fallback label".into(),
                value: "mono".into(),
                description: "Custom label text.".into(),
                kind: SettingKind::Text,
                overridden: false,
                section: false,
            },
        ],
        cursor: 1,
        scroll: 0,
    }
}

fn sample_lsp() -> LspStatusState {
    LspStatusState {
        servers: vec![
            LspServerStatus {
                id: "rust-analyzer".into(),
                name: "rust-analyzer".into(),
                state: "running".into(),
                filetypes: vec!["rust".into()],
                command: "rust-analyzer".into(),
                log: vec![
                    "12:00:01 started rust-analyzer".into(),
                    "12:00:02 workspace indexed".into(),
                    "12:00:03 ready for requests".into(),
                ],
            },
            LspServerStatus {
                id: "ts".into(),
                name: "TypeScript".into(),
                state: "starting".into(),
                filetypes: vec!["ts".into(), "tsx".into()],
                command: "typescript-language-server --stdio".into(),
                log: vec!["12:00:04 booting tsserver".into()],
            },
            LspServerStatus {
                id: "pyright".into(),
                name: "Pyright".into(),
                state: "crashed".into(),
                filetypes: vec!["python".into()],
                command: "pyright-langserver --stdio".into(),
                log: vec!["12:00:05 exited with code 1".into()],
            },
            LspServerStatus {
                id: "gopls".into(),
                name: "gopls".into(),
                state: "not installed".into(),
                filetypes: vec!["go".into()],
                command: "gopls".into(),
                log: vec![],
            },
        ],
        cursor: 0,
        scroll: 0,
    }
}

fn page_state(dark: bool, page: PageState) -> RenderState {
    let mut s = base_state(dark);
    s.layout.sidebar_visible = false;
    s.slot = EditorSlot::Page(page);
    s
}

#[test]
fn diff_inline_dark_and_light_both_sizes() {
    for dark in [true, false] {
        for (w, h) in [(120, 36), (60, 20)] {
            let state = page_state(dark, PageState::Diff(sample_inline_diff()));
            let c = state.theme.colors;
            let (buf, hits) = render(&state, w, h);

            assert!(has(&buf, "#42 Fix token parser"));
            assert!(has(&buf, "alice wants to merge"));
            assert!(has(&buf, "Esc back"));
            assert!(has(&buf, "src/parser.rs"));
            assert!(has(&buf, "[✓] viewed"));
            assert!(has(&buf, "[ ] viewed"));
            assert!(has(&buf, "fn parse_token()"));
            assert!(has(&buf, "old_scan"));
            assert!(has(&buf, "new_scan"));
            assert!(has(&buf, "⋯ 24 unchanged lines"));
            assert!(has(&buf, "Binary file not shown"));
            assert!(has(&buf, "▸"));
            assert!(has(&buf, "▾"));

            // Word-span highlight uses stronger tint (0.36) than line tint (0.14).
            let (wx, wy) = find(&buf, "new_scan").expect("added word span present");
            let (lx, ly) = find(&buf, "let token = new_scan").expect("added line present");
            assert_eq!(wy, ly);
            assert_eq!(buf[(lx, ly)].bg, blend(c.solid_bg, c.git_added, 0.14));
            assert_eq!(buf[(wx, wy)].bg, blend(c.solid_bg, c.git_added, 0.36));

            // Removed line + word tint.
            let (rwx, rwy) = find(&buf, "old_scan").expect("removed word span present");
            let (rlx, rly) = find(&buf, "let token = old_scan").expect("removed line present");
            assert_eq!(rwy, rly);
            assert_eq!(buf[(rlx, rly)].bg, blend(c.solid_bg, c.git_deleted, 0.14));
            assert_eq!(buf[(rwx, rwy)].bg, blend(c.solid_bg, c.git_deleted, 0.36));

            // Cursor highlight on FileHeader row 0.
            let (fx, fy) = find(&buf, "src/parser.rs").expect("header present");
            assert_eq!(buf[(fx, fy)].bg, c.tree_selected_bg);
            assert_eq!(buf[(0, fy)].bg, c.accent);

            // Hit regions & viewport.
            assert!(hits.viewports.page_list > 0);
            assert_eq!(hits.hit(fx, fy).map(|r| &r.target), Some(&HitTarget::PageRow(0)));
            let (gx, gy) = find(&buf, "⋯ 24 unchanged lines").unwrap();
            assert_eq!(hits.hit(gx, gy).map(|r| &r.target), Some(&HitTarget::PageRow(5)));
        }
    }
}

#[test]
fn diff_split_wrap_empty_and_loading() {
    for dark in [true, false] {
        for (w, h) in [(120, 36), (60, 20)] {
            let state = page_state(dark, PageState::Diff(sample_split_diff()));
            let c = state.theme.colors;
            let (buf, hits) = render(&state, w, h);

            assert!(has(&buf, "Uncommitted changes"));
            assert!(has(&buf, "src/main.rs → src/lib.rs"));
            assert!(has(&buf, "foo_old"));
            assert!(has(&buf, "foo_new"));
            assert!(has(&buf, "let b = 42;"));
            assert!(has(&buf, "╱")); // hatched empty left half
            assert!(has(&buf, "│")); // split divider
            assert!(has(&buf, "⋯ 1 unchanged line"));

            let (wx, wy) = find(&buf, "foo_new").unwrap();
            assert_eq!(buf[(wx, wy)].bg, blend(c.solid_bg, c.git_added, 0.36));
            assert_eq!(hits.hit(wx, wy).map(|r| &r.target), Some(&HitTarget::PageRow(2)));
        }
    }

    // Wrap mode wraps a long diff line across multiple visual rows without clipping text.
    let mut wrap_diff = sample_inline_diff();
    wrap_diff.wrap = true;
    wrap_diff.rows = vec![DiffRow::Line {
        file: 0,
        line: diff_line(
            DiffLineKind::Added,
            None,
            Some(1),
            "alpha_segment_0123456789 beta_segment_0123456789 gamma_tail_marker",
            vec![],
        ),
    }];
    let (buf, hits) = render(&page_state(true, PageState::Diff(wrap_diff)), 48, 20);
    assert!(has(&buf, "alpha_segment"));
    assert!(has(&buf, "gamma_tail_marker"));
    let (_, y1) = find(&buf, "alpha_segment").unwrap();
    let (_, y2) = find(&buf, "gamma_tail_marker").unwrap();
    assert!(y2 > y1, "wrapped text should continue onto subsequent rows");
    assert_eq!(hits.hit(15, y2).map(|r| &r.target), Some(&HitTarget::PageRow(0)));

    // Empty & loading diff states.
    let mut empty_diff = sample_inline_diff();
    empty_diff.rows.clear();
    let (buf, _) = render(&page_state(true, PageState::Diff(empty_diff.clone())), 80, 20);
    assert!(has(&buf, "No file changes."));

    empty_diff.loading = true;
    let (buf, _) = render(&page_state(true, PageState::Diff(empty_diff)), 80, 20);
    assert!(has(&buf, "Loading…"));
}

#[test]
fn commit_graph_lanes_refs_and_hits() {
    for dark in [true, false] {
        for (w, h) in [(120, 36), (60, 20)] {
            let state = page_state(dark, PageState::Graph(sample_graph()));
            let c = state.theme.colors;
            let (buf, hits) = render(&state, w, h);

            assert!(has(&buf, "Commit graph · 3 commits"));
            assert!(has(&buf, "a1b2c3d"));
            assert!(has(&buf, "b2c3d4e"));
            assert!(has(&buf, "c3d4e5f"));
            assert!(has(&buf, "feat: render commit"));
            assert!(has(&buf, "fix: split diff alignment"));
            assert!(has(&buf, "●")); // mapped from '*'
            assert!(has(&buf, "│")); // mapped from '|'
            assert!(has(&buf, "╲")); // mapped from '\'
            // `origin/HEAD` is suppressed; HEAD -> main becomes `main` in git_added.
            assert!(!has(&buf, "origin/HEAD"));

            if w >= 120 {
                assert!(has(&buf, "feat: render commit graph lanes"));
                assert!(has(&buf, "main"));
                assert!(has(&buf, "origin/main"));
                assert!(has(&buf, "v1.2.0"));
                assert!(has(&buf, "Ada Lovelace"));
                assert!(has(&buf, "2 hours ago"));

                let (mx, my) = find(&buf, "main").unwrap();
                assert_eq!(buf[(mx, my)].fg, c.git_added);
                let (rx, ry) = find(&buf, "origin/main").unwrap();
                assert_eq!(buf[(rx, ry)].fg, c.accent);
                let (tx, ty) = find(&buf, "v1.2.0").unwrap();
                assert_eq!(buf[(tx, ty)].fg, c.dirty);
            }

            // Lane 0 dot in accent, lane 1 dot in git_added.
            let (r0x, r0y) = find(&buf, "a1b2c3d").unwrap();
            assert_eq!(buf[(1, r0y)].fg, c.accent);
            let (_, r2y) = find(&buf, "c3d4e5f").unwrap();
            assert_eq!(buf[(3, r2y)].fg, c.git_added);

            // Cursor row 1 highlighted and clickable.
            let (c1x, c1y) = find(&buf, "b2c3d4e").unwrap();
            assert_eq!(buf[(c1x, c1y)].bg, c.tree_selected_bg);
            assert_eq!(hits.hit(c1x, c1y).map(|r| &r.target), Some(&HitTarget::PageRow(1)));
            assert_eq!(hits.hit(r0x, r0y).map(|r| &r.target), Some(&HitTarget::PageRow(0)));
            assert!(hits.viewports.page_list > 0);
        }
    }

    // Empty, single-commit (singular + narrow with sidebar), & loading graph.
    let single = CommitGraphState {
        rows: vec![sample_graph().rows.into_iter().next().unwrap()],
        cursor: 0,
        scroll: 0,
        loading: false,
        esc_label: "close".into(),
    };
    let mut narrow_with_sidebar = base_state(true);
    narrow_with_sidebar.layout.sidebar_visible = true;
    narrow_with_sidebar.layout.sidebar_width = 30;
    narrow_with_sidebar.slot = EditorSlot::Page(PageState::Graph(single));
    let (buf, _) = render(&narrow_with_sidebar, 60, 20);
    assert!(has(&buf, "Commit graph · 1 commit"));
    assert!(!has(&buf, "1 commits"));

    let empty = CommitGraphState { rows: vec![], cursor: 0, scroll: 0, loading: false, esc_label: "close".into() };
    let (buf, _) = render(&page_state(true, PageState::Graph(empty)), 80, 20);
    assert!(has(&buf, "No commits in this repository."));

    let loading = CommitGraphState { rows: vec![], cursor: 0, scroll: 0, loading: true, esc_label: "close".into() };
    let (buf, _) = render(&page_state(true, PageState::Graph(loading)), 80, 20);
    assert!(has(&buf, "Loading the graph…"));
    assert!(has(&buf, "Reading the history…"));
}

#[test]
fn settings_view_scope_controls_and_hits() {
    for dark in [true, false] {
        for (w, h) in [(120, 36), (60, 20)] {
            for scope in [ConfigScope::User, ConfigScope::Project] {
                let state = page_state(dark, PageState::Settings(sample_settings(scope)));
                let c = state.theme.colors;
                let (buf, hits) = render(&state, w, h);

                assert!(has(&buf, "Settings —"));
                assert!(has(&buf, "User"));
                assert!(has(&buf, "Project"));
                assert!(has(&buf, "Editor"));
                assert!(has(&buf, "Word wrap"));
                assert!(has(&buf, "● on"));
                assert!(has(&buf, "‹ auto ›"));
                assert!(has(&buf, "dark ▾"));
                assert!(has(&buf, "◆"));
                assert!(has(&buf, "Wrap long lines inside the editor"));
                assert!(has(&buf, "config.json"));
                if scope == ConfigScope::Project {
                    assert!(has(&buf, "set here"));
                } else {
                    assert!(has(&buf, "set by project"));
                }

                // Scope switcher hit region.
                let (ux, uy) = find(&buf, "User").unwrap();
                assert_eq!(hits.hit(ux, uy).map(|r| &r.target), Some(&HitTarget::SettingsScope));
                let (px, py) = find(&buf, "Project").unwrap();
                assert_eq!(hits.hit(px, py).map(|r| &r.target), Some(&HitTarget::SettingsScope));

                // Cursor row 1 highlighted and clickable.
                let (wx, wy) = find(&buf, "Word wrap").unwrap();
                assert_eq!(buf[(wx, wy)].bg, c.tree_selected_bg);
                assert_eq!(hits.hit(wx, wy).map(|r| &r.target), Some(&HitTarget::PageRow(1)));
                assert!(hits.viewports.page_list > 0);
            }
        }
    }
}

#[test]
fn lsp_status_servers_states_logs_and_hits() {
    for dark in [true, false] {
        for (w, h) in [(120, 36), (60, 20)] {
            let state = page_state(dark, PageState::LspStatus(sample_lsp()));
            let c = state.theme.colors;
            let (buf, hits) = render(&state, w, h);

            assert!(has(&buf, "Language servers"));
            assert!(has(&buf, "rust-analyzer"));
            assert!(has(&buf, "running"));
            assert!(has(&buf, "TypeScript"));
            assert!(has(&buf, "starting"));
            assert!(has(&buf, "Pyright"));
            assert!(has(&buf, "crashed"));
            assert!(has(&buf, "gopls"));
            assert!(has(&buf, "workspace indexed"));
            assert!(has(&buf, "ready for requests"));

            // State colours.
            let (rx, ry) = find(&buf, "●").unwrap();
            assert_eq!(buf[(rx, ry)].fg, c.git_added);
            assert_eq!(buf[(rx, ry)].bg, c.tree_selected_bg);
            assert_eq!(hits.hit(rx, ry).map(|r| &r.target), Some(&HitTarget::PageRow(0)));

            let (sx, sy) = find(&buf, "◌").unwrap();
            assert_eq!(buf[(sx, sy)].fg, c.dirty);
            assert_eq!(hits.hit(sx, sy).map(|r| &r.target), Some(&HitTarget::PageRow(1)));

            let (cx, cy) = find(&buf, "✗").unwrap();
            assert_eq!(buf[(cx, cy)].fg, c.error);
            assert_eq!(hits.hit(cx, cy).map(|r| &r.target), Some(&HitTarget::PageRow(2)));

            let (ox, oy) = find(&buf, "○").unwrap();
            assert_eq!(buf[(ox, oy)].fg, c.dim);
            assert_eq!(hits.hit(ox, oy).map(|r| &r.target), Some(&HitTarget::PageRow(3)));
            assert!(hits.viewports.page_list >= 4);
        }
    }

    // Empty LSP status page.
    let empty = LspStatusState { servers: vec![], cursor: 0, scroll: 0 };
    let (buf, _) = render(&page_state(true, PageState::LspStatus(empty)), 80, 20);
    assert!(has(&buf, "No language servers yet"));
}

#[test]
fn windowing_follows_cursor_past_scroll() {
    let rows: Vec<CommitRow> = (0..50)
        .map(|i| CommitRow {
            oid: format!("{i:016x}"),
            short: format!("{i:07x}"),
            subject: format!("commit number {i}"),
            author: "dev".into(),
            date: "now".into(),
            refs: vec![],
            graph: "* ".into(),
            lane: 0,
        })
        .collect();
    let graph = CommitGraphState { rows, cursor: 40, scroll: 0, loading: false, esc_label: "close".into() };
    let (buf, hits) = render(&page_state(true, PageState::Graph(graph)), 80, 15);
    assert!(has(&buf, "commit number 40"));
    assert!(!has(&buf, "commit number 0"));
    let (x, y) = find(&buf, "commit number 40").unwrap();
    assert_eq!(hits.hit(x, y).map(|r| &r.target), Some(&HitTarget::PageRow(40)));
}

#[test]
fn tiny_and_empty_areas_never_panic() {
    let pages = vec![
        PageState::Diff(sample_inline_diff()),
        PageState::Diff(sample_split_diff()),
        PageState::Diff(DiffPageState {
            kind: PageKind::AllChanges,
            title: "".into(),
            subtitle: None,
            layout: DiffLayout::Inline,
            rows: vec![],
            scroll: 0,
            cursor: 99,
            empty: "".into(),
            loading: false,
            keys: vec![],
            esc_label: "".into(),
            wrap: true,
        }),
        PageState::Graph(sample_graph()),
        PageState::Graph(CommitGraphState {
            rows: vec![],
            cursor: 5,
            scroll: 10,
            loading: false,
            esc_label: "".into(),
        }),
        PageState::Settings(sample_settings(ConfigScope::User)),
        PageState::Settings(SettingsPageState {
            scope: ConfigScope::Project,
            config_file: "".into(),
            rows: vec![],
            cursor: 3,
            scroll: 2,
        }),
        PageState::LspStatus(sample_lsp()),
        PageState::LspStatus(LspStatusState { servers: vec![], cursor: 3, scroll: 2 }),
    ];

    for page in pages {
        for (w, h) in [(0, 0), (1, 1), (2, 2), (5, 3), (10, 4)] {
            let state = page_state(true, page.clone());
            let _ = render(&state, w, h);
        }
    }
}

#[test]
fn large_wrapped_split_diff_follows_cursor_fast() {
    let rows: Vec<DiffRow> = (0..5000)
        .map(|i| DiffRow::Split {
            file: 0,
            left: Some(diff_line(
                DiffLineKind::Removed,
                Some(i + 1),
                None,
                &format!("let old_val_{i} = compute_long_expression_alpha({i});"),
                vec![],
            )),
            right: Some(diff_line(
                DiffLineKind::Added,
                None,
                Some(i + 1),
                &format!("let new_val_{i} = compute_long_expression_beta({i});"),
                vec![],
            )),
        })
        .collect();
    let mut diff = sample_split_diff();
    diff.rows = rows;
    diff.wrap = true;
    diff.cursor = 4200;
    diff.scroll = 4150;
    let (buf, hits) = render(&page_state(true, PageState::Diff(diff)), 120, 36);
    assert!(has(&buf, "new_val_4200"));
    let (x, y) = find(&buf, "new_val_4200").unwrap();
    assert_eq!(hits.hit(x, y).map(|r| &r.target), Some(&HitTarget::PageRow(4200)));
}
