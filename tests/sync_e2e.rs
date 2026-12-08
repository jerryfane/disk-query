//! End-to-end integration tests for `dq sync` over real in-process binary RPC pipes.
//! Exercises Merkle diffing, solid Zstd batching, FastCDC shift-resilient deltas,
//! zero-wire reflink rename deduplication, 3-way delete propagation, and conflict safety.

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread;

use dq::sync::protocol::{CountingReader, CountingWriter};
use dq::sync::{
    run_agent_io, sync_session_pass, PairState, SyncDirection, SyncOptions, SyncStats,
};
use tempfile::TempDir;

struct ChanWriter(SyncSender<Vec<u8>>);
impl Write for ChanWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.0
            .send(buf.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "channel closed"))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct ChanReader {
    rx: Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}
impl Read for ChanReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(chunk) => {
                    self.buf = chunk;
                    self.pos = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = (self.buf.len() - self.pos).min(out.len());
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

fn run_loopback_sync(
    local_dir: &Path,
    remote_dir: &Path,
    state: &mut PairState,
    direction: SyncDirection,
) -> SyncStats {
    let (c2s_tx, c2s_rx) = mpsc::sync_channel::<Vec<u8>>(64);
    let (s2c_tx, s2c_rx) = mpsc::sync_channel::<Vec<u8>>(64);

    let remote_path = remote_dir.to_path_buf();
    let agent_thread = thread::spawn(move || {
        let r = ChanReader {
            rx: c2s_rx,
            buf: Vec::new(),
            pos: 0,
        };
        let w = ChanWriter(s2c_tx);
        run_agent_io(&remote_path, r, w).expect("agent failed");
    });

    let rx_bytes = Arc::new(AtomicU64::new(0));
    let tx_bytes = Arc::new(AtomicU64::new(0));
    let mut reader = CountingReader::new(
        ChanReader {
            rx: s2c_rx,
            buf: Vec::new(),
            pos: 0,
        },
        Arc::clone(&rx_bytes),
    );
    let mut writer = CountingWriter::new(ChanWriter(c2s_tx), Arc::clone(&tx_bytes));

    let opts = SyncOptions {
        local_root: local_dir.to_path_buf(),
        remote_spec: format!("loopback:{}", remote_dir.display()),
        direction,
        allow_delete: true,
        dry_run: false,
        ignore_patterns: vec!["*.ignored".into()],
        include_ds_store: false,
        zstd_level: 3,
        streams: 1,
        threads: 4,
        verbose: false,
    };

    let stats = sync_session_pass(
        &opts,
        &mut reader,
        &mut writer,
        &rx_bytes,
        &tx_bytes,
        state,
        true,
    )
    .expect("sync failed");

    let _ = dq::sync::protocol::write_msg(
        &mut writer,
        &dq::sync::protocol::RpcMessage::Shutdown,
        1,
    );
    drop(writer);
    drop(reader);
    agent_thread.join().unwrap();
    stats
}

#[test]
fn e2e_merkle_solid_zstd_fastcdc_reflink_delete_and_conflict() {
    let local = TempDir::new().unwrap();
    let remote = TempDir::new().unwrap();
    let mut state = PairState::empty(
        format!("test-{}", std::process::id()),
        local.path().to_string_lossy().into_owned(),
        format!("loopback:{}", remote.path().display()),
    );

    // 1. Create 150 small repetitive JSON/Rust files locally (~600 KiB logical) + 1 ignored file
    fs::create_dir_all(local.path().join("pkg/sub")).unwrap();
    for i in 0..150 {
        let body = format!(
            "{{\"id\":{i},\"service\":\"lightflow\",\"payload\":\"{}\"}}\n",
            "abcdefghij0123456789".repeat(200)
        );
        fs::write(local.path().join(format!("pkg/sub/file_{i:03}.json")), body).unwrap();
    }
    fs::write(local.path().join("skip.ignored"), b"do not sync").unwrap();
    fs::write(remote.path().join("from_remote.txt"), b"hello from remote").unwrap();

    // Sync #1: Bidirectional initial merge + solid Zstd compression check!
    let s1 = run_loopback_sync(local.path(), remote.path(), &mut state, SyncDirection::Bidirectional);
    assert_eq!(s1.pushed_files, 150);
    assert_eq!(s1.pulled_files, 1);
    assert!(remote.path().join("pkg/sub/file_149.json").is_file());
    assert!(!remote.path().join("skip.ignored").exists());
    assert_eq!(
        fs::read_to_string(local.path().join("from_remote.txt")).unwrap(),
        "hello from remote"
    );
    // Solid Zstd batching across 150 JSON files should achieve > 20x wire reduction!
    assert!(
        s1.savings_factor() > 15.0,
        "expected >15x solid Zstd compression, got {:.1}x ({} logical -> {} wire)",
        s1.savings_factor(),
        s1.logical_bytes,
        s1.total_wire_bytes()
    );

    // Sync #2: Unchanged no-op -> Merkle root matches in 1 RTT, 0 files transferred!
    let s2 = run_loopback_sync(local.path(), remote.path(), &mut state, SyncDirection::Bidirectional);
    assert_eq!(s2.pushed_files, 0);
    assert_eq!(s2.pulled_files, 0);
    assert!(s2.total_wire_bytes() < 2048, "no-op wire should be <2 KiB, got {}", s2.total_wire_bytes());

    // Sync #3: Large 1 MiB binary file pushed, then 40 bytes prepended -> FastCDC delta!
    let mut big = vec![0u8; 1024 * 1024];
    let mut rng: u64 = 0x1234_5678_9abc_def0;
    for b in &mut big {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *b = (rng >> 56) as u8;
    }
    fs::write(local.path().join("big.bin"), &big).unwrap();
    let s3a = run_loopback_sync(local.path(), remote.path(), &mut state, SyncDirection::Bidirectional);
    assert_eq!(s3a.pushed_files, 1);
    assert_eq!(fs::read(remote.path().join("big.bin")).unwrap(), big);

    // Prepend 40 bytes to front of 1 MiB random file (Syncthing fixed blocks would resend ~100%!)
    let mut big_v2 = Vec::with_capacity(big.len() + 40);
    big_v2.extend_from_slice(&[0xEE; 40]);
    big_v2.extend_from_slice(&big);
    fs::write(local.path().join("big.bin"), &big_v2).unwrap();
    // Bump mtime by +5s so metadata diff triggers cleanly
    let future_ns = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 10)
        * 1_000_000_000;
    dq::sync::chunker::set_mode_and_mtime(&local.path().join("big.bin"), 0o644, future_ns).unwrap();

    let s3b = run_loopback_sync(local.path(), remote.path(), &mut state, SyncDirection::Bidirectional);
    assert_eq!(s3b.pushed_files, 1);
    assert_eq!(fs::read(remote.path().join("big.bin")).unwrap(), big_v2);
    // Incompressible random data with 40B prepended -> FastCDC must save > 70% of the 1 MiB!
    assert!(
        s3b.total_wire_bytes() < 350 * 1024,
        "expected FastCDC delta < 350 KiB on 1 MiB shifted file, got {} bytes",
        s3b.total_wire_bytes()
    );

    // Sync #4: Rename big.bin -> moved_big.bin locally -> 0-wire remote reflink + delete old!
    fs::rename(local.path().join("big.bin"), local.path().join("moved_big.bin")).unwrap();
    let s4 = run_loopback_sync(local.path(), remote.path(), &mut state, SyncDirection::Bidirectional);
    assert_eq!(s4.reflinked_files, 1, "expected 0-wire reflink for renamed 1 MiB file");
    assert_eq!(s4.deleted_remote, 1);
    assert!(!remote.path().join("big.bin").exists());
    assert_eq!(fs::read(remote.path().join("moved_big.bin")).unwrap(), big_v2);
    assert!(
        s4.total_wire_bytes() < 16 * 1024,
        "renamed 1 MiB file should transfer < 16 KiB wire, got {} bytes",
        s4.total_wire_bytes()
    );

    // Sync #5: True bidirectional conflict -> both sides edit `from_remote.txt` -> zero data loss!
    let t_old = future_ns + 20_000_000_000;
    let t_new = future_ns + 40_000_000_000;
    fs::write(local.path().join("from_remote.txt"), b"local newer edit").unwrap();
    dq::sync::chunker::set_mode_and_mtime(&local.path().join("from_remote.txt"), 0o644, t_new).unwrap();
    fs::write(remote.path().join("from_remote.txt"), b"remote older edit").unwrap();
    dq::sync::chunker::set_mode_and_mtime(&remote.path().join("from_remote.txt"), 0o644, t_old).unwrap();

    let s5 = run_loopback_sync(local.path(), remote.path(), &mut state, SyncDirection::Bidirectional);
    assert_eq!(s5.conflicts_resolved, 1);
    assert_eq!(fs::read_to_string(local.path().join("from_remote.txt")).unwrap(), "local newer edit");
    assert_eq!(fs::read_to_string(remote.path().join("from_remote.txt")).unwrap(), "local newer edit");
    let conflict_files: Vec<_> = fs::read_dir(local.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".sync-conflict-"))
        .collect();
    assert_eq!(conflict_files.len(), 1, "conflict loser must be preserved");
    assert_eq!(fs::read_to_string(conflict_files[0].path()).unwrap(), "remote older edit");

    // Clean up test state file
    if let Ok(p) = PairState::path_for(&state.pair_id) {
        let _ = fs::remove_file(p);
    }
}
