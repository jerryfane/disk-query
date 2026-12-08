//! Two config layers: `~/.config/dq-tui/config.json` (every key, rewritten whole) and
//! `<project>/.dq-tui/settings.json` (only overrides). Lenient per-key validation.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::types::{
    Config, PartialConfig, SIDEBAR_AUTO_MAX, SIDEBAR_AUTO_MIN, SIDEBAR_AUTO_SHARE, SIDEBAR_MAX, SIDEBAR_MIN,
    SidebarWidth,
};

/// `$XDG_CONFIG_HOME/dq-tui` or `~/.config/dq-tui`.
pub fn config_dir() -> PathBuf {
    // Treat empty XDG_CONFIG_HOME as unset (per XDG spec) — joining "" would put config in cwd.
    match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(xdg) => PathBuf::from(xdg).join("dq-tui"),
        None => home_dir().join(".config").join("dq-tui"),
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `<config_dir>/config.json`
pub fn user_config_file() -> PathBuf {
    config_dir().join("config.json")
}

/// `<root>/.dq-tui/settings.json`
pub fn project_config_file(root: &Path) -> PathBuf {
    root.join(".dq-tui").join("settings.json")
}

/// `<config_dir>/sessions.json`
pub fn sessions_file() -> PathBuf {
    config_dir().join("sessions.json")
}

/// `<config_dir>/review.json`
pub fn review_file() -> PathBuf {
    config_dir().join("review.json")
}

/// `<config_dir>/extensions`
pub fn user_extensions_dir() -> PathBuf {
    config_dir().join("extensions")
}

/// `<root>/.dq-tui/extensions`
pub fn project_extensions_dir(root: &Path) -> PathBuf {
    root.join(".dq-tui").join("extensions")
}

#[derive(Clone, Copy)]
enum Kind {
    Bool,
    Text,
    Among(&'static [&'static str]),
    /// Integer range (floored), inclusive.
    Range(f64, f64),
    SidebarWidth,
    Https,
    /// string → string[]
    Commands,
    /// string → string
    Strings,
    /// string[] (non-strings dropped)
    Ids,
    /// ServerConfigEntry[] (`[{ id, label?, host?, root? }]`)
    Servers,
}

/// Every known key and its validator (druk's `VALIDATORS`).
const KEYS: &[(&str, Kind)] = &[
    ("autoSaveOnBlur", Kind::Bool),
    ("breadcrumbs", Kind::Bool),
    ("checkUpdates", Kind::Bool),
    ("cursorStyle", Kind::Among(&["block", "line", "underline"])),
    ("diffView", Kind::Among(&["inline", "split", "auto"])),
    ("diffWrap", Kind::Bool),
    ("disabledExtensions", Kind::Ids),
    ("extensionRegistry", Kind::Https),
    ("extensionUpdates", Kind::Bool),
    ("formatOnSave", Kind::Bool),
    ("formatters", Kind::Commands),
    ("gitPanelView", Kind::Among(&["tree", "list"])),
    ("gitScanDepth", Kind::Range(0.0, 5.0)),
    ("iconTheme", Kind::Text),
    ("iconThemeDark", Kind::Text),
    ("iconThemeLight", Kind::Text),
    ("iconThemeSync", Kind::Bool),
    ("keybindings", Kind::Strings),
    ("lsp", Kind::Bool),
    ("lspAutoInstall", Kind::Bool),
    ("lspCompletion", Kind::Bool),
    ("lspInline", Kind::Bool),
    ("lspServers", Kind::Commands),
    ("markdownPreview", Kind::Bool),
    ("respectGitignore", Kind::Bool),
    ("reviewInline", Kind::Bool),
    ("scrollPastEnd", Kind::Bool),
    ("servers", Kind::Servers),
    ("showDotfiles", Kind::Bool),
    ("showSizes", Kind::Bool),
    ("sidebarPosition", Kind::Among(&["left", "right"])),
    ("sidebarWidth", Kind::SidebarWidth),
    ("skipUpdate", Kind::Text),
    ("tabIcons", Kind::Bool),
    ("tabSize", Kind::Range(1.0, 16.0)),
    ("terminalTitle", Kind::Bool),
    ("theme", Kind::Text),
    ("themeDark", Kind::Text),
    ("themeLight", Kind::Text),
    ("themeSync", Kind::Bool),
    ("tooltips", Kind::Bool),
    ("transparent", Kind::Bool),
    ("trimOnSave", Kind::Bool),
    ("typescriptTsdk", Kind::Text),
    ("vim", Kind::Bool),
    ("wrap", Kind::Bool),
];

/// Is `key` a config key druk knows?
pub fn is_config_key(key: &str) -> bool {
    KEYS.iter().any(|(k, _)| *k == key)
}

fn floored(n: &serde_json::Number) -> Value {
    let f = n.as_f64().unwrap_or(0.0).floor();
    Value::from(f as i64)
}

fn validate(kind: Kind, raw: &Value) -> Option<Value> {
    match kind {
        Kind::Bool => raw.as_bool().map(Value::Bool),
        Kind::Text => raw.as_str().map(|s| Value::String(s.to_string())),
        Kind::Among(values) => raw.as_str().filter(|s| values.contains(s)).map(|s| Value::String(s.into())),
        Kind::Range(lo, hi) => match raw {
            Value::Number(n) => n.as_f64().filter(|f| *f >= lo && *f <= hi).map(|_| floored(n)),
            _ => None,
        },
        Kind::SidebarWidth => match raw {
            Value::String(s) if s == "auto" => Some(Value::String("auto".into())),
            Value::Number(n) => n
                .as_f64()
                .filter(|f| *f >= SIDEBAR_MIN as f64 && *f <= SIDEBAR_MAX as f64)
                .map(|_| floored(n)),
            _ => None,
        },
        Kind::Https => raw.as_str().filter(|s| s.starts_with("https://")).map(|s| Value::String(s.into())),
        Kind::Commands => {
            let obj = raw.as_object()?;
            let mut out = serde_json::Map::new();
            for (id, cmd) in obj {
                if let Some(parts) = cmd.as_array()
                    && parts.iter().all(Value::is_string)
                {
                    out.insert(id.clone(), cmd.clone());
                }
            }
            Some(Value::Object(out))
        }
        Kind::Strings => {
            let obj = raw.as_object()?;
            let out: serde_json::Map<String, Value> =
                obj.iter().filter(|(_, v)| v.is_string()).map(|(k, v)| (k.clone(), v.clone())).collect();
            Some(Value::Object(out))
        }
        Kind::Ids => {
            let arr = raw.as_array()?;
            Some(Value::Array(arr.iter().filter(|v| v.is_string()).cloned().collect()))
        }
        Kind::Servers => {
            let arr = raw.as_array()?;
            let mut out = Vec::new();
            for item in arr {
                let Some(obj) = item.as_object() else { continue };
                let Some(id) = obj.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let mut entry = serde_json::Map::new();
                entry.insert("id".into(), Value::String(id.to_string()));
                for k in ["label", "host", "root"] {
                    if let Some(v) = obj.get(k).and_then(Value::as_str) {
                        entry.insert(k.into(), Value::String(v.to_string()));
                    }
                }
                out.push(Value::Object(entry));
            }
            Some(Value::Array(out))
        }
    }
}

/// Validate each known key of a JSON object (unknown keys dropped, bad values dropped).
/// Validators: bools; `cursorStyle` ∈ block|line|underline; `diffView` ∈
/// inline|split|auto; `gitPanelView` ∈ tree|list; `sidebarPosition` ∈ left|right;
/// `tabSize` 1..=16 (floored); `gitScanDepth` 0..=5; `sidebarWidth` "auto" | 15..=80;
/// `extensionRegistry` must start with https://; maps of string→string[] /
/// string→string keep only well-typed entries; `theme*`/`iconTheme*` are strings
/// (existence is checked by `app` against the registry).
pub fn parse_partial(raw: &serde_json::Value) -> PartialConfig {
    let mut out = PartialConfig::new();
    let Some(obj) = raw.as_object() else { return out };
    for (key, value) in obj {
        if let Some((_, kind)) = KEYS.iter().find(|(k, _)| k == key)
            && let Some(v) = validate(*kind, value)
        {
            out.insert(key.clone(), v);
        }
    }
    out
}

/// Apply validated layer values onto `base` key by key. Every value already passed its
/// validator, so the typed round-trip cannot fail; a key that somehow does is skipped.
fn apply(base: &Config, layer: &PartialConfig) -> Config {
    let Ok(Value::Object(mut obj)) = serde_json::to_value(base) else { return base.clone() };
    let mut config = base.clone();
    for (key, value) in layer {
        if value.is_null() || !is_config_key(key) {
            continue;
        }
        let previous = obj.insert(key.clone(), value.clone());
        match serde_json::from_value::<Config>(Value::Object(obj.clone())) {
            Ok(c) => config = c,
            Err(_) => {
                // Roll back the one bad key.
                match previous {
                    Some(p) => obj.insert(key.clone(), p),
                    None => obj.remove(key),
                };
            }
        }
    }
    config
}

/// `Config::default()` with a validated layer applied.
pub fn from_partial(layer: &PartialConfig) -> Config {
    apply(&Config::default(), layer)
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// User config at `path`; defaults on any error.
pub fn load_user_config(path: &Path) -> Config {
    match read_json(path) {
        Some(raw) => from_partial(&parse_partial(&raw)),
        None => Config::default(),
    }
}

/// Project layer at `<root>/.druk/settings.json`; empty on any error.
pub fn load_project_config(root: &Path) -> PartialConfig {
    read_json(&project_config_file(root)).map(|raw| parse_partial(&raw)).unwrap_or_default()
}

/// Effective config: `user` with each present project key applied (whole-value replace).
pub fn resolve(user: &Config, project: &PartialConfig) -> Config {
    apply(user, project)
}

fn pretty(value: &impl serde::Serialize) -> io::Result<String> {
    let mut s = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    s.push('\n');
    Ok(s)
}

/// Pretty JSON (2-space) + trailing newline, written atomically.
pub fn save_user_config(path: &Path, config: &Config) -> io::Result<()> {
    crate::core::fs::write_atomic(path, pretty(config)?.as_bytes())
}

/// Writes only the overrides (`{}` when empty), atomically, creating `.druk/`.
pub fn save_project_config(root: &Path, overrides: &PartialConfig) -> io::Result<()> {
    let kept: serde_json::Map<String, Value> =
        overrides.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect();
    crate::core::fs::write_atomic(&project_config_file(root), pretty(&kept)?.as_bytes())
}

/// Set one key in a layer from a typed config value (`serde_json::to_value(config)[key]`),
/// or remove it when `value` is None (the settings page's reset).
pub fn set_key(layer: &mut PartialConfig, key: &str, value: Option<serde_json::Value>) {
    match value {
        Some(v) if !v.is_null() => {
            layer.insert(key.to_string(), v);
        }
        _ => {
            layer.remove(key);
        }
    }
}

/// Sidebar columns: Fixed(n) → n; Auto → clamp(round(width * 0.25), 30, 60).
pub fn sidebar_columns(width: SidebarWidth, terminal_width: u16) -> u16 {
    match width {
        SidebarWidth::Fixed(n) => n,
        SidebarWidth::Auto => {
            let share = (terminal_width as f32 * SIDEBAR_AUTO_SHARE).round() as u16;
            share.clamp(SIDEBAR_AUTO_MIN, SIDEBAR_AUTO_MAX)
        }
    }
}

/// `disabledExtensions` pre-read (project layer wins, then user), before full parsing.
pub fn read_disabled_extensions(user_file: &Path, root: &Path) -> Vec<String> {
    let layer = |file: &Path| -> Option<Vec<String>> {
        let raw = read_json(file)?;
        let ids = validate(Kind::Ids, raw.get("disabledExtensions")?)?;
        Some(ids.as_array()?.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
    };
    layer(&project_config_file(root)).or_else(|| layer(user_file)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{CursorStyle, DiffViewMode, GitPanelView, SidebarPosition};
    use serde_json::json;

    #[test]
    fn partial_validates_each_key() {
        let raw = json!({
            "vim": true,
            "wrap": "yes",
            "unknown": 1,
            "cursorStyle": "line",
            "diffView": "sideways",
            "tabSize": 4.7,
            "gitScanDepth": 9,
            "sidebarWidth": 22.9,
            "sidebarPosition": "right",
            "gitPanelView": "list",
            "extensionRegistry": "http://insecure/",
            "formatters": {".ts": ["prettier", "{}"], ".rs": "rustfmt", ".go": ["gofmt", 1]},
            "keybindings": {"save": "Ctrl+S", "quit": 3},
            "disabledExtensions": ["a", 2, "b"],
            "theme": "nord",
        });
        let p = parse_partial(&raw);
        assert_eq!(p.get("vim"), Some(&json!(true)));
        assert!(!p.contains_key("wrap"));
        assert!(!p.contains_key("unknown"));
        assert_eq!(p.get("cursorStyle"), Some(&json!("line")));
        assert!(!p.contains_key("diffView"));
        assert_eq!(p.get("tabSize"), Some(&json!(4)));
        assert!(!p.contains_key("gitScanDepth"));
        assert_eq!(p.get("sidebarWidth"), Some(&json!(22)));
        assert!(!p.contains_key("extensionRegistry"));
        assert_eq!(p.get("formatters"), Some(&json!({".ts": ["prettier", "{}"]})));
        assert_eq!(p.get("keybindings"), Some(&json!({"save": "Ctrl+S"})));
        assert_eq!(p.get("disabledExtensions"), Some(&json!(["a", "b"])));
        assert_eq!(p.get("theme"), Some(&json!("nord")));

        let c = from_partial(&p);
        assert!(c.vim);
        assert!(c.wrap);
        assert_eq!(c.cursor_style, CursorStyle::Line);
        assert_eq!(c.tab_size, 4);
        assert_eq!(c.sidebar_width, SidebarWidth::Fixed(22));
        assert_eq!(c.sidebar_position, SidebarPosition::Right);
        assert_eq!(c.git_panel_view, GitPanelView::List);
        assert_eq!(c.diff_view, DiffViewMode::Auto);
        assert_eq!(c.formatters.get(".ts").unwrap(), &vec!["prettier".to_string(), "{}".to_string()]);
        assert_eq!(c.theme, "nord");
        assert_eq!(c.disabled_extensions, vec!["a", "b"]);
    }

    #[test]
    fn range_edges() {
        let p = parse_partial(&json!({"tabSize": 0, "gitScanDepth": 0, "sidebarWidth": 14}));
        assert!(!p.contains_key("tabSize"));
        assert_eq!(p.get("gitScanDepth"), Some(&json!(0)));
        assert!(!p.contains_key("sidebarWidth"));
        let p = parse_partial(&json!({"tabSize": 16, "sidebarWidth": "auto", "gitScanDepth": 4.9}));
        assert_eq!(p.get("tabSize"), Some(&json!(16)));
        assert_eq!(p.get("sidebarWidth"), Some(&json!("auto")));
        assert_eq!(p.get("gitScanDepth"), Some(&json!(4)));
        let p_over = parse_partial(&json!({"gitScanDepth": 5.9}));
        assert!(!p_over.contains_key("gitScanDepth"));
        assert!(parse_partial(&json!([1, 2])).is_empty());
        assert!(parse_partial(&json!("x")).is_empty());
    }

    #[test]
    fn load_defaults_on_garbage() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("config.json");
        assert_eq!(load_user_config(&f), Config::default());
        std::fs::write(&f, "{not json").unwrap();
        assert_eq!(load_user_config(&f), Config::default());
        std::fs::write(&f, r#"{"vim": true, "tabSize": "big"}"#).unwrap();
        let c = load_user_config(&f);
        assert!(c.vim);
        assert_eq!(c.tab_size, 2);
        assert!(load_project_config(d.path()).is_empty());
    }

    #[test]
    fn save_and_reload_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("dq-tui/config.json");
        let c = Config { vim: true, tab_size: 8, sidebar_width: SidebarWidth::Fixed(40), ..Config::default() };
        save_user_config(&f, &c).unwrap();
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.ends_with("}\n"));
        assert!(text.contains("\n  \"vim\": true"));
        assert!(text.contains("\"sidebarWidth\": 40"));
        assert_eq!(load_user_config(&f), c);
        // Defaults round-trip too (sidebarWidth "auto").
        save_user_config(&f, &Config::default()).unwrap();
        assert!(std::fs::read_to_string(&f).unwrap().contains("\"sidebarWidth\": \"auto\""));
        assert_eq!(load_user_config(&f), Config::default());
    }

    #[test]
    fn project_layer_resolve_and_save() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let user = Config {
            formatters: [(".ts".to_string(), vec!["a".to_string()]), (".rs".to_string(), vec!["b".to_string()])]
                .into_iter()
                .collect(),
            ..Config::default()
        };
        let mut layer = PartialConfig::new();
        set_key(&mut layer, "tabSize", Some(json!(4)));
        set_key(&mut layer, "formatters", Some(json!({".go": ["gofmt"]})));
        save_project_config(root, &layer).unwrap();
        let loaded = load_project_config(root);
        assert_eq!(loaded, layer);
        let eff = resolve(&user, &loaded);
        assert_eq!(eff.tab_size, 4);
        // Whole-value replace for object maps.
        assert_eq!(eff.formatters.len(), 1);
        assert!(eff.formatters.contains_key(".go"));
        set_key(&mut layer, "tabSize", None);
        set_key(&mut layer, "formatters", None);
        save_project_config(root, &layer).unwrap();
        assert_eq!(std::fs::read_to_string(project_config_file(root)).unwrap(), "{}\n");
    }

    #[test]
    fn sidebar_widths() {
        assert_eq!(sidebar_columns(SidebarWidth::Fixed(17), 300), 17);
        assert_eq!(sidebar_columns(SidebarWidth::Auto, 80), 30);
        assert_eq!(sidebar_columns(SidebarWidth::Auto, 160), 40);
        assert_eq!(sidebar_columns(SidebarWidth::Auto, 162), 41); // 40.5 rounds up
        assert_eq!(sidebar_columns(SidebarWidth::Auto, 1000), 60);
    }

    #[test]
    fn disabled_extensions_layering() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("config.json");
        let root = d.path().join("proj");
        assert!(read_disabled_extensions(&user, &root).is_empty());
        std::fs::write(&user, r#"{"disabledExtensions": ["u", 3]}"#).unwrap();
        assert_eq!(read_disabled_extensions(&user, &root), vec!["u"]);
        std::fs::create_dir_all(root.join(".dq-tui")).unwrap();
        std::fs::write(project_config_file(&root), r#"{"disabledExtensions": []}"#).unwrap();
        assert!(read_disabled_extensions(&user, &root).is_empty());
    }

    #[test]
    fn every_key_is_a_config_field() {
        let obj = serde_json::to_value(Config::default()).unwrap();
        let obj = obj.as_object().unwrap();
        for (k, _) in KEYS {
            assert!(obj.contains_key(*k), "{k} not in Config");
        }
        assert_eq!(obj.len(), KEYS.len());
        // Every default passes its own validator.
        let p = parse_partial(&serde_json::Value::Object(obj.clone()));
        assert_eq!(p.len(), KEYS.len());
    }

    #[test]
    fn dirs() {
        assert!(user_config_file().ends_with("dq-tui/config.json"));
        assert!(sessions_file().ends_with("dq-tui/sessions.json"));
        assert!(review_file().ends_with("dq-tui/review.json"));
        assert_eq!(project_extensions_dir(Path::new("/r")), PathBuf::from("/r/.dq-tui/extensions"));
    }
}
