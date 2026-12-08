//! Multi-server auto-discovery: local machine, `herdr-core machine ls`, `~/.ssh/config`,
//! and user overrides from `config.json` (`servers`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::types::{ServerConfigEntry, ServerEntry, ServerSource, ServerStatus};

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()))
        .map(PathBuf::from)
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = home_dir()
    {
        return home.join(rest);
    }
    if path == "~"
        && let Some(home) = home_dir()
    {
        return home;
    }
    PathBuf::from(path)
}

fn default_containers_expanded(id: &str) -> bool {
    matches!(id, "pv1" | "legion")
}

fn local_display_label() -> String {
    #[cfg(target_os = "macos")]
    {
        "This Mac".into()
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("COMPUTERNAME"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::fs::read_to_string("/etc/hostname")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "local".into())
    }
}

fn local_server_entry() -> ServerEntry {
    let root = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "~".into());
    ServerEntry {
        id: "local".into(),
        label: local_display_label(),
        host: None,
        root,
        source: ServerSource::Local,
        status: ServerStatus::Local,
        disk_summary: crate::core::remote::query_capacity(None),
        dq_available: crate::core::dq_sizes::local_dq_bin().is_some(),
        containers: Vec::new(),
        containers_expanded: false,
    }
}

/// Discover all available servers in priority order:
/// 1. Local machine (`id = "local"`, `host = None`, `source = Local`, `status = Local`)
/// 2. `herdr-core machine ls` (best-effort; silently skipped if `herdr-core` is absent)
/// 3. `~/.ssh/config` `Host` blocks (skipping wildcard `*`/`?` patterns and negated `!` hosts)
/// 4. `config_servers` overrides/extras (matching `id` overrides `label`/`host`/`root`; new ids append)
///
/// Deduplicates by `id` (preserving richer metadata / merging overrides).
pub fn discover_servers(config_servers: &[ServerConfigEntry]) -> Vec<ServerEntry> {
    let local = local_server_entry();
    let herdr = run_herdr_machines();
    let ssh = load_ssh_config_file();
    merge_servers(local, herdr, ssh, config_servers)
}

/// Pure merge/dedup helper (exposed `pub(crate)` for deterministic unit tests).
pub(crate) fn merge_servers(
    local: ServerEntry,
    herdr: Vec<ServerEntry>,
    ssh: Vec<ServerEntry>,
    config_servers: &[ServerConfigEntry],
) -> Vec<ServerEntry> {
    let mut out: Vec<ServerEntry> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_hosts: HashSet<String> = HashSet::new();

    seen_ids.insert(local.id.clone());
    out.push(local);

    for entry in herdr {
        if entry.id.is_empty() || !seen_ids.insert(entry.id.clone()) {
            continue;
        }
        if let Some(h) = &entry.host {
            seen_hosts.insert(h.clone());
        }
        out.push(entry);
    }

    for entry in ssh {
        if entry.id.is_empty() || seen_ids.contains(&entry.id) {
            continue;
        }
        // Avoid duplicating a host already discovered via Herdr under the same SSH target.
        if let Some(h) = &entry.host
            && seen_hosts.contains(h)
        {
            continue;
        }
        seen_ids.insert(entry.id.clone());
        if let Some(h) = &entry.host {
            seen_hosts.insert(h.clone());
        }
        out.push(entry);
    }

    for cfg in config_servers {
        let id = cfg.id.trim();
        if id.is_empty() {
            continue;
        }
        if let Some(existing) = out.iter_mut().find(|s| s.id == id) {
            if let Some(label) = cfg.label.as_deref().filter(|s| !s.is_empty()) {
                existing.label = label.to_string();
            }
            if let Some(host) = cfg.host.as_deref().filter(|s| !s.is_empty())
                && existing.source != ServerSource::Local
            {
                existing.host = Some(host.to_string());
            }
            if let Some(root) = cfg.root.as_deref().filter(|s| !s.is_empty()) {
                existing.root = root.to_string();
            }
        } else {
            let label = cfg
                .label
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_string();
            let host = cfg
                .host
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_string();
            let root = cfg
                .root
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("~")
                .to_string();
            seen_ids.insert(id.to_string());
            out.push(ServerEntry {
                id: id.to_string(),
                label,
                host: Some(host),
                root,
                source: ServerSource::Config,
                status: ServerStatus::Idle,
                disk_summary: None,
                dq_available: false,
                containers: Vec::new(),
                containers_expanded: default_containers_expanded(id),
            });
        }
    }

    out
}

fn find_herdr_bin() -> Option<PathBuf> {
    if let Some(home) = home_dir() {
        let local_bin = home.join(".local/bin/herdr-core");
        if local_bin.is_file() {
            return Some(local_bin);
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join("herdr-core");
        if cand.is_file() {
            return Some(cand);
        }
        #[cfg(windows)]
        {
            let exe = dir.join("herdr-core.exe");
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

fn run_herdr_machines() -> Vec<ServerEntry> {
    let Some(bin) = find_herdr_bin() else {
        return Vec::new();
    };
    for args in [&["machine", "ls", "--json"][..], &["machine", "ls"][..]] {
        let Ok(out) = Command::new(&bin)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        else {
            continue;
        };
        if out.status.success()
            && let Ok(text) = String::from_utf8(out.stdout)
        {
            let parsed = parse_herdr_machines(&text);
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }
    Vec::new()
}

fn load_ssh_config_file() -> Vec<ServerEntry> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    let ssh_dir = home.join(".ssh");
    let config_path = ssh_dir.join("config");
    let Ok(content) = std::fs::read_to_string(&config_path) else {
        return Vec::new();
    };
    let mut visited = HashSet::new();
    if let Ok(canon) = std::fs::canonicalize(&config_path) {
        visited.insert(canon);
    }
    parse_ssh_config_in_dir(&content, Some(&ssh_dir), &mut visited, 0)
}

#[derive(Default)]
struct SshBlock {
    aliases: Vec<String>,
    hostname: Option<String>,
    user: Option<String>,
}

fn flush_ssh_block(block: &mut SshBlock, seen: &mut HashSet<String>, out: &mut Vec<ServerEntry>) {
    let aliases = std::mem::take(&mut block.aliases);
    let _hostname = block.hostname.take();
    let _user = block.user.take();
    for alias in aliases {
        if seen.insert(alias.clone()) {
            let containers_expanded = default_containers_expanded(&alias);
            out.push(ServerEntry {
                id: alias.clone(),
                label: alias.clone(),
                host: Some(alias),
                root: "~".into(),
                source: ServerSource::SshConfig,
                status: ServerStatus::Idle,
                disk_summary: None,
                dq_available: false,
                containers: Vec::new(),
                containers_expanded,
            });
        }
    }
}

/// Split an SSH config line into `(keyword, rest)` supporting whitespace or `=`.
fn split_ssh_directive(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    // Strip trailing comment if preceded by whitespace (best-effort).
    let cleaned = match trimmed.find(" #") {
        Some(idx) => trimmed[..idx].trim_end(),
        None => trimmed,
    };
    let sep = cleaned.find(|c: char| c.is_ascii_whitespace() || c == '=')?;
    let key = &cleaned[..sep];
    let rest = cleaned[sep..].trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '=');
    if key.is_empty() || rest.is_empty() {
        None
    } else {
        Some((key, rest))
    }
}

fn expand_include_pattern(pattern: &str, base_dir: Option<&Path>) -> Vec<PathBuf> {
    let raw = expand_tilde(pattern.trim_matches('"'));
    let full = if raw.is_absolute() {
        raw
    } else if let Some(base) = base_dir {
        base.join(raw)
    } else {
        raw
    };

    let full_str = full.to_string_lossy();
    if !full_str.contains('*') && !full_str.contains('?') {
        return if full.is_file() { vec![full] } else { Vec::new() };
    }

    // Simple single-directory wildcard expansion (e.g. `~/.ssh/config.d/*` or `*.conf`).
    let Some(parent) = full.parent() else {
        return Vec::new();
    };
    let Some(file_pat) = full.file_name().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut matched: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| glob_match(file_pat, n))
        })
        .collect();
    matched.sort();
    matched
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn parse_ssh_config_in_dir(
    content: &str,
    base_dir: Option<&Path>,
    visited: &mut HashSet<PathBuf>,
    depth: usize,
) -> Vec<ServerEntry> {
    if depth > 8 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut current = SshBlock::default();

    for line in content.lines() {
        let Some((key, rest)) = split_ssh_directive(line) else {
            continue;
        };
        if key.eq_ignore_ascii_case("include") {
            flush_ssh_block(&mut current, &mut seen, &mut out);
            for pat in rest.split_whitespace() {
                for inc_path in expand_include_pattern(pat, base_dir) {
                    let canon = std::fs::canonicalize(&inc_path).unwrap_or_else(|_| inc_path.clone());
                    if !visited.insert(canon) {
                        continue;
                    }
                    if let Ok(inc_text) = std::fs::read_to_string(&inc_path) {
                        let sub = parse_ssh_config_in_dir(
                            &inc_text,
                            inc_path.parent().or(base_dir),
                            visited,
                            depth + 1,
                        );
                        for entry in sub {
                            if seen.insert(entry.id.clone()) {
                                out.push(entry);
                            }
                        }
                    }
                }
            }
        } else if key.eq_ignore_ascii_case("host") {
            flush_ssh_block(&mut current, &mut seen, &mut out);
            for token in rest.split_whitespace() {
                let tok = token.trim_matches('"');
                if tok.is_empty()
                    || tok.starts_with('!')
                    || tok.contains('*')
                    || tok.contains('?')
                {
                    continue;
                }
                current.aliases.push(tok.to_string());
            }
        } else if key.eq_ignore_ascii_case("match") {
            flush_ssh_block(&mut current, &mut seen, &mut out);
        } else if key.eq_ignore_ascii_case("hostname") {
            if current.hostname.is_none()
                && let Some(val) = rest.split_whitespace().next()
            {
                current.hostname = Some(val.trim_matches('"').to_string());
            }
        } else if key.eq_ignore_ascii_case("user")
            && current.user.is_none()
            && let Some(val) = rest.split_whitespace().next()
        {
            current.user = Some(val.trim_matches('"').to_string());
        }
    }

    flush_ssh_block(&mut current, &mut seen, &mut out);
    out
}

/// Parse OpenSSH client config text (`~/.ssh/config`) into `ServerEntry` rows
/// (`source = ServerSource::SshConfig`, `status = ServerStatus::Idle`, `root = "~"`).
/// Handles multiple aliases on one `Host` line, ignores wildcards (`*`, `?`) and
/// negated patterns (`!foo`), respects comments (`#`), and expands `Include` files.
pub fn parse_ssh_config(content: &str) -> Vec<ServerEntry> {
    let base_dir = home_dir().map(|h| h.join(".ssh"));
    let mut visited = HashSet::new();
    parse_ssh_config_in_dir(content, base_dir.as_deref(), &mut visited, 0)
}

#[derive(Deserialize)]
struct HerdrEnvelope {
    #[serde(default)]
    machines: Vec<HerdrMachine>,
}

#[derive(Deserialize)]
struct HerdrMachine {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    root: Option<String>,
    #[serde(default, alias = "diskSummary")]
    disk_summary: Option<String>,
}

fn machine_to_entry(m: HerdrMachine) -> Option<ServerEntry> {
    let id = m
        .name
        .as_deref()
        .or(m.id.as_deref())
        .or(m.target.as_deref())
        .or(m.host.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let label = m
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_string();
    let host = m
        .target
        .as_deref()
        .or(m.host.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_string();
    let root = m
        .root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("~")
        .to_string();
    let containers_expanded = default_containers_expanded(&id);
    Some(ServerEntry {
        id,
        label,
        host: Some(host),
        root,
        source: ServerSource::Herdr,
        status: ServerStatus::Idle,
        disk_summary: m.disk_summary.filter(|s| !s.trim().is_empty()),
        dq_available: false,
        containers: Vec::new(),
        containers_expanded,
    })
}

fn is_status_word(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "connected" | "disconnected" | "online" | "offline" | "running" | "stopped" | "idle" | "error" | "ok" | "down" | "up"
    )
}

/// Parse stdout of `herdr-core machine ls` into `ServerEntry` rows
/// (`source = ServerSource::Herdr`).
///
/// Live JSON format from `herdr-core machine ls`:
/// `{"machines":[{"name":"basement","target":"basement","host":"sidthekid","state":"connected",...}]}`
/// (also gracefully handles plain-text/tabular fallback or empty/malformed output).
pub fn parse_herdr_machines(output: &str) -> Vec<ServerEntry> {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    // 1. JSON envelope `{"machines":[...]}` or raw array `[...]`.
    if trimmed.starts_with('{') {
        if let Ok(env) = serde_json::from_str::<HerdrEnvelope>(trimmed) {
            let mut seen = HashSet::new();
            return env
                .machines
                .into_iter()
                .filter_map(machine_to_entry)
                .filter(|e| seen.insert(e.id.clone()))
                .collect();
        }
        return Vec::new();
    }
    if trimmed.starts_with('[') {
        if let Ok(list) = serde_json::from_str::<Vec<HerdrMachine>>(trimmed) {
            let mut seen = HashSet::new();
            return list
                .into_iter()
                .filter_map(machine_to_entry)
                .filter(|e| seen.insert(e.id.clone()))
                .collect();
        }
        return Vec::new();
    }

    // 2. Plain-text / tabular fallback.
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw_line in trimmed.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with('-')
            || line.starts_with('=')
            || line.to_ascii_lowercase().starts_with("no machines")
        {
            continue;
        }
        let cols: Vec<&str> = line.split_whitespace().collect();
        let Some(&first) = cols.first() else {
            continue;
        };
        let first_low = first.to_ascii_lowercase();
        if matches!(first_low.as_str(), "name" | "machine" | "id" | "host" | "target") {
            continue;
        }
        let host = cols
            .get(1)
            .copied()
            .filter(|c| !is_status_word(c) && !c.starts_with('('))
            .unwrap_or(first);
        if seen.insert(first.to_string()) {
            out.push(ServerEntry {
                id: first.to_string(),
                label: first.to_string(),
                host: Some(host.to_string()),
                root: "~".into(),
                source: ServerSource::Herdr,
                status: ServerStatus::Idle,
                disk_summary: None,
                dq_available: false,
                containers: Vec::new(),
                containers_expanded: default_containers_expanded(first),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_config_skips_wildcards_negations_and_comments() {
        let cfg = r#"
# Top comment
Host *
    ServerAliveInterval 60

Host pv1 pv2 !pv2-bad *.internal web?
    HostName 10.0.0.10
    User admin

Host = prod-box # inline comment
    HostName=prod.example.com
    User=deploy

Match host *.corp
    User corpuser
"#;
        let entries = parse_ssh_config(cfg);
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["pv1", "pv2", "prod-box"]);
        assert!(entries.iter().all(|e| e.source == ServerSource::SshConfig));
        assert!(entries.iter().all(|e| e.status == ServerStatus::Idle));
        assert!(entries.iter().all(|e| e.root == "~"));
    }

    #[test]
    fn herdr_json_and_text_parsing() {
        let json = r#"{"machines":[{"name":"basement","target":"basement","host":"sidthekid","state":"connected"}]}"#;
        let entries = parse_herdr_machines(json);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "basement");
        assert_eq!(entries[0].host.as_deref(), Some("basement"));
        assert_eq!(entries[0].source, ServerSource::Herdr);

        let text = "NAME       TARGET     STATE\n---------- ---------- ---------\nalpha      alpha-ssh  connected\nbeta       connected\n";
        let t_entries = parse_herdr_machines(text);
        assert_eq!(t_entries.len(), 2);
        assert_eq!(t_entries[0].id, "alpha");
        assert_eq!(t_entries[0].host.as_deref(), Some("alpha-ssh"));
        assert_eq!(t_entries[1].id, "beta");
        assert_eq!(t_entries[1].host.as_deref(), Some("beta"));
    }

    #[test]
    fn merge_dedups_and_applies_config_overrides() {
        let local = ServerEntry {
            id: "local".into(),
            label: "local".into(),
            host: None,
            root: "/tmp".into(),
            source: ServerSource::Local,
            status: ServerStatus::Local,
            disk_summary: None,
            dq_available: true,
            containers: Vec::new(),
            containers_expanded: false,
        };
        let herdr = parse_herdr_machines(
            r#"{"machines":[{"name":"basement","target":"basement","host":"sidthekid"}]}"#,
        );
        let ssh = parse_ssh_config("Host basement\n  HostName 10.0.0.5\nHost devbox\n  HostName 10.0.0.6\n");
        let overrides = vec![
            ServerConfigEntry {
                id: "devbox".into(),
                label: Some("Dev Box".into()),
                host: None,
                root: Some("/srv/code".into()),
            },
            ServerConfigEntry {
                id: "custom".into(),
                label: Some("Custom".into()),
                host: Some("custom.lan".into()),
                root: Some("/var/app".into()),
            },
        ];

        let merged = merge_servers(local, herdr, ssh, &overrides);
        let ids: Vec<&str> = merged.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["local", "basement", "devbox", "custom"]);
        // Herdr wins over SSH config for "basement".
        assert_eq!(merged[1].source, ServerSource::Herdr);
        // Config overrides label and root on "devbox" while preserving SshConfig source & host.
        assert_eq!(merged[2].label, "Dev Box");
        assert_eq!(merged[2].root, "/srv/code");
        assert_eq!(merged[2].host.as_deref(), Some("devbox"));
        // New config entry appended.
        assert_eq!(merged[3].source, ServerSource::Config);
        assert_eq!(merged[3].host.as_deref(), Some("custom.lan"));
    }
}
