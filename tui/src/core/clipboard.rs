//! System clipboard: pbcopy/pbpaste, wl-copy/wl-paste, xclip, xsel — plus OSC 52 so a
//! copy reaches the clipboard of the machine you are SSH'd from.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Mutex;

use base64::Engine as _;

const COPY_TOOLS: &[(&str, &[&str])] = &[
    ("pbcopy", &[]),
    ("wl-copy", &[]),
    ("xclip", &["-selection", "clipboard"]),
    ("xsel", &["--clipboard", "--input"]),
    // Not `clip`, which reads its stdin as the console code page and mangles non-ASCII.
    ("powershell", &["-NoProfile", "-Command", "$input | Set-Clipboard"]),
];

const PASTE_TOOLS: &[(&str, &[&str])] = &[
    ("pbpaste", &[]),
    ("wl-paste", &["--no-newline"]),
    ("xclip", &["-selection", "clipboard", "-o"]),
    ("xsel", &["--clipboard", "--output"]),
    ("powershell", &["-NoProfile", "-Command", "Get-Clipboard -Raw"]),
];

static MEMORY: Mutex<Option<String>> = Mutex::new(None);

fn detached() -> bool {
    matches!(std::env::var("DQ_TUI_CLIPBOARD").ok().as_deref(), Some("off" | "0"))
}

/// Copy via the first available tool. Err(reason) when none worked (caller still
/// emits OSC 52).
pub fn copy(text: &str) -> Result<(), String> {
    if detached() {
        if let Ok(mut guard) = MEMORY.lock() {
            *guard = Some(text.to_string());
        }
        return Ok(());
    }
    let mut last_err = String::from("no clipboard tool available (tried pbcopy, wl-copy, xclip, xsel, powershell)");
    for (bin, args) in COPY_TOOLS {
        let mut child = match Command::new(bin)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                last_err = format!("{bin}: {e}");
                continue;
            }
        };
        if let Some(mut stdin) = child.stdin.take()
            && let Err(e) = stdin.write_all(text.as_bytes())
        {
            last_err = format!("{bin}: {e}");
            let _ = child.wait();
            continue;
        }
        match child.wait_with_output() {
            Ok(out) if out.status.success() => return Ok(()),
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                last_err = if err.is_empty() {
                    format!("{bin} exited with {}", out.status)
                } else {
                    format!("{bin}: {err}")
                };
            }
            Err(e) => last_err = format!("{bin}: {e}"),
        }
    }
    Err(last_err)
}

/// Paste via the first available tool.
pub fn paste() -> Option<String> {
    if detached() {
        return MEMORY.lock().ok().and_then(|g| g.clone());
    }
    for (bin, args) in PASTE_TOOLS {
        let out = match Command::new(bin)
            .args(*args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        {
            Ok(o) => o,
            Err(_) => continue,
        };
        if out.status.success()
            && let Ok(text) = String::from_utf8(out.stdout)
        {
            return Some(text);
        }
    }
    None
}

fn osc52_with_tmux(text: &str, in_tmux: bool) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    if in_tmux {
        // tmux DCS passthrough: ESC P tmux; <payload with ESC doubled> ESC \
        format!("\x1bPtmux;\x1b\x1b]52;c;{encoded}\x07\x1b\\")
    } else {
        format!("\x1b]52;c;{encoded}\x07")
    }
}

/// `ESC ] 52 ; c ; <base64> BEL` (wrapped for tmux when `$TMUX` is set).
pub fn osc52(text: &str) -> String {
    let in_tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
    osc52_with_tmux(text, in_tmux)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc52_plain_and_tmux() {
        let plain = osc52_with_tmux("hello", false);
        assert_eq!(plain, "\x1b]52;c;aGVsbG8=\x07");

        let tmux = osc52_with_tmux("hello", true);
        assert_eq!(tmux, "\x1bPtmux;\x1b\x1b]52;c;aGVsbG8=\x07\x1b\\");

        let utf8 = osc52_with_tmux("héllo 🎉", false);
        let b64 = utf8.strip_prefix("\x1b]52;c;").unwrap().strip_suffix('\x07').unwrap();
        let decoded = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        assert_eq!(String::from_utf8(decoded).unwrap(), "héllo 🎉");
    }

    #[test]
    fn osc52_public_matches_env() {
        let seq = osc52("abc");
        assert!(seq.contains("YWJj"));
        assert!(seq.contains("]52;c;"));
    }
}
