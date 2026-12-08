//! `dq sync` — ultra-fast, low-bandwidth bidirectional folder sync replacement for Syncthing.
//!
//! Key advantages over Syncthing:
//! - **1-RTT BLAKE3 Merkle directory diff**: skips unchanged subtrees of 100k+ files in 32 bytes.
//! - **Solid-batched Zstd streaming**: packs small files into continuous Zstd frames (5–20× better
//!   compression than Syncthing's per-block LZ4, zero per-file RTTs).
//! - **FastCDC + BLAKE3 content-defined chunking**: byte-insertions don't invalidate large files.
//! - **0-wire-byte APFS `clonefile` / Linux `FICLONE` reflinks**: renames & duplicates transfer 0 bytes.
//! - **3-way baseline reconciliation**: detects edits, deletes, and conflicts without data loss.
//! - **Native OS FSEvents / inotify**: sub-second live bidirectional daemon over persistent SSH.

pub mod chunker;
pub mod config;
pub mod engine;
pub mod protocol;
pub mod state;
pub mod stream;
pub mod tree;

pub use config::{
    add_pair, install_sync_service, run_multi_pair_daemon, sync_service_status,
    uninstall_sync_service, SyncConfigFile, SyncPairConfig, SyncSupervisor,
};
pub use engine::{
    parse_remote_spec, run_agent_io, run_agent_stdio, run_sync_once, run_sync_watch,
    run_sync_watch_with_hooks, sync_session_pass, SyncOptions, SyncStats,
};
pub use state::{PairState, SyncDirection};
pub use stream::{run_stream_get_agent, run_stream_put_agent};
