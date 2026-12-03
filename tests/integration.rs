use std::fs;
use std::io::Write;
use std::path::PathBuf;

use sq::builder::build_and_write_index;
use sq::delta::NodeRef;
use sq::format::delta_path_for;
use sq::index::MmapIndex;
use sq::scanner::{scan_tree, ScanOptions};
use sq::updater::{apply_delta_update, compact_index, DirtyEvent};

#[test]
fn sqi2_scan_delta_overlay_queries_and_compaction() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    fs::create_dir_all(root.join("alpha/nested")).unwrap();
    fs::create_dir_all(root.join("beta")).unwrap();

    let write_bytes = |p: PathBuf, len: usize| {
        let mut f = fs::File::create(p).unwrap();
        f.write_all(&vec![b'x'; len]).unwrap();
    };
    write_bytes(root.join("alpha/a.bin"), 40_000);
    write_bytes(root.join("alpha/nested/deep.bin"), 80_000);
    write_bytes(root.join("beta/b.bin"), 10_000);

    // Hardlink test: total apparent size must NOT double-count a.bin!
    fs::hard_link(root.join("alpha/a.bin"), root.join("beta/a_hardlink.bin")).unwrap();

    let idx_path = tmp.path().join("test.sqi");
    let opts = ScanOptions {
        threads: 4,
        ..ScanOptions::default()
    };
    let scan = scan_tree(&root, &opts).unwrap();
    let summary = build_and_write_index(&scan, &idx_path, 42).unwrap();

    assert_eq!(summary.total_size, 130_000);
    assert_eq!(summary.total_files, 4);
    assert_eq!(summary.total_dirs, 4);

    // Zero-copy SQI2 mmap verification
    let idx = MmapIndex::open(&idx_path).unwrap();
    assert_eq!(idx.effective_last_event_id(), 42);
    assert!(idx.overlay().is_none());
    let alpha_ref = idx.lookup_path(&root.join("alpha")).unwrap();
    let beta_ref = idx.lookup_path(&root.join("beta")).unwrap();
    assert_eq!(
        idx.node_view(alpha_ref).size + idx.node_view(beta_ref).size,
        130_000
    );

    let hits = idx.find("deep", NodeRef::Base(0), 0, 10, true, false);
    assert_eq!(hits.len(), 1);
    assert_eq!(idx.name_bytes(hits[0]), b"deep.bin");
    drop(idx);

    // Structural + size mutations -> applied ONLY to tiny `.delta` sidecar (base `.sqi` immutable!)
    let base_mtime_before = fs::metadata(&idx_path).unwrap().modified().unwrap();
    write_bytes(root.join("beta/b.bin"), 50_000); // +40k
    fs::create_dir_all(root.join("beta/gamma")).unwrap();
    write_bytes(root.join("beta/gamma/huge.bin"), 200_000); // +200k
    fs::remove_file(root.join("alpha/nested/deep.bin")).unwrap(); // -80k

    let dirty = vec![
        DirtyEvent {
            path: root.join("beta"),
            rescan_subtree: false,
        },
        DirtyEvent {
            path: root.join("alpha/nested"),
            rescan_subtree: false,
        },
    ];
    let stats = apply_delta_update(&idx_path, &dirty, &opts, 99).unwrap();
    assert_eq!(stats.dirty_dirs_processed, 2);
    assert!(stats.delta_bytes > 0);
    assert!(delta_path_for(&idx_path).exists());
    // Base `.sqi` was NEVER rewritten!
    assert_eq!(fs::metadata(&idx_path).unwrap().modified().unwrap(), base_mtime_before);

    // Verify queries seamlessly reflect base + delta overlay!
    let idx2 = MmapIndex::open(&idx_path).unwrap();
    assert!(idx2.overlay().is_some());
    assert_eq!(idx2.effective_last_event_id(), 99);
    assert_eq!(idx2.node_view(NodeRef::Base(0)).size, 290_000);

    let top2 = idx2.top(NodeRef::Base(0), 10, true, false, false, false);
    assert_eq!(idx2.name_bytes(top2[0]), b"beta");
    assert!(idx2.node_view(top2[0]).size >= 250_000);

    // Parallel recursive top --files must find huge.bin first and NOT return deleted deep.bin!
    let top_files = idx2.top(NodeRef::Base(0), 10, true, true, false, true);
    assert_eq!(idx2.name_bytes(top_files[0]), b"huge.bin");
    assert!(top_files.iter().all(|&r| idx2.name_bytes(r) != b"deep.bin"));

    // Parallel SIMD find must find huge.bin and NOT return deleted deep.bin!
    assert_eq!(idx2.find("huge", NodeRef::Base(0), 0, 10, true, false).len(), 1);
    assert_eq!(idx2.find("deep", NodeRef::Base(0), 0, 10, true, false).len(), 0);
    drop(idx2);

    // Now compact base + delta into clean SQI2 and verify `.delta` disappears!
    let compacted = compact_index(&idx_path).unwrap();
    assert_eq!(compacted.total_size, 290_000);
    assert!(!delta_path_for(&idx_path).exists());

    let idx3 = MmapIndex::open(&idx_path).unwrap();
    assert!(idx3.overlay().is_none());
    assert_eq!(idx3.effective_last_event_id(), 99);
    assert_eq!(idx3.node_view(NodeRef::Base(0)).size, 290_000);
    assert!(idx3.lookup_path(&root.join("beta/gamma/huge.bin")).is_some());
    assert!(idx3.lookup_path(&root.join("alpha/nested/deep.bin")).is_none());
}

#[cfg(target_os = "macos")]
#[test]
fn macos_fsevents_delta_overlay_catchup() {
    use sq::watch::{current_journal_cursor, update_once};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("fsevents_delta");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub/initial.bin"), vec![1u8; 16_384]).unwrap();

    let idx_path = tmp.path().join("fs.sqi");
    let opts = ScanOptions {
        threads: 4,
        ..ScanOptions::default()
    };

    let cursor = current_journal_cursor();
    assert!(cursor > 0);
    let scan = scan_tree(&root, &opts).unwrap();
    let s1 = build_and_write_index(&scan, &idx_path, cursor).unwrap();
    assert_eq!(s1.total_size, 16_384);

    // Add a file and modify an existing file -> caught via FSEvents straight into `.delta`!
    fs::write(root.join("sub/added.bin"), vec![2u8; 65_536]).unwrap();
    fs::write(root.join("sub/initial.bin"), vec![3u8; 32_768]).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(250));

    update_once(&root, &idx_path, &opts, None).unwrap();

    let idx = MmapIndex::open(&idx_path).unwrap();
    assert!(idx.overlay().is_some());
    assert_eq!(idx.node_view(NodeRef::Base(0)).size, 32_768 + 65_536);
    assert!(idx.lookup_path(&root.join("sub/added.bin")).is_some());
}
