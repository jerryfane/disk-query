use std::collections::BTreeMap;

use dq_tui::core::extensions::{
    BUILTIN_SOURCE, builtin_extensions, icon_themes, load_extensions, parse_hex_color, parse_manifest,
    theme_from_contribution, themes,
};
use dq_tui::types::{ExtensionCategory, SyntaxStyle, Theme, ThemeUi};
use ratatui::style::Color;
use serde_json::json;

fn fallback_theme() -> Theme {
    let base = Color::Rgb(10, 20, 30);
    let ui = ThemeUi {
        bg: base,
        panel_bg: base,
        bar_bg: base,
        status_bg: base,
        status_fg: base,
        text: base,
        dim: base,
        faint: base,
        accent: base,
        active_tab_fg: base,
        inactive_tab_fg: base,
        tree_selected_bg: base,
        tree_focus_bg: base,
        dirty: base,
        error: base,
        folder: base,
        cursor: base,
        scrollbar: base,
        gutter: base,
        current_line: base,
        indent_guide: base,
        git_added: base,
        git_modified: base,
        git_deleted: base,
    };
    let mut syntax = BTreeMap::new();
    syntax.insert("comment".into(), SyntaxStyle { fg: Some(Color::Rgb(99, 99, 99)), italic: true, ..Default::default() });
    Theme { id: "dark".into(), name: "Dark".into(), ui, syntax }
}

#[test]
fn builtin_extensions_cover_core_languages_and_servers() {
    let exts = builtin_extensions();
    assert!(exts.len() >= 19);
    assert!(exts.iter().all(|e| e.builtin && !e.disabled && e.source == BUILTIN_SOURCE));

    let lang_ids: Vec<&str> = exts.iter().flat_map(|e| e.manifest.languages.iter().map(|l| l.id.as_str())).collect();
    for expected in [
        "typescript",
        "javascript",
        "typescriptreact",
        "javascriptreact",
        "json",
        "jsonc",
        "markdown",
        "html",
        "css",
        "yaml",
        "toml",
        "dotenv",
        "diff",
        "rust",
        "python",
        "go",
        "bash",
        "c",
        "cpp",
        "java",
        "ruby",
        "lua",
        "sql",
    ] {
        assert!(lang_ids.contains(&expected), "missing builtin language {expected}");
    }

    for ext in &exts {
        assert!(ext.categories.contains(&ExtensionCategory::Language), "{}", ext.manifest.id);
        for srv in &ext.manifest.language_servers {
            assert!(!srv.command.is_empty(), "empty command in {}", ext.manifest.id);
            assert!(!srv.filetypes.is_empty(), "empty filetypes in {}", ext.manifest.id);
        }
    }
}

#[test]
fn load_user_and_project_theme_and_icon_overrides() {
    let user = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();

    // User dir: theme "sunset" with partial UI keys (rest from fallback)
    let sunset_dir = user.path().join("sunset-pack");
    std::fs::create_dir(&sunset_dir).unwrap();
    std::fs::write(
        sunset_dir.join("extension.json"),
        json!({
            "id": "sunset-pack",
            "name": "Sunset Pack",
            "version": "2.0.0",
            "themes": [{
                "id": "sunset",
                "name": "Sunset",
                "ui": {
                    "bg": "#1a1b26",
                    "accent": "#f7768e",
                    "panelBg": "#16161e"
                },
                "syntax": {
                    "keyword": { "fg": "#bb9af7", "bold": true },
                    "string": { "fg": "#9ece6a", "bg": "#1a1b26", "underline": true }
                }
            }],
            "icons": [{
                "id": "minimal-icons",
                "name": "Minimal",
                "definitions": {
                    "dir": { "glyph": "d", "open": "D", "color": "#e0af68" }
                },
                "file": { "glyph": "f", "color": "#a9b1d6" },
                "folder": "dir",
                "folders": { "src": "dir" },
                "extensions": { ".rs": { "glyph": "r", "color": "#f7768e" } }
            }]
        })
        .to_string(),
    )
    .unwrap();

    // Project dir: separate extension overriding theme id "sunset" and adding a wasm language
    std::fs::write(
        project.path().join("override-theme.json"),
        json!({
            "id": "project-sunset",
            "themes": [{
                "id": "sunset",
                "name": "Project Sunset",
                "ui": { "bg": "#000000" },
                "syntax": { "keyword": { "fg": "#ffffff", "italic": true } }
            }]
        })
        .to_string(),
    )
    .unwrap();

    std::fs::write(
        project.path().join("svelte-like.json"),
        json!({
            "id": "svelte-like",
            "languages": [{
                "id": "sveltelike",
                "extensions": ["svl"],
                "grammar": { "wasm": "s.wasm", "query": "h.scm" }
            }]
        })
        .to_string(),
    )
    .unwrap();

    let loaded = load_extensions(user.path(), project.path(), &[]);
    let fallback = fallback_theme();

    let all_themes = themes(&loaded, &fallback);
    assert_eq!(all_themes.len(), 1);
    assert_eq!(all_themes[0].name, "Project Sunset");
    assert_eq!(all_themes[0].ui.bg, Color::Rgb(0, 0, 0));
    assert_eq!(all_themes[0].ui.accent, fallback.ui.accent);
    assert!(all_themes[0].syntax["keyword"].italic);

    // Disable project override -> user theme takes effect
    let loaded_user_only = load_extensions(user.path(), project.path(), &["project-sunset".to_string()]);
    let user_themes = themes(&loaded_user_only, &fallback);
    assert_eq!(user_themes.len(), 1);
    assert_eq!(user_themes[0].name, "Sunset");
    assert_eq!(user_themes[0].ui.bg, parse_hex_color("#1a1b26").unwrap());
    assert_eq!(user_themes[0].ui.panel_bg, parse_hex_color("#16161e").unwrap());
    assert_eq!(user_themes[0].ui.text, fallback.ui.text);
    assert!(user_themes[0].syntax["keyword"].bold);
    assert!(user_themes[0].syntax["string"].underline);
    assert_eq!(user_themes[0].syntax["string"].bg, parse_hex_color("#1a1b26"));

    let icons = icon_themes(&loaded);
    assert_eq!(icons.len(), 1);
    assert_eq!(icons[0].id, "minimal-icons");
    assert_eq!(icons[0].folders["src"].glyph, "d");
    assert_eq!(icons[0].folders_open["src"].glyph, "D");
    assert_eq!(icons[0].extensions["rs"].glyph, "r");

    // Wasm grammar field dropped, language still registered with normalized extension
    let svl = loaded.extensions.iter().find(|e| e.manifest.id == "svelte-like").unwrap();
    assert_eq!(svl.manifest.languages.len(), 1);
    assert_eq!(svl.manifest.languages[0].grammar, None);
    assert_eq!(svl.manifest.languages[0].extensions, vec![".svl"]);

    // Direct theme_from_contribution check
    let (m, _) = parse_manifest(
        &json!({"id": "c", "themes": [{"id": "c", "ui": {"cursor": "#abc"}, "syntax": {}}]}),
        "mem",
    )
    .unwrap();
    let built = theme_from_contribution(&m.themes[0], &fallback);
    assert_eq!(built.ui.cursor, Color::Rgb(0xaa, 0xbb, 0xcc));
}
