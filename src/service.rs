use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::store::{cache_dir, plan_disk_scan, ScanPlan};

#[cfg(target_os = "macos")]
const LAUNCHD_LABEL: &str = "io.revofusion.dq";

#[cfg(target_os = "linux")]
const SYSTEMD_UNIT: &str = "dq-watch.service";

#[cfg(target_os = "macos")]
fn launchd_plist_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME environment variable not set")?;
    Ok(PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist")))
}

#[cfg(target_os = "linux")]
fn systemd_unit_path() -> Result<(PathBuf, bool), String> {
    let is_root = unsafe { libc::geteuid() == 0 };
    if is_root {
        Ok((PathBuf::from("/etc/systemd/system").join(SYSTEMD_UNIT), false))
    } else {
        let home = std::env::var_os("HOME").ok_or("HOME environment variable not set")?;
        Ok((
            PathBuf::from(home)
                .join(".config/systemd/user")
                .join(SYSTEMD_UNIT),
            true,
        ))
    }
}

#[cfg(target_os = "macos")]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Install and start a persistent background `dq watch` service (macOS `launchd` LaunchAgent or
/// Linux `systemd` service) so the index stays continuously live without manual scans.
pub fn install_service(
    root: &Path,
    explicit_index: Option<&Path>,
    interval_secs: u64,
    zfs_dataset: Option<&str>,
) -> Result<String, String> {
    let canonical_root = root
        .canonicalize()
        .map_err(|e| format!("cannot resolve {}: {e}", root.display()))?;
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate dq binary: {e}"))?;

    let index_path = match explicit_index {
        Some(p) => p.to_path_buf(),
        None => match plan_disk_scan(&canonical_root) {
            ScanPlan::ReplaceSameRoot { index_path } => index_path,
            ScanPlan::SpliceSubtree { existing_index, .. } => existing_index,
            ScanPlan::SubsumeChildren { new_index_path, .. } => new_index_path,
            ScanPlan::NewRoot { index_path } => index_path,
        },
    };

    let log_dir = cache_dir();
    fs::create_dir_all(&log_dir).map_err(|e| format!("create {}: {e}", log_dir.display()))?;
    #[cfg(target_os = "macos")]
    let log_path = log_dir.join("watch.log");

    #[cfg(target_os = "macos")]
    {
        let _ = zfs_dataset;
        let plist_path = launchd_plist_path()?;
        if let Some(parent) = plist_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create LaunchAgents dir: {e}"))?;
        }
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>-i</string>
    <string>{idx}</string>
    <string>watch</string>
    <string>{root}</string>
    <string>--interval</string>
    <string>{interval}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ProcessType</key>
  <string>Background</string>
  <key>LowPriorityIO</key>
  <true/>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
            label = LAUNCHD_LABEL,
            exe = xml_escape(&exe.display().to_string()),
            idx = xml_escape(&index_path.display().to_string()),
            root = xml_escape(&canonical_root.display().to_string()),
            interval = interval_secs.max(5),
            log = xml_escape(&log_path.display().to_string()),
        );

        fs::write(&plist_path, plist).map_err(|e| format!("write {}: {e}", plist_path.display()))?;
        let uid = unsafe { libc::getuid() };
        let domain = format!("gui/{uid}");
        let service_target = format!("{domain}/{LAUNCHD_LABEL}");
        let _ = Command::new("launchctl")
            .args(["bootout", &service_target])
            .output();
        let out = Command::new("launchctl")
            .args(["bootstrap", &domain, &plist_path.display().to_string()])
            .output()
            .map_err(|e| format!("launchctl bootstrap failed: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("launchctl bootstrap failed: {}", err.trim()));
        }
        Ok(format!(
            "Installed and started macOS LaunchAgent ({LAUNCHD_LABEL})\n  Plist: {}\n  Root:  {}\n  Index: {}\n  Log:   {}",
            plist_path.display(),
            canonical_root.display(),
            index_path.display(),
            log_path.display(),
        ))
    }

    #[cfg(target_os = "linux")]
    {
        let (unit_path, is_user) = systemd_unit_path()?;
        if let Some(parent) = unit_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let mut exec = format!(
            "\"{}\" -i \"{}\" watch \"{}\" --interval {}",
            exe.display(),
            index_path.display(),
            canonical_root.display(),
            interval_secs.max(5)
        );
        if let Some(ds) = zfs_dataset {
            exec.push_str(&format!(" --zfs-dataset \"{ds}\""));
        }
        let target_section = if is_user {
            "default.target"
        } else {
            "multi-user.target"
        };
        let unit = format!(
            "[Unit]\nDescription=Disk Query (dq) live index watcher\nAfter=local-fs.target\n\n[Service]\nType=simple\nExecStart={exec}\nRestart=on-failure\nRestartSec=5\nNice=10\nIOSchedulingClass=idle\n\n[Install]\nWantedBy={target_section}\n"
        );
        fs::write(&unit_path, unit).map_err(|e| format!("write {}: {e}", unit_path.display()))?;

        let mut base_args: Vec<&str> = Vec::new();
        if is_user {
            base_args.push("--user");
        }
        let _ = Command::new("systemctl")
            .args(&base_args)
            .arg("daemon-reload")
            .output();
        let out = Command::new("systemctl")
            .args(&base_args)
            .args(["enable", "--now", SYSTEMD_UNIT])
            .output()
            .map_err(|e| format!("systemctl enable --now failed: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("systemctl enable --now failed: {}", err.trim()));
        }
        let scope = if is_user { "systemd --user" } else { "systemd (system)" };
        Ok(format!(
            "Installed and started {scope} service ({SYSTEMD_UNIT})\n  Unit:  {}\n  Root:  {}\n  Index: {}",
            unit_path.display(),
            canonical_root.display(),
            index_path.display(),
        ))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (canonical_root, exe, index_path, interval_secs, zfs_dataset, log_path);
        Err("dq service is only supported on macOS (launchd) and Linux (systemd)".into())
    }
}

/// Stop and uninstall the background `dq watch` service.
pub fn uninstall_service() -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        let plist_path = launchd_plist_path()?;
        let uid = unsafe { libc::getuid() };
        let service_target = format!("gui/{uid}/{LAUNCHD_LABEL}");
        let _ = Command::new("launchctl")
            .args(["bootout", &service_target])
            .output();
        if plist_path.exists() {
            fs::remove_file(&plist_path)
                .map_err(|e| format!("remove {}: {e}", plist_path.display()))?;
            Ok(format!("Stopped and removed LaunchAgent {}", plist_path.display()))
        } else {
            Ok("dq LaunchAgent is not installed.".into())
        }
    }

    #[cfg(target_os = "linux")]
    {
        let (unit_path, is_user) = systemd_unit_path()?;
        let mut base_args: Vec<&str> = Vec::new();
        if is_user {
            base_args.push("--user");
        }
        let _ = Command::new("systemctl")
            .args(&base_args)
            .args(["disable", "--now", SYSTEMD_UNIT])
            .output();
        if unit_path.exists() {
            fs::remove_file(&unit_path)
                .map_err(|e| format!("remove {}: {e}", unit_path.display()))?;
            let _ = Command::new("systemctl")
                .args(&base_args)
                .arg("daemon-reload")
                .output();
            Ok(format!("Stopped and removed systemd unit {}", unit_path.display()))
        } else {
            Ok("dq systemd service is not installed.".into())
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Err("dq service is only supported on macOS and Linux".into())
    }
}

/// Check installation and runtime status of the background `dq watch` service.
pub fn service_status() -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        let plist_path = launchd_plist_path()?;
        if !plist_path.exists() {
            return Ok("Service: not installed (run `dq service install ~` to keep your index live)".into());
        }
        let uid = unsafe { libc::getuid() };
        let service_target = format!("gui/{uid}/{LAUNCHD_LABEL}");
        let out = Command::new("launchctl")
            .args(["print", &service_target])
            .output();
        let state = match out {
            Ok(o) if o.status.success() => {
                let txt = String::from_utf8_lossy(&o.stdout);
                let pid = txt
                    .lines()
                    .find(|l| l.trim_start().starts_with("pid ="))
                    .map(|l| l.trim().to_string())
                    .unwrap_or_else(|| "loaded".into());
                format!("running ({pid})")
            }
            _ => "installed (not running)".into(),
        };
        let log_path = cache_dir().join("watch.log");
        let tail = fs::read_to_string(&log_path)
            .ok()
            .map(|s| {
                s.lines()
                    .rev()
                    .take(3)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join("\n  ")
            })
            .unwrap_or_default();
        if tail.is_empty() {
            Ok(format!(
                "Service: {LAUNCHD_LABEL} — {state}\n  Plist: {}",
                plist_path.display()
            ))
        } else {
            Ok(format!(
                "Service: {LAUNCHD_LABEL} — {state}\n  Plist: {}\n  Recent log:\n  {tail}",
                plist_path.display()
            ))
        }
    }

    #[cfg(target_os = "linux")]
    {
        let (unit_path, is_user) = systemd_unit_path()?;
        if !unit_path.exists() {
            return Ok("Service: not installed (run `dq service install /` to keep your index live)".into());
        }
        let mut base_args: Vec<&str> = Vec::new();
        if is_user {
            base_args.push("--user");
        }
        let out = Command::new("systemctl")
            .args(&base_args)
            .args(["is-active", SYSTEMD_UNIT])
            .output();
        let state = match out {
            Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
            Err(_) => "unknown".into(),
        };
        Ok(format!(
            "Service: {SYSTEMD_UNIT} — {state}\n  Unit:  {}",
            unit_path.display()
        ))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Err("dq service is only supported on macOS and Linux".into())
    }
}
