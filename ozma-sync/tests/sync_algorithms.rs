use std::fs;
use std::path::{Path, PathBuf};

use ozma_sync::{
    blake3_hex, chunk_bytes, compress_block, decompress_block, ChunkParams, MerkleEntry,
    MerkleIndex, OrderingRelation, ReconcileAction, SyncEngine, SyncError, VectorClock,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("ozma-sync-test-{}-{}", std::process::id(), label));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn deterministic_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        out.push((state >> 56) as u8);
    }
    out
}

#[test]
fn fastcdc_prepend_invariance() {
    let params = ChunkParams {
        min_size: 256,
        avg_size: 1024,
        max_size: 4096,
    };
    let original = deterministic_bytes(64 * 1024, 0x1234_5678_9abc_def0);
    let orig_chunks = chunk_bytes(&original, params);
    assert!(orig_chunks.len() > 10, "expected many chunks");

    let prefix = b"PREPENDED_HEADER_BYTES_0123456789_";
    let mut prepended = Vec::with_capacity(prefix.len() + original.len());
    prepended.extend_from_slice(prefix);
    prepended.extend_from_slice(&original);

    let new_chunks = chunk_bytes(&prepended, params);

    // Every chunk in orig_chunks after the shifted prefix should appear identically in new_chunks.
    let orig_hashes: Vec<String> = orig_chunks.iter().map(|c| blake3_hex(c)).collect();
    let new_hashes: Vec<String> = new_chunks.iter().map(|c| blake3_hex(c)).collect();

    let preserved = orig_hashes
        .iter()
        .filter(|h| new_hashes.contains(h))
        .count();
    assert!(
        preserved >= orig_hashes.len() / 2,
        "expected majority of downstream chunks preserved after prepend, got {preserved}/{}",
        orig_hashes.len()
    );
    // Specifically, the tail chunks must match identically.
    assert_eq!(orig_hashes.last(), new_hashes.last());
}

#[test]
fn blake3_zstd_roundtrip_and_tamper_rejection() {
    let payload = deterministic_bytes(32 * 1024, 0xdead_beef_cafe_babe);
    let expected_hex = blake3_hex(&payload);
    assert_eq!(expected_hex.len(), 64);

    let compressed = compress_block(&payload, 3).expect("compress");
    let roundtrip = decompress_block(&compressed, &expected_hex).expect("roundtrip");
    assert_eq!(roundtrip, payload);

    // Tamper with expected hash -> HashMismatch.
    let wrong_hex = blake3_hex(b"tampered");
    let err = decompress_block(&compressed, &wrong_hex).expect_err("must reject wrong hash");
    assert!(matches!(err, SyncError::HashMismatch { .. }));

    // Tamper with compressed bytes -> Compression or HashMismatch error.
    let mut corrupted = compressed.clone();
    let mid = corrupted.len() / 2;
    corrupted[mid] ^= 0xff;
    assert!(decompress_block(&corrupted, &expected_hex).is_err());
}

#[test]
fn vector_clock_three_node_causality_and_conflicts() {
    let mut n1 = VectorClock::new();
    let mut n2 = VectorClock::new();
    let mut n3 = VectorClock::new();

    assert_eq!(n1.compare(&n2), OrderingRelation::Equal);

    n1.increment("node-a");
    assert_eq!(n1.compare(&n2), OrderingRelation::After);
    assert_eq!(n2.compare(&n1), OrderingRelation::Before);

    // node-b receives n1 and advances.
    n2.merge(&n1);
    n2.increment("node-b");
    assert_eq!(n1.compare(&n2), OrderingRelation::Before);
    assert_eq!(n2.compare(&n1), OrderingRelation::After);

    // node-c diverges concurrently from n1.
    n3.merge(&n1);
    n3.increment("node-c");
    assert_eq!(n2.compare(&n3), OrderingRelation::Concurrent);
    assert_eq!(n3.compare(&n2), OrderingRelation::Concurrent);

    // Merging resolves causality: merged clock is After both n2 and n3.
    let mut merged = n2.clone();
    merged.merge(&n3);
    assert_eq!(merged.compare(&n2), OrderingRelation::After);
    assert_eq!(merged.compare(&n3), OrderingRelation::After);
}

#[test]
fn merkle_bucket_diffing_flags_single_bucket_out_of_1000_entries() {
    let mut entries_a: Vec<MerkleEntry> = (0..1_200)
        .map(|i| MerkleEntry {
            path: format!("dir_{}/file_{:04}.dat", i % 10, i),
            digest: blake3_hex(format!("content-{i}").as_bytes()),
        })
        .collect();
    let mut entries_b = entries_a.clone();

    let idx_a = MerkleIndex::from_entries(64, &entries_a);
    let idx_b = MerkleIndex::from_entries(64, &entries_b);
    assert_eq!(idx_a.root_hash(), idx_b.root_hash());
    assert!(idx_a.diff_buckets(&idx_b).is_empty());

    // Mutate exactly 1 entry out of 1,200.
    entries_b[777].digest = blake3_hex(b"modified-content-777");
    let idx_b_changed = MerkleIndex::from_entries(64, &entries_b);

    assert_ne!(idx_a.root_hash(), idx_b_changed.root_hash());
    let dirty = idx_a.diff_buckets(&idx_b_changed);
    assert_eq!(dirty.len(), 1);
    assert_eq!(
        dirty[0],
        MerkleIndex::bucket_for_path(&entries_a[777].path, 64)
    );

    // Ensure unused mut lint doesn't trigger.
    entries_a[0].digest = entries_a[0].digest.clone();
}

#[test]
fn stat_cache_fast_path_and_rename_detection() {
    let dir = TempDir::new("stat-rename");
    let file_a = dir.path().join("alpha.bin");
    let data = deterministic_bytes(8192, 0x1111_2222_3333_4444);
    fs::write(&file_a, &data).expect("write alpha");

    let params = ChunkParams {
        min_size: 256,
        avg_size: 1024,
        max_size: 4096,
    };
    let mut engine = SyncEngine::new("peer-1", params, 16);

    let s1 = engine.scan_dir("home", dir.path()).expect("initial scan");
    assert_eq!(s1.rechunked, 1);
    assert_eq!(s1.unchanged_fast_path, 0);
    let blocks_before = engine.block_count();
    assert!(blocks_before > 0);
    let orig_blocks = engine.entries("home").unwrap()["alpha.bin"].blocks.clone();

    // Second scan without changes hits stat-cache fast-path.
    let s2 = engine.scan_dir("home", dir.path()).expect("fast-path scan");
    assert_eq!(s2.unchanged_fast_path, 1);
    assert_eq!(s2.rechunked, 0);

    // Rename alpha.bin -> nested/beta.bin.
    fs::create_dir_all(dir.path().join("nested")).expect("mkdir");
    fs::rename(&file_a, dir.path().join("nested/beta.bin")).expect("rename");

    let s3 = engine.scan_dir("home", dir.path()).expect("rename scan");
    assert_eq!(
        s3.renamed,
        vec![("alpha.bin".to_string(), "nested/beta.bin".to_string())]
    );
    assert!(s3.deleted.is_empty());
    assert_eq!(engine.block_count(), blocks_before);

    let entries = engine.entries("home").unwrap();
    assert!(entries["alpha.bin"].deleted);
    assert!(!entries["nested/beta.bin"].deleted);
    assert_eq!(entries["nested/beta.bin"].blocks, orig_blocks);
}

#[test]
fn non_materialized_virtual_file_on_demand_read_and_dehydrate() {
    let dir = TempDir::new("virtual-hydration");
    let payload = deterministic_bytes(12 * 1024, 0x9988_7766_5544_3322);
    fs::write(dir.path().join("movie.bin"), &payload).expect("write movie.bin");

    let params = ChunkParams {
        min_size: 256,
        avg_size: 1024,
        max_size: 4096,
    };

    // Peer A scans the real directory.
    let mut peer_a = SyncEngine::new("peer-a", params, 16);
    peer_a.scan_dir("home", dir.path()).expect("peer-a scan");
    assert!(peer_a.block_count() > 0);

    // Peer B registers "home" in virtual/on-demand mode.
    let mut peer_b = SyncEngine::new("peer-b", params, 16);
    peer_b.register_folder("home", true);

    let actions = peer_b
        .reconcile_with_peer("home", &peer_a)
        .expect("reconcile virtual");
    assert_eq!(
        actions,
        vec![ReconcileAction::UpdatedFromRemote("movie.bin".to_string())]
    );

    // Zero local blocks allocated on Peer B, yet metadata is present.
    assert_eq!(peer_b.block_count(), 0);
    let entry = &peer_b.entries("home").unwrap()["movie.bin"];
    assert!(!entry.materialized);
    assert_eq!(entry.size, payload.len() as u64);
    assert!(!entry.blocks.is_empty());
    assert_eq!(entry.source_peers, vec!["peer-a".to_string()]);
    assert!(entry.remote_ref.is_some());

    // On-demand read with hydrate = false fetches from peer_a and leaves zero local blocks.
    let mut fetcher = &peer_a;
    let streamed = peer_b
        .read_file("home", "movie.bin", &mut fetcher, false)
        .expect("on-demand read");
    assert_eq!(streamed, payload);
    assert_eq!(peer_b.block_count(), 0);
    assert!(!peer_b.entries("home").unwrap()["movie.bin"].materialized);

    // On-demand read with hydrate = true caches blocks locally and marks materialized = true.
    let hydrated = peer_b
        .read_file("home", "movie.bin", &mut fetcher, true)
        .expect("hydrated read");
    assert_eq!(hydrated, payload);
    assert_eq!(peer_b.block_count(), peer_a.block_count());
    assert!(peer_b.entries("home").unwrap()["movie.bin"].materialized);

    // Dehydrate evicts local blocks back to zero allocated blocks.
    let evicted = peer_b
        .dehydrate_file("home", "movie.bin")
        .expect("dehydrate");
    assert_eq!(evicted, peer_a.block_count());
    assert_eq!(peer_b.block_count(), 0);
    assert!(!peer_b.entries("home").unwrap()["movie.bin"].materialized);
}
