//! End-to-end CLI and live PTY verification for the `dq-tui` binary.

use std::process::Command;

use dq_tui::types::VERSION;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_dq-tui");

#[test]
fn cli_version_help_update_and_missing_path() {
    // --version and -v
    for flag in ["--version", "-v"] {
        let out = Command::new(BIN).arg(flag).output().expect("run dq-tui");
        assert!(out.status.success(), "{flag} failed: {:?}", out.status);
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{VERSION}\n"));
    }

    // --help and -h
    for flag in ["--help", "-h"] {
        let out = Command::new(BIN).arg(flag).output().expect("run dq-tui");
        assert!(out.status.success(), "{flag} failed: {:?}", out.status);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("dq-tui"), "help should mention dq-tui:\n{stdout}");
        assert!(stdout.contains("diffs"), "help should mention diffs:\n{stdout}");
    }

    // update
    let out = Command::new(BIN).arg("update").output().expect("run dq-tui update");
    assert!(out.status.success());
    assert!(!out.stdout.is_empty());

    // missing path -> exit 1 + exact stderr
    let missing = "/nonexistent-dq-tui-test-path-9f8e7d6c";
    let out = Command::new(BIN).arg(missing).output().expect("run dq-tui missing");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!("dq-tui: no such file or directory: {missing}\n")
    );
}

#[test]
#[cfg(unix)]
fn pty_launch_keys_and_clean_exit() {
    let proj = TempDir::new().unwrap();
    let xdg = TempDir::new().unwrap();
    std::fs::write(proj.path().join("hello.rs"), "fn main() {}\n").unwrap();

    // Drive `dq-tui` inside a real 120x36 PTY via Python's stdlib `pty` module.
    let script = r#"
import fcntl, os, pty, select, signal, struct, subprocess, sys, termios, time

bin_path, root_dir, xdg_dir = sys.argv[1], sys.argv[2], sys.argv[3]
master, slave = pty.openpty()
# Set 36 rows x 120 cols
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 120, 0, 0))

env = os.environ.copy()
env["TERM"] = "xterm-256color"
env["XDG_CONFIG_HOME"] = xdg_dir
env["DQ_TUI_NO_KITTY"] = "1"
env["DQ_TUI_CLIPBOARD"] = "off"

proc = subprocess.Popen(
    [bin_path, root_dir],
    stdin=slave,
    stdout=slave,
    stderr=slave,
    env=env,
    close_fds=True,
)
os.close(slave)

chunks = []
def drain(duration):
    end = time.time() + duration
    while time.time() < end:
        r, _, _ = select.select([master], [], [], 0.05)
        if r:
            try:
                data = os.read(master, 65536)
                if not data:
                    break
                chunks.append(data)
            except OSError:
                break
        if proc.poll() is not None:
            break

# Wait for initial render
drain(0.6)
# Ctrl+P (file picker) -> Esc
os.write(master, b"\x10")
drain(0.25)
os.write(master, b"\x1b")
drain(0.15)
# F1 (command palette) -> Esc
os.write(master, b"\x1bOP")
drain(0.25)
os.write(master, b"\x1b")
drain(0.15)
# Ctrl+K (key peek) -> Esc
os.write(master, b"\x0b")
drain(0.25)
os.write(master, b"\x1b")
drain(0.15)
# Ctrl+Q (quit)
os.write(master, b"\x11")
drain(1.5)

try:
    proc.wait(timeout=2)
except subprocess.TimeoutExpired:
    proc.terminate()
    try:
        proc.wait(timeout=2)
    except subprocess.TimeoutExpired:
        proc.kill()
    sys.stderr.write("dq-tui did not exit on Ctrl+Q\n")
    sys.exit(2)

os.close(master)
out = b"".join(chunks)
if proc.returncode != 0:
    sys.stderr.write(f"exit code {proc.returncode}, output tail: {out[-500:]!r}\n")
    sys.exit(3)

if b"\x1b[?1049h" not in out:
    sys.stderr.write("missing EnterAlternateScreen sequence\n")
    sys.exit(4)
if b"\x1b[?1049l" not in out:
    sys.stderr.write("missing LeaveAlternateScreen sequence on exit\n")
    sys.exit(5)
if b"hello.rs" not in out:
    sys.stderr.write("expected hello.rs in rendered PTY output\n")
    sys.exit(6)
if b"Commands" not in out:
    sys.stderr.write("expected Commands palette in rendered PTY output\n")
    sys.exit(7)
"#;

    let out = Command::new("python3")
        .args(["-c", script, BIN])
        .arg(proj.path())
        .arg(xdg.path())
        .output()
        .expect("spawn python3 pty driver");

    assert!(
        out.status.success(),
        "PTY test failed (status {:?}):\nstderr: {}\nstdout: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout),
    );
}
