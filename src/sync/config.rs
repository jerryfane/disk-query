//! Named sync-pair configuration (`~/.config/dq/sync.json`) and background
//! launchd (macOS) / systemd --user (Linux) daemon service management.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::platform::{canonicalize_clean, home_dir};
use crate::sync::engine::{parse_remote_spec, run_sync_watch, SyncOptions};
use crate::sync::state::SyncDirection;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPairConfig {
    pub name: String,
    pub local: String,
    pub remote: String,
    #[serde(default = "default_true")]
    pub delete: bool,
    #[serde(default)]
    pub ignore: Vec<String>,
    #[serde(default)]
    pub include_ds_store: bool,
    #[serde(default = "default_zstd")]
    pub zstd_level: i32,
}

fn default_true() -> bool {
    true
}

fn default_zstd() -> i32 {
    3
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncConfigFile {
    #[serde(default)]
    pub pairs: Vec<SyncPairConfig>,
}

impl SyncConfigFile {
    pub fn config_path() -> io::Result<PathBuf> {
        let home = home_dir()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "home directory not found"))?;
        Ok(home.join(".config").join("dq").join("sync.json"))
    }

    pub fn load() -> io::Result<Self> {
        let p = Self::config_path()?;
        if !p.exists() {
            return Ok(Self::default());
        }
        let s = fs::read_to_string(&p)?;
        serde_json::from_str(&s).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    pub fn save(&self) -> io::Result<()> {
        let p = Self::config_path()?;
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        let s = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(&p, s)
    }

    pub fn upsert(&mut self, pair: SyncPairConfig) {
        if let Some(existing) = self.pairs.iter_mut().find(|p| p.name == pair.name) {
            *existing = pair;
        } else {
            self.pairs.push(pair);
        }
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.pairs.len();
        self.pairs.retain(|p| p.name != name);
        self.pairs.len() < before
    }
}

pub fn add_pair(
    name: String,
    local: &Path,
    remote: String,
    ignore: Vec<String>,
    zstd_level: i32,
) -> io::Result<SyncPairConfig> {
    parse_remote_spec(&remote)?;
    fs::create_dir_all(local)?;
    let canon = canonicalize_clean(local);
    let pair = SyncPairConfig {
        name,
        local: canon.to_string_lossy().into_owned(),
        remote,
        delete: true,
        ignore,
        include_ds_store: false,
        zstd_level,
    };
    let mut cfg = SyncConfigFile::load()?;
    cfg.upsert(pair.clone());
    cfg.save()?;
    Ok(pair)
}

/// Run live watchers concurrently for every configured sync pair (used by `dq sync daemon`).
pub fn run_multi_pair_daemon(stop: Arc<AtomicBool>) -> io::Result<()> {
    let cfg = SyncConfigFile::load()?;
    if cfg.pairs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no sync pairs configured; add one with `dq sync add <name> <local_dir> <host:remote_dir>`",
        ));
    }

    let mut handles = Vec::new();
    for pair in cfg.pairs {
        let stop_c = Arc::clone(&stop);
        let opts = SyncOptions {
            local_root: PathBuf::from(&pair.local),
            remote_spec: pair.remote.clone(),
            direction: SyncDirection::Bidirectional,
            allow_delete: pair.delete,
            dry_run: false,
            ignore_patterns: pair.ignore.clone(),
            include_ds_store: pair.include_ds_store,
            zstd_level: pair.zstd_level,
            verbose: true,
            ..Default::default()
        };
        handles.push(std::thread::spawn(move || {
            if let Err(e) = run_sync_watch(&opts, stop_c) {
                eprintln!("[dq sync] pair `{}` exited with error: {e}", pair.name);
            }
        }));
    }

    for h in handles {
        let _ = h.join();
    }
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════════
// Background Service Install / Uninstall / Status (macOS launchd / Linux systemd)
// ═══════════════════════════════════════════════════════════════════════════

const MACOS_SYNC_LABEL: &str = "io.revofusion.dq.sync";

pub fn install_sync_service() -> io::Result<String> {
    let exe = std::env::current_exe()?;
    let exe_str = exe.to_string_lossy().into_owned();
    let home = home_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "home directory not found"))?;

    #[cfg(target_os = "macos")]
    {
        let agents_dir = home.join("Library").join("LaunchAgents");
        fs::create_dir_all(&agents_dir)?;
        let log_dir = home.join("Library").join("Logs").join("dq");
        fs::create_dir_all(&log_dir)?;
        let plist_path = agents_dir.join(format!("{MACOS_SYNC_LABEL}.plist"));
        let log_path = log_dir.join("sync.log");
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{MACOS_SYNC_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe_str}</string>
        <string>sync</string>
        <string>daemon</string>
    </array>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:{}/.local/bin</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>{}</string>
    <key>StandardErrorPath</key>
    <string>{}</string>
</dict>
</plist>
"#,
            home.display(),
            log_path.display(),
            log_path.display()
        );
        fs::write(&plist_path, plist)?;
        let uid = unsafe { libc::getuid() };
        let domain = format!("gui/{uid}");
        let _ = Command::new("launchctl")
            .args(["bootout", &domain, &plist_path.to_string_lossy()])
            .output();
        let out = Command::new("launchctl")
            .args(["bootstrap", &domain, &plist_path.to_string_lossy()])
            .output()?;
        if !out.status.success() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("launchctl bootstrap failed: {}", String::from_utf8_lossy(&out.stderr)),
            ));
        }
        Ok(format!(
            "installed & started launchd agent {MACOS_SYNC_LABEL} (log: {})",
            log_path.display()
        ))
    }

    #[cfg(target_os = "linux")]
    {
        let unit_dir = home.join(".config").join("systemd").join("user");
        fs::create_dir_all(&unit_dir)?;
        let unit_path = unit_dir.join("dq-sync.service");
        let unit = format!(
            "[Unit]\nDescription=dq live bidirectional folder sync\nAfter=network-online.target\n\n\
             [Service]\nType=simple\nExecStart={exe_str} sync daemon\nRestart=always\nRestartSec=5\n\n\
             [Install]\nWantedBy=default.target\n"
        );
        fs::write(&unit_path, unit)?;
        let _ = Command::new("systemctl").args(["--user", "daemon-reload"]).status();
        let out = Command::new("systemctl")
            .args(["--user", "enable", "--now", "dq-sync.service"])
            .output()?;
        if !out.status.success() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("systemctl enable failed: {}", String::from_utf8_lossy(&out.stderr)),
            ));
        }
        Ok(format!("installed & started systemd user service {}", unit_path.display()))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (exe_str, home);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "background sync service install is supported on macOS and Linux (use `dq sync daemon` directly)",
        ))
    }
}

pub fn uninstall_sync_service() -> io::Result<String> {
    let home = home_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "home directory not found"))?;

    #[cfg(target_os = "macos")]
    {
        let plist_path = home
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{MACOS_SYNC_LABEL}.plist"));
        let uid = unsafe { libc::getuid() };
        let domain = format!("gui/{uid}");
        let _ = Command::new("launchctl")
            .args(["bootout", &domain, &plist_path.to_string_lossy()])
            .output();
        if plist_path.exists() {
            fs::remove_file(&plist_path)?;
        }
        Ok(format!("stopped & removed launchd agent {MACOS_SYNC_LABEL}"))
    }

    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", "dq-sync.service"])
            .output();
        let unit_path = home
            .join(".config")
            .join("systemd")
            .join("user")
            .join("dq-sync.service");
        if unit_path.exists() {
            fs::remove_file(&unit_path)?;
        }
        let _ = Command::new("systemctl").args(["--user", "daemon-reload"]).status();
        Ok("stopped & removed systemd user service dq-sync.service".to_string())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = home;
        Ok("nothing to uninstall on this platform".to_string())
    }
}

pub fn sync_service_status() -> io::Result<String> {
    #[cfg(target_os = "macos")]
    {
        let uid = unsafe { libc::getuid() };
        let target = format!("gui/{uid}/{MACOS_SYNC_LABEL}");
        let out = Command::new("launchctl").args(["print", &target]).output()?;
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            let state = txt
                .lines()
                .find(|l| l.contains("state ="))
                .map(|l| l.trim())
                .unwrap_or("loaded");
            let pid = txt
                .lines()
                .find(|l| l.contains("pid ="))
                .map(|l| l.trim())
                .unwrap_or("");
            Ok(format!("{MACOS_SYNC_LABEL}: {state} {pid}").trim().to_string())
        } else {
            Ok(format!("{MACOS_SYNC_LABEL}: not running"))
        }
    }

    #[cfg(target_os = "linux")]
    {
        let out = Command::new("systemctl")
            .args(["--user", "is-active", "dq-sync.service"])
            .output()?;
        Ok(format!(
            "dq-sync.service: {}",
            String::from_utf8_lossy(&out.stdout).trim()
        ))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Ok("service status not supported on this platform".to_string())
    }
}
