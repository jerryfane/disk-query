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

#[test]
fn fuzzy_private_skip_reclaim_diff_and_stale() {
    use sq::analytics::{diff_indexes, find_stale_folders, true_reclaimable};
    use sq::format::prev_path_for;
    use sq::fuzzy::fuzzy_search;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("srv");
    fs::create_dir_all(root.join("cache_a")).unwrap();
    fs::create_dir_all(root.join("cache_b")).unwrap();
    fs::create_dir_all(root.join(".ssh")).unwrap();
    fs::create_dir_all(root.join("src/engine")).unwrap();

    fs::write(root.join(".ssh/id_ed25519"), vec![b's'; 4096]).unwrap();
    fs::write(root.join("cache_a/unique.bin"), vec![b'a'; 100_000]).unwrap();
    fs::write(root.join("cache_a/shared.bin"), vec![b'x'; 200_000]).unwrap();
    // Hardlink shared.bin into cache_b -> deleting cache_a must ONLY reclaim unique.bin!
    fs::hard_link(root.join("cache_a/shared.bin"), root.join("cache_b/shared.bin")).unwrap();
    fs::write(root.join("src/engine/main_loop.rs"), b"fn main_loop() {}\n").unwrap();

    let idx_path = tmp.path().join("srv.sqi");
    let opts = ScanOptions {
        threads: 4,
        ..ScanOptions::default()
    };
    let s1 = scan_tree(&root, &opts).unwrap();
    build_and_write_index(&s1, &idx_path, 1).unwrap();

    let idx = MmapIndex::open(&idx_path).unwrap();
    // 1. Strict private-folder skip list ON by default: .ssh NEVER enters index!
    assert!(idx.lookup_path(&root.join(".ssh")).is_none());
    assert!(idx.lookup_path(&root.join(".ssh/id_ed25519")).is_none());
    assert!(idx.fmasks().is_some());

    // 2. Fuzzy search: multi-segment + 1-typo tolerance
    let hits = fuzzy_search(&idx, "engine/mloop.rs", 10, true, Some(0), Some(2));
    assert_eq!(hits.len(), 1);
    assert_eq!(idx.name_bytes(hits[0].node), b"main_loop.rs");

    let typo_hits = fuzzy_search(&idx, "main_loox.rs", 10, true, None, Some(2));
    assert!(!typo_hits.is_empty());
    assert_eq!(idx.name_bytes(typo_hits[0].node), b"main_loop.rs");

    // 3. True reclaimable space: shared.bin is linked in cache_b, so only unique.bin is freed!
    let ca_ref = idx.lookup_path(&root.join("cache_a")).unwrap();
    let rec = true_reclaimable(&idx, ca_ref, 2).unwrap();
    assert_eq!(rec.unique_files, 1);
    assert_eq!(rec.shared_outside_files, 1);
    assert_eq!(rec.unique_reclaimable_apparent_bytes, 100_000);
    assert!(rec.shared_outside_alloc_bytes > 0);
    drop(idx);

    // 4. Grow cache_b and re-scan -> auto-rotated `.prev` enables instant `diff_indexes`!
    fs::write(root.join("cache_b/spike.bin"), vec![b'z'; 500_000]).unwrap();
    let s2 = scan_tree(&root, &opts).unwrap();
    build_and_write_index(&s2, &idx_path, 2).unwrap();

    let old_idx = MmapIndex::open(&prev_path_for(&idx_path)).unwrap();
    let new_idx = MmapIndex::open(&idx_path).unwrap();
    let diff = diff_indexes(&old_idx, &new_idx, 250_000, 10, 4, true);
    assert_eq!(diff.total_delta_bytes, 500_000);
    assert_eq!(diff.top_grew.len(), 1);
    assert_eq!(diff.top_grew[0].path, "cache_b");
    assert!(diff.top_grew[0].delta_bytes >= 300_000);

    // 5. Stale folders (0 days threshold should surface dirs with size >= 50k)
    let stale = find_stale_folders(&new_idx, NodeRef::Base(0), 0, 50_000, 10, true).unwrap();
    assert!(!stale.folders.is_empty());
}

#[test]
fn git_index_scan_status_and_trigram_grep() {
    use sq::git::{git_status, scan_git_tree};
    use sq::trigram::{build_trigram_index, grep_index};
    use std::process::Command;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join("target/debug")).unwrap();

    let run_git = |args: &[&str]| {
        let st = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .status()
            .expect("git failed");
        assert!(st.success(), "git {:?} failed", args);
    };
    run_git(&["init", "-q"]);
    fs::write(repo.join(".gitignore"), "target/\n*.tmp\n").unwrap();
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn deserialize_block_header(raw: &[u8]) -> usize { raw.len() }\n",
    )
    .unwrap();
    fs::write(repo.join("src/old.rs"), "pub fn old_fn() {}\n").unwrap();
    fs::write(repo.join("target/debug/ignored.bin"), vec![0u8; 50_000]).unwrap();
    run_git(&["add", ".gitignore", "src/lib.rs", "src/old.rs"]);

    // Modify lib.rs, delete old.rs, add untracked new.rs + ignored foo.tmp
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn deserialize_block_header(raw: &[u8]) -> usize { raw.len() + 1 }\n",
    )
    .unwrap();
    fs::remove_file(repo.join("src/old.rs")).unwrap();
    fs::write(repo.join("src/new.rs"), "pub fn brand_new_helper() {}\n").unwrap();
    fs::write(repo.join("foo.tmp"), "ignored temp\n").unwrap();

    // 1. Parallel git_status via .git/index mmap
    let st = git_status(&repo, 4, true).unwrap();
    assert_eq!(st.tracked_count, 3);
    assert_eq!(st.modified, vec!["src/lib.rs"]);
    assert_eq!(st.deleted, vec!["src/old.rs"]);
    assert_eq!(st.untracked, vec!["src/new.rs"]);

    // 2. Git-aware scan skips target/ and *.tmp, includes tracked + untracked
    let idx_path = tmp.path().join("repo.sqi");
    let scan = scan_git_tree(&repo, 4, false).unwrap();
    build_and_write_index(&scan, &idx_path, 0).unwrap();
    let idx = MmapIndex::open(&idx_path).unwrap();
    assert!(idx.lookup_path(&repo.join("src/lib.rs")).is_some());
    assert!(idx.lookup_path(&repo.join("src/new.rs")).is_some());
    assert!(idx.lookup_path(&repo.join("target/debug/ignored.bin")).is_none());
    assert!(idx.lookup_path(&repo.join("foo.tmp")).is_none());

    // 3. Compact 16-file block trigram index + instant grep
    let tstats = build_trigram_index(&idx, 4).unwrap();
    assert!(tstats.docs_indexed >= 2);
    let g1 = grep_index(&idx, "deserialize_block_header", false, 10, 4).unwrap();
    assert!(g1.used_trigram_index);
    assert_eq!(g1.matches.len(), 1);
    assert_eq!(g1.matches[0].line_num, 1);

    let g2 = grep_index(&idx, "nonexistent_symbol_xyz", false, 10, 4).unwrap();
    assert!(g2.used_trigram_index);
    assert_eq!(g2.candidate_files, 0);
    assert!(g2.matches.is_empty());
}
