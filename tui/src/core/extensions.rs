//! Extensions: JSON manifests contributing themes, icon themes, languages and language
//! servers. Built-ins are compiled in (`include_str!`); user and project dirs are read
//! at startup and on reload. Installing/loading one never executes anything.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ratatui::style::Color;
use serde_json::{Map, Value};

use crate::types::{
    Extension, ExtensionCategory, ExtensionManifest, ExtensionProblem, IconEntry, IconTheme,
    LanguageContribution, LanguageServerContribution, PatternRule, SyntaxStyle, Theme,
    ThemeContribution, ThemeUi,
};

/// Everything a load produced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadedExtensions {
    pub extensions: Vec<Extension>,
    pub problems: Vec<ExtensionProblem>,
}

/// `source` of every compiled-in extension.
pub const BUILTIN_SOURCE: &str = "built in";

/// The file a folder-style extension keeps its manifest in.
pub const MANIFEST_FILE: &str = "extension.json";

/// The camelCase [`ThemeUi`] keys a theme manifest defines, in declaration order.
pub const UI_KEYS: [&str; 24] = [
    "bg",
    "panelBg",
    "barBg",
    "statusBg",
    "statusFg",
    "text",
    "dim",
    "faint",
    "accent",
    "activeTabFg",
    "inactiveTabFg",
    "treeSelectedBg",
    "treeFocusBg",
    "dirty",
    "error",
    "folder",
    "cursor",
    "scrollbar",
    "gutter",
    "currentLine",
    "indentGuide",
    "gitAdded",
    "gitModified",
    "gitDeleted",
];

/// The [`ThemeUi`] field a camelCase key names.
pub fn ui_slot<'a>(ui: &'a mut ThemeUi, key: &str) -> Option<&'a mut Color> {
    Some(match key {
        "bg" => &mut ui.bg,
        "panelBg" => &mut ui.panel_bg,
        "barBg" => &mut ui.bar_bg,
        "statusBg" => &mut ui.status_bg,
        "statusFg" => &mut ui.status_fg,
        "text" => &mut ui.text,
        "dim" => &mut ui.dim,
        "faint" => &mut ui.faint,
        "accent" => &mut ui.accent,
        "activeTabFg" => &mut ui.active_tab_fg,
        "inactiveTabFg" => &mut ui.inactive_tab_fg,
        "treeSelectedBg" => &mut ui.tree_selected_bg,
        "treeFocusBg" => &mut ui.tree_focus_bg,
        "dirty" => &mut ui.dirty,
        "error" => &mut ui.error,
        "folder" => &mut ui.folder,
        "cursor" => &mut ui.cursor,
        "scrollbar" => &mut ui.scrollbar,
        "gutter" => &mut ui.gutter,
        "currentLine" => &mut ui.current_line,
        "indentGuide" => &mut ui.indent_guide,
        "gitAdded" => &mut ui.git_added,
        "gitModified" => &mut ui.git_modified,
        "gitDeleted" => &mut ui.git_deleted,
        _ => return None,
    })
}

// ─── small JSON helpers ────────────────────────────────────────────────────

/// A non-empty string.
fn text(raw: Option<&Value>) -> Option<String> {
    match raw {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// A non-empty list of non-empty strings.
fn string_list(raw: Option<&Value>) -> Option<Vec<String>> {
    let list = raw?.as_array()?;
    if list.is_empty() {
        return None;
    }
    list.iter()
        .map(|part| match part {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        })
        .collect()
}

/// `#rgb` or `#rrggbb` hex colour.
fn is_color(raw: &str) -> bool {
    parse_hex_color(raw).is_some()
}

fn color_value(raw: Option<&Value>) -> Option<String> {
    match raw {
        Some(Value::String(s)) if is_color(s) => Some(s.clone()),
        _ => None,
    }
}

/// Ids name files and config keys: `^[\w-][\w.-]*$`. A leading dot is refused, or `".."`
/// would be a directory an install writes to and an uninstall deletes.
pub fn is_id(raw: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let mut chars = raw.chars();
    match chars.next() {
        Some(first) if word(first) => chars.all(|c| word(c) || c == '.'),
        _ => false,
    }
}

fn id_of(raw: &Map<String, Value>) -> Option<String> {
    match raw.get("id") {
        Some(Value::String(s)) if is_id(s) => Some(s.clone()),
        _ => None,
    }
}

fn shown(raw: Option<&Value>) -> String {
    raw.map_or_else(|| "undefined".to_string(), Value::to_string)
}

// ─── themes ────────────────────────────────────────────────────────────────

fn parse_theme(raw: &Value, problems: &mut Vec<String>) -> Option<ThemeContribution> {
    let Some(obj) = raw.as_object() else {
        problems.push("a theme must be an object".into());
        return None;
    };
    let Some(id) = id_of(obj) else {
        problems.push(format!("theme id {} is not a name", shown(obj.get("id"))));
        return None;
    };
    let Some(ui_raw) = obj.get("ui").and_then(Value::as_object) else {
        problems.push(format!("theme \"{id}\" has no ui colors"));
        return None;
    };
    let mut ui = BTreeMap::new();
    let mut missing = Vec::new();
    for key in UI_KEYS {
        match color_value(ui_raw.get(key)) {
            Some(color) => {
                ui.insert(key.to_string(), color);
            }
            None => missing.push(key),
        }
    }
    if !missing.is_empty() {
        // Lenient: the colour comes from the fallback theme instead of dropping the theme.
        problems.push(format!(
            "theme \"{id}\" needs a #rrggbb {} (the default theme's is used)",
            missing.join(", ")
        ));
    }
    let mut syntax = BTreeMap::new();
    match obj.get("syntax") {
        Some(Value::Object(groups)) => {
            for (group, style) in groups {
                let Some(style) = style.as_object() else {
                    problems.push(format!("theme \"{id}\": syntax group \"{group}\" is not an object"));
                    continue;
                };
                let mut kept = Map::new();
                for key in ["fg", "bg"] {
                    if let Some(color) = color_value(style.get(key)) {
                        kept.insert(key.into(), Value::String(color));
                    }
                }
                for key in ["bold", "italic", "underline", "dim"] {
                    if let Some(Value::Bool(flag)) = style.get(key) {
                        kept.insert(key.into(), Value::Bool(*flag));
                    }
                }
                syntax.insert(group.clone(), Value::Object(kept));
            }
        }
        _ => problems.push(format!("theme \"{id}\" has no syntax groups")),
    }
    Some(ThemeContribution { name: text(obj.get("name")).unwrap_or_else(|| id.clone()), id, ui, syntax })
}

// ─── icon themes ───────────────────────────────────────────────────────────

/// East Asian Wide ranges plus emoji-presentation symbols: any of them draws two cells.
/// Stops short of U+F0000: Nerd Fonts put one-cell Material icons at U+F0001 and up.
const WIDE: &[(u32, u32)] = &[
    (0x1100, 0x115F),
    (0x231A, 0x231B),
    (0x2329, 0x232A),
    (0x23E9, 0x23EC),
    (0x23F0, 0x23F0),
    (0x23F3, 0x23F3),
    (0x25FD, 0x25FE),
    (0x2614, 0x2615),
    (0x2648, 0x2653),
    (0x267F, 0x267F),
    (0x2693, 0x2693),
    (0x26A1, 0x26A1),
    (0x26AA, 0x26AB),
    (0x26BD, 0x26BE),
    (0x26C4, 0x26C5),
    (0x26CE, 0x26CE),
    (0x26D4, 0x26D4),
    (0x26EA, 0x26EA),
    (0x26F2, 0x26F3),
    (0x26F5, 0x26F5),
    (0x26FA, 0x26FA),
    (0x26FD, 0x26FD),
    (0x2705, 0x2705),
    (0x270A, 0x270B),
    (0x2728, 0x2728),
    (0x274C, 0x274C),
    (0x274E, 0x274E),
    (0x2753, 0x2755),
    (0x2757, 0x2757),
    (0x2795, 0x2797),
    (0x27B0, 0x27B0),
    (0x27BF, 0x27BF),
    (0x2B1B, 0x2B1C),
    (0x2B50, 0x2B50),
    (0x2B55, 0x2B55),
    (0x2E80, 0xA4CF),
    (0xAC00, 0xD7A3),
    (0xF900, 0xFAFF),
    (0xFE10, 0xFE19),
    (0xFE30, 0xFE6F),
    (0xFF00, 0xFF60),
    (0xFFE0, 0xFFE6),
    (0x1F000, 0xEFFFF),
];

fn is_wide(c: char) -> bool {
    let code = c as u32;
    WIDE.iter().any(|&(lo, hi)| (lo..=hi).contains(&code))
}

/// One glyph, one cell: a string, or `{"glyph","color"}`.
fn parse_icon(raw: &Value) -> Option<IconEntry> {
    let glyph = match raw {
        Value::String(s) => s.as_str(),
        Value::Object(obj) => obj.get("glyph")?.as_str()?,
        _ => return None,
    };
    let mut chars = glyph.chars();
    let only = chars.next()?;
    if chars.next().is_some() || is_wide(only) {
        return None;
    }
    let color = raw.as_object().and_then(|obj| color_value(obj.get("color")));
    Some(IconEntry { glyph: glyph.to_string(), color })
}

struct IconDefinition {
    icon: IconEntry,
    open: Option<IconEntry>,
}

fn parse_definitions(raw: Option<&Value>) -> BTreeMap<String, IconDefinition> {
    let mut map = BTreeMap::new();
    let Some(obj) = raw.and_then(Value::as_object) else {
        return map;
    };
    for (name, value) in obj {
        let Some(icon) = parse_icon(value) else {
            continue;
        };
        let open = value.as_object().and_then(|def| {
            let mut copy = def.clone();
            copy.insert("glyph".into(), def.get("open").cloned().unwrap_or(Value::Null));
            parse_icon(&Value::Object(copy))
        });
        map.insert(name.clone(), IconDefinition { icon, open });
    }
    map
}

/// A glyph is one character and a definition name is not, so the two never collide.
fn resolve_icon(value: Option<&Value>, defs: &BTreeMap<String, IconDefinition>) -> Option<IconEntry> {
    let value = value?;
    parse_icon(value).or_else(|| value.as_str().and_then(|name| defs.get(name)).map(|d| d.icon.clone()))
}

fn parse_icon_map(
    raw: Option<&Value>,
    defs: &BTreeMap<String, IconDefinition>,
    key: fn(&str) -> String,
) -> BTreeMap<String, IconEntry> {
    let mut map = BTreeMap::new();
    if let Some(obj) = raw.and_then(Value::as_object) {
        for (name, value) in obj {
            if let Some(icon) = resolve_icon(Some(value), defs) {
                map.insert(key(name), icon);
            }
        }
    }
    map
}

fn whole_name(name: &str) -> String {
    name.to_lowercase()
}

fn extension_name(name: &str) -> String {
    let lower = name.to_lowercase();
    lower.strip_prefix('.').map(str::to_string).unwrap_or(lower)
}

fn plain_icon(glyph: &str) -> IconEntry {
    IconEntry { glyph: glyph.to_string(), color: None }
}

fn parse_icon_theme(raw: &Value, problems: &mut Vec<String>) -> Option<IconTheme> {
    let Some(obj) = raw.as_object() else {
        problems.push("an icon theme must be an object".into());
        return None;
    };
    let Some(id) = id_of(obj) else {
        problems.push(format!("icon theme id {} is not a name", shown(obj.get("id"))));
        return None;
    };
    let defs = parse_definitions(obj.get("definitions"));
    let folders = parse_icon_map(obj.get("folders"), &defs, whole_name);
    let mut folders_open = parse_icon_map(obj.get("foldersOpen"), &defs, whole_name);
    // A folder's open form comes from the definition it names, so a name is listed once.
    if let Some(raw_folders) = obj.get("folders").and_then(Value::as_object) {
        for (name, value) in raw_folders {
            let open = value.as_str().and_then(|n| defs.get(n)).and_then(|d| d.open.clone());
            if let Some(open) = open {
                folders_open.entry(whole_name(name)).or_insert(open);
            }
        }
    }
    Some(IconTheme {
        name: text(obj.get("name")).unwrap_or_else(|| id.clone()),
        patched_font: obj.get("patchedFont") == Some(&Value::Bool(true)),
        file: resolve_icon(obj.get("file"), &defs).unwrap_or_else(|| plain_icon("·")),
        folder: resolve_icon(obj.get("folder"), &defs).unwrap_or_else(|| plain_icon("▸")),
        folder_open: resolve_icon(obj.get("folderOpen"), &defs)
            .or_else(|| resolve_icon(obj.get("folder"), &defs))
            .unwrap_or_else(|| plain_icon("▾")),
        names: parse_icon_map(obj.get("names"), &defs, whole_name),
        extensions: parse_icon_map(obj.get("extensions"), &defs, extension_name),
        folders,
        folders_open,
        id,
    })
}

// ─── language servers ──────────────────────────────────────────────────────

/// Node's `${process.platform}-${process.arch}` for this machine (download URL keys).
fn machine_key() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    };
    format!("{os}-{arch}")
}

/// Normalised to `{"kind":"npm","packages"}`, `{"kind":"download","url"}` or
/// `{"kind":"manual","command"}`; the machine is resolved here, and a download with no
/// build for it falls back to its `command`.
fn parse_install(raw: Option<&Value>) -> Option<Value> {
    let obj = raw?.as_object()?;
    let command = text(obj.get("command"));
    let manual = |command: String| serde_json::json!({ "kind": "manual", "command": command });
    match obj.get("kind").and_then(Value::as_str) {
        Some("npm") => {
            string_list(obj.get("packages")).map(|packages| serde_json::json!({ "kind": "npm", "packages": packages }))
        }
        Some("download") => {
            let url = text(obj.get("url")).or_else(|| {
                obj.get("urls").and_then(Value::as_object).and_then(|urls| text(urls.get(&machine_key())))
            });
            match url {
                Some(url) => Some(serde_json::json!({ "kind": "download", "url": url })),
                None => command.map(manual),
            }
        }
        Some("manual") => command.map(manual),
        _ => None,
    }
}

fn parse_server(raw: &Value, problems: &mut Vec<String>) -> Option<LanguageServerContribution> {
    let Some(obj) = raw.as_object() else {
        problems.push("a language server must be an object".into());
        return None;
    };
    let Some(id) = id_of(obj) else {
        problems.push(format!("server id {} is not a name", shown(obj.get("id"))));
        return None;
    };
    let Some(command) = string_list(obj.get("command")) else {
        problems.push(format!("server \"{id}\" needs a command, e.g. [\"nimlangserver\"]"));
        return None;
    };
    let Some(filetypes) = string_list(obj.get("filetypes")) else {
        problems.push(format!("server \"{id}\" needs the filetypes it serves"));
        return None;
    };
    Some(LanguageServerContribution {
        id,
        command,
        filetypes,
        // Unvalidated: the server's own settings shape, not druk's.
        settings: obj.get("settings").filter(|s| s.is_object()).cloned(),
        install: parse_install(obj.get("install")),
    })
}

// ─── languages ─────────────────────────────────────────────────────────────

fn parse_language(raw: &Value, problems: &mut Vec<String>) -> Option<LanguageContribution> {
    let Some(obj) = raw.as_object() else {
        problems.push("a language must be an object".into());
        return None;
    };
    let Some(id) = id_of(obj) else {
        problems.push(format!("language id {} is not a name", shown(obj.get("id"))));
        return None;
    };
    let mut language = LanguageContribution {
        id: id.clone(),
        label: text(obj.get("label")),
        line_comment: text(obj.get("lineComment")),
        ..Default::default()
    };
    if let Some(pair) = string_list(obj.get("blockComment")).filter(|pair| pair.len() == 2) {
        language.block_comment = Some(pair);
    }

    // A wasm grammar is dropped (druk-rs has no tree-sitter runtime): the language still
    // names its files and comments, it just draws unhighlighted.
    let mut wasm_dropped = false;
    if let Some(grammar) = obj.get("grammar").and_then(Value::as_object) {
        if let Some(vendored) = text(grammar.get("vendored")) {
            language.grammar = Some(serde_json::json!({ "vendored": vendored }));
        } else if grammar.get("bundled") == Some(&Value::Bool(true)) {
            language.grammar = Some(serde_json::json!({ "bundled": true }));
        } else if text(grammar.get("wasm")).is_some() && text(grammar.get("query")).is_some() {
            wasm_dropped = true;
        } else {
            problems.push(format!("language \"{id}\": a grammar needs \"vendored\", \"bundled\", or wasm + query"));
            return None;
        }
    }

    if let Some(entries) = obj.get("patterns").and_then(Value::as_array) {
        for entry in entries {
            let Some(rule) = entry.as_object() else {
                continue;
            };
            let (Some(group), Some(re)) = (text(rule.get("group")), text(rule.get("re"))) else {
                problems.push(format!("language \"{id}\": a pattern needs a group and a regex"));
                return None;
            };
            language.patterns.push(PatternRule { group, re, flags: text(rule.get("flags")) });
        }
    }

    if language.grammar.is_none() && language.patterns.is_empty() && !wasm_dropped {
        problems.push(format!("language \"{id}\" has neither a grammar nor patterns"));
        return None;
    }

    if let Some(extensions) = string_list(obj.get("extensions")) {
        // Matched with `ends_with`, so a dotless "ts" would also claim `cats`.
        language.extensions =
            extensions.into_iter().map(|e| if e.starts_with('.') { e } else { format!(".{e}") }).collect();
    }
    if let Some(filenames) = string_list(obj.get("filenames")) {
        language.filenames = filenames;
    }
    if let Some(pattern) = text(obj.get("filenamePattern")) {
        if let Err(error) = regex::Regex::new(&pattern) {
            problems.push(format!("language \"{id}\": {error}"));
            return None;
        }
        language.filename_pattern = Some(pattern);
    }
    Some(language)
}

// ─── manifests ─────────────────────────────────────────────────────────────

fn categories_of(manifest: &ExtensionManifest) -> Vec<ExtensionCategory> {
    let mut found = Vec::new();
    if !manifest.languages.is_empty() {
        found.push(ExtensionCategory::Language);
    }
    if !manifest.language_servers.is_empty() {
        found.push(ExtensionCategory::Lsp);
    }
    if !manifest.themes.is_empty() {
        found.push(ExtensionCategory::Theme);
    }
    if !manifest.icons.is_empty() {
        found.push(ExtensionCategory::Icons);
    }
    found
}

/// `"2 themes, 1 icon theme"`-style summary of what an extension contributes.
pub fn contribution_summary(manifest: &ExtensionManifest) -> String {
    let parts = [
        (manifest.themes.len(), "theme"),
        (manifest.icons.len(), "icon theme"),
        (manifest.languages.len(), "language"),
        (manifest.language_servers.len(), "server"),
    ];
    parts
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, noun)| if *n == 1 { format!("1 {noun}") } else { format!("{n} {noun}s") })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Validate a manifest. Ok(manifest, soft problems) keeps the good contributions;
/// Err(problems) when it has no usable id/name.
pub fn parse_manifest(raw: &serde_json::Value, source: &str) -> Result<(ExtensionManifest, Vec<String>), Vec<String>> {
    // `source` names the manifest in problems the caller files; reasons stand alone.
    let _ = source;
    let mut problems = Vec::new();
    let Some(obj) = raw.as_object() else {
        return Err(vec!["not a JSON object".into()]);
    };
    let Some(id) = id_of(obj) else {
        return Err(vec![format!("id {} is missing, or is not a name", shown(obj.get("id")))]);
    };
    let list = |key: &str| obj.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let themes: Vec<_> = list("themes").iter().filter_map(|t| parse_theme(t, &mut problems)).collect();
    let icons: Vec<_> = list("icons").iter().filter_map(|t| parse_icon_theme(t, &mut problems)).collect();
    let languages: Vec<_> = list("languages").iter().filter_map(|l| parse_language(l, &mut problems)).collect();
    let language_servers: Vec<_> =
        list("languageServers").iter().filter_map(|s| parse_server(s, &mut problems)).collect();
    if themes.len() + icons.len() > 0 && languages.len() + language_servers.len() > 0 {
        problems.push(format!("\"{id}\" mixes themes with languages — an extension is one or the other"));
        return Err(problems);
    }
    if themes.is_empty() && icons.is_empty() && languages.is_empty() && language_servers.is_empty() {
        problems.push(format!("\"{id}\" contributes nothing dq-tui can use"));
    }
    let manifest = ExtensionManifest {
        name: text(obj.get("name")).unwrap_or_else(|| id.clone()),
        version: text(obj.get("version")).unwrap_or_else(|| "0.0.0".into()),
        description: text(obj.get("description")).unwrap_or_default(),
        id,
        languages,
        language_servers,
        themes,
        icons,
    };
    Ok((manifest, problems))
}

/// The compiled-in manifests, in load order.
const BUILTIN_MANIFESTS: &[&str] = &[
    include_str!("builtin_extensions/typescript.json"),
    include_str!("builtin_extensions/json.json"),
    include_str!("builtin_extensions/markdown.json"),
    include_str!("builtin_extensions/html.json"),
    include_str!("builtin_extensions/css.json"),
    include_str!("builtin_extensions/yaml.json"),
    include_str!("builtin_extensions/toml.json"),
    include_str!("builtin_extensions/dotenv.json"),
    include_str!("builtin_extensions/diff.json"),
    include_str!("builtin_extensions/rust.json"),
    include_str!("builtin_extensions/python.json"),
    include_str!("builtin_extensions/go.json"),
    include_str!("builtin_extensions/bash.json"),
    include_str!("builtin_extensions/c.json"),
    include_str!("builtin_extensions/cpp.json"),
    include_str!("builtin_extensions/java.json"),
    include_str!("builtin_extensions/ruby.json"),
    include_str!("builtin_extensions/lua.json"),
    include_str!("builtin_extensions/sql.json"),
];

fn extension_from(manifest: ExtensionManifest, source: String, builtin: bool) -> Extension {
    Extension { categories: categories_of(&manifest), manifest, source, builtin, disabled: false }
}

/// Built-in manifests (typescript, json, markdown, html, css, yaml, toml, dotenv, diff,
/// rust, python, go, bash, …) compiled into the binary; `builtin: true`.
pub fn builtin_extensions() -> Vec<Extension> {
    // A problem here is druk's own bug (covered by tests), so it is dropped, not reported.
    BUILTIN_MANIFESTS
        .iter()
        .filter_map(|raw| serde_json::from_str::<Value>(raw).ok())
        .filter_map(|raw| parse_manifest(&raw, BUILTIN_SOURCE).ok())
        .map(|(manifest, _)| extension_from(manifest, BUILTIN_SOURCE.to_string(), true))
        .collect()
}

/// `<dir>/<id>/extension.json` and `<dir>/<name>.json` (not the market's `index.json`), sorted.
fn manifests_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                Some(path.join(MANIFEST_FILE))
            } else if name.ends_with(".json") && name != "index.json" {
                Some(path)
            } else {
                None
            }
        })
        .collect();
    found.sort();
    found
}

/// Built-ins + `<user_dir>/{<id>/extension.json,<name>.json}` +
/// `<project_dir>/…`, marking `disabled` ones; a disk copy of a built-in id is
/// skipped and reported.
pub fn load_extensions(user_dir: &Path, project_dir: &Path, disabled: &[String]) -> LoadedExtensions {
    let mut extensions = builtin_extensions();
    let mut problems = Vec::new();
    let mut sources = manifests_in(user_dir);
    // The same directory twice (project == user) would report every extension as a duplicate.
    if project_dir != user_dir {
        sources.extend(manifests_in(project_dir));
    }
    for path in sources {
        // A folder without a manifest is not an extension (and not a problem).
        if !path.exists() {
            continue;
        }
        let source = path.display().to_string();
        let raw = match std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|body| serde_json::from_str::<Value>(&body).map_err(|e| e.to_string()))
        {
            Ok(raw) => raw,
            Err(reason) => {
                problems.push(ExtensionProblem { source, reason });
                continue;
            }
        };
        let manifest = match parse_manifest(&raw, &source) {
            Ok((manifest, soft)) => {
                problems.extend(soft.into_iter().map(|reason| ExtensionProblem { source: source.clone(), reason }));
                manifest
            }
            Err(hard) => {
                problems.extend(hard.into_iter().map(|reason| ExtensionProblem { source: source.clone(), reason }));
                continue;
            }
        };
        if let Some(held) = extensions.iter().find(|e| e.manifest.id == manifest.id) {
            // A built-in updates with druk itself; named rather than skipped, so the copy can be deleted.
            let reason = if held.builtin {
                format!("\"{}\" ships with dq-tui and updates with it — delete this copy", manifest.id)
            } else {
                format!("\"{}\" is already loaded from {}", manifest.id, held.source)
            };
            problems.push(ExtensionProblem { source, reason });
            continue;
        }
        extensions.push(extension_from(manifest, source, false));
    }
    for extension in &mut extensions {
        extension.disabled = disabled.contains(&extension.manifest.id);
    }
    LoadedExtensions { extensions, problems }
}

/// Parse `#rgb` / `#rrggbb` into a ratatui colour.
pub fn parse_hex_color(s: &str) -> Option<ratatui::style::Color> {
    let hex = s.trim().strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let digit = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok();
    match hex.len() {
        3 => {
            let (r, g, b) = (digit(0)?, digit(1)?, digit(2)?);
            Some(Color::Rgb(r * 17, g * 17, b * 17))
        }
        6 => {
            let pair = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
            Some(Color::Rgb(pair(0)?, pair(2)?, pair(4)?))
        }
        _ => None,
    }
}

fn syntax_style(raw: &Value) -> Option<SyntaxStyle> {
    let obj = raw.as_object()?;
    let color = |key: &str| obj.get(key).and_then(Value::as_str).and_then(parse_hex_color);
    let flag = |key: &str| obj.get(key).and_then(Value::as_bool).unwrap_or(false);
    Some(SyntaxStyle {
        fg: color("fg"),
        bg: color("bg"),
        bold: flag("bold"),
        italic: flag("italic"),
        underline: flag("underline"),
    })
}

/// Build a [`Theme`] from a manifest theme; keys it omits take `fallback`'s values.
pub fn theme_from_contribution(c: &ThemeContribution, fallback: &Theme) -> Theme {
    let mut ui = fallback.ui;
    for (key, value) in &c.ui {
        if let (Some(slot), Some(color)) = (ui_slot(&mut ui, key), parse_hex_color(value)) {
            *slot = color;
        }
    }
    let syntax: BTreeMap<String, SyntaxStyle> =
        c.syntax.iter().filter_map(|(group, raw)| syntax_style(raw).map(|style| (group.clone(), style))).collect();
    Theme {
        id: c.id.clone(),
        name: if c.name.is_empty() { c.id.clone() } else { c.name.clone() },
        ui,
        // Syntax groups are a palette: mixing the fallback's in would clash, so it is only
        // used whole, when the manifest defines none.
        syntax: if syntax.is_empty() { fallback.syntax.clone() } else { syntax },
    }
}

/// Every theme contributed by enabled extensions.
pub fn themes(loaded: &LoadedExtensions, fallback: &Theme) -> Vec<Theme> {
    let mut out: Vec<Theme> = Vec::new();
    for extension in loaded.extensions.iter().filter(|e| !e.disabled) {
        for contribution in &extension.manifest.themes {
            let theme = theme_from_contribution(contribution, fallback);
            // A later extension claiming an id replaces the earlier theme.
            match out.iter_mut().find(|t| t.id == theme.id) {
                Some(slot) => *slot = theme,
                None => out.push(theme),
            }
        }
    }
    out
}

/// Every icon theme contributed by enabled extensions.
pub fn icon_themes(loaded: &LoadedExtensions) -> Vec<IconTheme> {
    let mut out: Vec<IconTheme> = Vec::new();
    for extension in loaded.extensions.iter().filter(|e| !e.disabled) {
        for icons in &extension.manifest.icons {
            match out.iter_mut().find(|t| t.id == icons.id) {
                Some(slot) => *slot = icons.clone(),
                None => out.push(icons.clone()),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ui_json(color: &str) -> Value {
        Value::Object(UI_KEYS.iter().map(|k| (k.to_string(), Value::String(color.into()))).collect())
    }

    fn fallback() -> Theme {
        let c = Color::Rgb(1, 2, 3);
        let ui = ThemeUi {
            bg: c,
            panel_bg: c,
            bar_bg: c,
            status_bg: c,
            status_fg: c,
            text: c,
            dim: c,
            faint: c,
            accent: c,
            active_tab_fg: c,
            inactive_tab_fg: c,
            tree_selected_bg: c,
            tree_focus_bg: c,
            dirty: c,
            error: c,
            folder: c,
            cursor: c,
            scrollbar: c,
            gutter: c,
            current_line: c,
            indent_guide: c,
            git_added: c,
            git_modified: c,
            git_deleted: c,
        };
        let mut syntax = BTreeMap::new();
        syntax.insert("keyword".into(), SyntaxStyle { fg: Some(c), ..Default::default() });
        Theme { id: "dark".into(), name: "Dark".into(), ui, syntax }
    }

    #[test]
    fn ids() {
        assert!(is_id("rust"));
        assert!(is_id("my-ext.v2"));
        assert!(is_id("_x"));
        assert!(!is_id(".."));
        assert!(!is_id(".hidden"));
        assert!(!is_id(""));
        assert!(!is_id("a/b"));
        assert!(!is_id("a b"));
    }

    #[test]
    fn hex_colors() {
        assert_eq!(parse_hex_color("#ff8000"), Some(Color::Rgb(255, 128, 0)));
        assert_eq!(parse_hex_color("#fff"), Some(Color::Rgb(255, 255, 255)));
        assert_eq!(parse_hex_color("#A1b2C3"), Some(Color::Rgb(0xa1, 0xb2, 0xc3)));
        assert_eq!(parse_hex_color("fff"), None);
        assert_eq!(parse_hex_color("#ffff"), None);
        assert_eq!(parse_hex_color("#gggggg"), None);
        assert_eq!(parse_hex_color("#ééé"), None);
    }

    #[test]
    fn rejects_non_objects_and_bad_ids() {
        assert!(parse_manifest(&json!([]), "x").is_err());
        assert!(parse_manifest(&json!({"name": "x"}), "x").is_err());
        assert!(parse_manifest(&json!({"id": "../evil"}), "x").is_err());
    }

    #[test]
    fn empty_manifest_is_a_soft_problem() {
        let (m, problems) = parse_manifest(&json!({"id": "x"}), "x").unwrap();
        assert_eq!(m.name, "x");
        assert_eq!(m.version, "0.0.0");
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("contributes nothing"));
    }

    #[test]
    fn mixing_kinds_is_refused() {
        let raw = json!({
            "id": "mixed",
            "themes": [{"id": "t", "ui": ui_json("#000000"), "syntax": {}}],
            "languages": [{"id": "l", "patterns": [{"group": "keyword", "re": "\\bif\\b"}]}],
        });
        let problems = parse_manifest(&raw, "x").unwrap_err();
        assert!(problems.iter().any(|p| p.contains("mixes themes")));
    }

    #[test]
    fn languages_keep_the_good_and_report_the_bad() {
        let raw = json!({
            "id": "nim",
            "name": "Nim",
            "version": "1.2.3",
            "languages": [
                {"id": "nim", "lineComment": "#", "extensions": ["nim", ".nims"],
                 "blockComment": ["#[", "]#"],
                 "patterns": [{"group": "keyword", "re": "\\bproc\\b", "flags": "i"}]},
                {"id": "nograms"},
                {"id": "bad", "patterns": [{"group": "x"}]},
                {"id": "wasmy", "grammar": {"wasm": "g.wasm", "query": "h.scm"}, "extensions": [".w"]},
                {"id": "vend", "grammar": {"vendored": "tsx"}, "label": "v", "filenamePattern": "^Vfile$"},
            ],
            "languageServers": [
                {"id": "nimls", "command": ["nimlangserver"], "filetypes": ["nim"],
                 "install": {"kind": "manual", "command": "nimble install nimlangserver"},
                 "settings": {"nim": {"a": 1}}},
                {"id": "nocmd", "filetypes": ["nim"]},
                {"id": "dl", "command": ["x"], "filetypes": ["nim"],
                 "install": {"kind": "download", "url": "https://e/x"}},
            ],
        });
        let (m, problems) = parse_manifest(&raw, "x").unwrap();
        assert_eq!(m.name, "Nim");
        assert_eq!(m.version, "1.2.3");
        let ids: Vec<_> = m.languages.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, ["nim", "wasmy", "vend"]);
        assert_eq!(m.languages[0].extensions, [".nim", ".nims"]);
        assert_eq!(m.languages[0].block_comment, Some(vec!["#[".into(), "]#".into()]));
        assert_eq!(m.languages[0].patterns[0].flags.as_deref(), Some("i"));
        assert_eq!(m.languages[1].grammar, None);
        assert_eq!(m.languages[2].grammar, Some(json!({"vendored": "tsx"})));
        assert_eq!(m.languages[2].filename_pattern.as_deref(), Some("^Vfile$"));
        assert_eq!(m.language_servers.len(), 2);
        assert_eq!(m.language_servers[0].install, Some(json!({"kind": "manual", "command": "nimble install nimlangserver"})));
        assert_eq!(m.language_servers[0].settings, Some(json!({"nim": {"a": 1}})));
        assert_eq!(m.language_servers[1].install, Some(json!({"kind": "download", "url": "https://e/x"})));
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert_eq!(categories_of(&m), [ExtensionCategory::Language, ExtensionCategory::Lsp]);
        assert_eq!(contribution_summary(&m), "3 languages, 2 servers");
    }

    #[test]
    fn themes_and_icons_parse() {
        let mut ui = ui_json("#112233");
        ui.as_object_mut().unwrap().remove("gitDeleted");
        ui.as_object_mut().unwrap().insert("accent".into(), json!("#ff0000"));
        let raw = json!({
            "id": "pack",
            "themes": [
                {"id": "night", "name": "Night", "ui": ui,
                 "syntax": {"comment": {"fg": "#616e88", "italic": true}, "keyword": {"bold": true, "fg": "red"},
                            "junk": 3}},
                {"id": "noui"},
            ],
            "icons": [{
                "id": "glyphs",
                "definitions": {"folderDef": {"glyph": "D", "open": "O", "color": "#00ff00"}, "wide": "漢"},
                "file": "f",
                "folder": "folderDef",
                "names": {"Package.JSON": "p", "bad": "too long"},
                "extensions": {".RS": {"glyph": "r", "color": "#ff0000"}, "x": "wide"},
                "folders": {"Src": "folderDef"},
                "patchedFont": true,
            }],
        });
        let (m, problems) = parse_manifest(&raw, "x").unwrap();
        assert_eq!(m.themes.len(), 1);
        assert!(problems.iter().any(|p| p.contains("gitDeleted")));
        assert!(problems.iter().any(|p| p.contains("\"noui\" has no ui")));
        assert!(problems.iter().any(|p| p.contains("junk")));
        let icons = &m.icons[0];
        assert!(icons.patched_font);
        assert_eq!(icons.file.glyph, "f");
        assert_eq!(icons.folder, IconEntry { glyph: "D".into(), color: Some("#00ff00".into()) });
        assert_eq!(icons.folder_open.glyph, "D");
        assert_eq!(icons.names.get("package.json").unwrap().glyph, "p");
        assert!(!icons.names.contains_key("bad"));
        assert_eq!(icons.extensions.get("rs").unwrap().color.as_deref(), Some("#ff0000"));
        assert!(!icons.extensions.contains_key("x"));
        assert_eq!(icons.folders.get("src").unwrap().glyph, "D");
        assert_eq!(icons.folders_open.get("src").unwrap().glyph, "O");

        let theme = theme_from_contribution(&m.themes[0], &fallback());
        assert_eq!(theme.id, "night");
        assert_eq!(theme.name, "Night");
        assert_eq!(theme.ui.accent, Color::Rgb(255, 0, 0));
        assert_eq!(theme.ui.bg, Color::Rgb(0x11, 0x22, 0x33));
        // Omitted key falls back.
        assert_eq!(theme.ui.git_deleted, Color::Rgb(1, 2, 3));
        let comment = theme.syntax.get("comment").unwrap();
        assert_eq!(comment.fg, Some(Color::Rgb(0x61, 0x6e, 0x88)));
        assert!(comment.italic && !comment.bold);
        let keyword = theme.syntax.get("keyword").unwrap();
        assert!(keyword.bold);
        assert_eq!(keyword.fg, None);
    }

    #[test]
    fn theme_without_syntax_takes_fallback_syntax() {
        let c = ThemeContribution { id: "t".into(), ..Default::default() };
        let theme = theme_from_contribution(&c, &fallback());
        assert_eq!(theme.name, "t");
        assert_eq!(theme.syntax, fallback().syntax);
        assert_eq!(theme.ui, fallback().ui);
    }

    #[test]
    fn builtins_all_parse_cleanly() {
        for raw in BUILTIN_MANIFESTS {
            let value: Value = serde_json::from_str(raw).expect("builtin manifest is JSON");
            let (manifest, problems) = parse_manifest(&value, BUILTIN_SOURCE).expect("builtin parses");
            assert!(problems.is_empty(), "{}: {problems:?}", manifest.id);
        }
        let builtins = builtin_extensions();
        assert_eq!(builtins.len(), BUILTIN_MANIFESTS.len());
        assert!(builtins.iter().all(|e| e.builtin && !e.disabled && e.source == BUILTIN_SOURCE));
        let ids: Vec<_> = builtins.iter().map(|e| e.manifest.id.as_str()).collect();
        for id in ["typescript", "json", "markdown", "rust", "python", "go", "bash", "dotenv", "diff"] {
            assert!(ids.contains(&id), "{id}");
        }
        let rust = builtins.iter().find(|e| e.manifest.id == "rust").unwrap();
        assert_eq!(rust.manifest.language_servers[0].command, ["rust-analyzer"]);
        assert_eq!(rust.categories, [ExtensionCategory::Language, ExtensionCategory::Lsp]);
        let ts = builtins.iter().find(|e| e.manifest.id == "typescript").unwrap();
        assert_eq!(ts.manifest.languages.len(), 4);
    }

    #[test]
    fn loads_from_disk_with_problems_and_disabled() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(user.path().join("nord")).unwrap();
        std::fs::write(
            user.path().join("nord").join("extension.json"),
            json!({"id": "nord", "themes": [{"id": "nord", "name": "Nord", "ui": ui_json("#2e3440"),
                    "syntax": {"keyword": {"fg": "#81a1c1"}}}]})
            .to_string(),
        )
        .unwrap();
        std::fs::create_dir(user.path().join("empty-folder")).unwrap();
        std::fs::write(user.path().join("broken.json"), "{ nope").unwrap();
        std::fs::write(user.path().join("index.json"), "{ ignored").unwrap();
        std::fs::write(user.path().join("notes.txt"), "ignored").unwrap();
        std::fs::write(
            user.path().join("rust.json"),
            json!({"id": "rust", "languages": [{"id": "rust", "grammar": {"vendored": "rust"}}]}).to_string(),
        )
        .unwrap();
        std::fs::write(
            project.path().join("nim.json"),
            json!({"id": "nim", "languages": [{"id": "nim", "patterns": [{"group": "k", "re": "x"}]}]}).to_string(),
        )
        .unwrap();
        std::fs::write(
            project.path().join("nord2.json"),
            json!({"id": "nord", "icons": [{"id": "i"}]}).to_string(),
        )
        .unwrap();
        std::fs::write(
            project.path().join("icons.json"),
            json!({"id": "icons", "icons": [{"id": "boxes", "file": "f"}]}).to_string(),
        )
        .unwrap();

        let loaded = load_extensions(user.path(), project.path(), &["nim".to_string(), "python".to_string()]);
        let ids: Vec<_> = loaded.extensions.iter().map(|e| e.manifest.id.as_str()).collect();
        assert!(ids.contains(&"nord") && ids.contains(&"nim") && ids.contains(&"icons"));
        assert_eq!(ids.iter().filter(|id| **id == "rust").count(), 1);
        assert_eq!(ids.iter().filter(|id| **id == "nord").count(), 1);
        let nim = loaded.extensions.iter().find(|e| e.manifest.id == "nim").unwrap();
        assert!(nim.disabled && !nim.builtin);
        assert!(nim.source.ends_with("nim.json"));
        assert!(loaded.extensions.iter().find(|e| e.manifest.id == "python").unwrap().disabled);

        let reasons: Vec<_> = loaded.problems.iter().map(|p| (p.source.as_str(), p.reason.as_str())).collect();
        assert!(reasons.iter().any(|(s, _)| s.ends_with("broken.json")), "{reasons:?}");
        assert!(reasons.iter().any(|(s, r)| s.ends_with("rust.json") && r.contains("ships with dq-tui")));
        assert!(reasons.iter().any(|(s, r)| s.ends_with("nord2.json") && r.contains("already loaded from")));
        assert!(!reasons.iter().any(|(s, _)| s.contains("index.json") || s.contains("empty-folder")));

        let themes = themes(&loaded, &fallback());
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].ui.bg, Color::Rgb(0x2e, 0x34, 0x40));
        let icons = icon_themes(&loaded);
        assert_eq!(icons.len(), 1);
        assert_eq!(icons[0].id, "boxes");
        assert_eq!(icons[0].folder.glyph, "▸");
        assert_eq!(icons[0].folder_open.glyph, "▾");

        let mut off = loaded.clone();
        for e in &mut off.extensions {
            e.disabled = true;
        }
        assert!(super::themes(&off, &fallback()).is_empty());
        assert!(icon_themes(&off).is_empty());
    }

    #[test]
    fn missing_dirs_load_only_builtins() {
        let loaded = load_extensions(Path::new("/nonexistent/a"), Path::new("/nonexistent/b"), &[]);
        assert_eq!(loaded.extensions.len(), BUILTIN_MANIFESTS.len());
        assert!(loaded.problems.is_empty());
    }

    #[test]
    fn download_install_picks_this_machine() {
        let key = machine_key();
        let raw = json!({"kind": "download", "urls": {key: "https://e/mine"}, "command": "build it"});
        assert_eq!(parse_install(Some(&raw)), Some(json!({"kind": "download", "url": "https://e/mine"})));
        let raw = json!({"kind": "download", "urls": {"plan9-mips": "u"}, "command": "build it"});
        assert_eq!(parse_install(Some(&raw)), Some(json!({"kind": "manual", "command": "build it"})));
        assert_eq!(parse_install(Some(&json!({"kind": "npm", "packages": []}))), None);
    }
}
