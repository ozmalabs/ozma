use std::fs;
use std::path::{Path, PathBuf};

use ozma_sync::{
    allocated_bytes_for_path, blake3_hex, chunk_bytes, classify_file, compress_block,
    decompress_block, detect_system_indexes, normalize_system_hit, parse_git_lfs_pointer,
    BlockFetcher, ChunkParams, FileClass, FileEntry, FolderConfig, GitRepoInfo, MerkleEntry,
    MerkleIndex, OrderingRelation, PublicHashRegistry, PublicMirrorFetcher, ReconcileAction,
    StorageIndex, SyncEngine, SyncError, SystemIndexKind, VectorClock,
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

struct CountingBlockFetcher<'a> {
    inner: &'a SyncEngine,
    fetch_count: usize,
}

impl BlockFetcher for CountingBlockFetcher<'_> {
    fn fetch_block(
        &mut self,
        block_hash: &str,
        source_peers: &[String],
        remote_ref: Option<&str>,
    ) -> Result<Vec<u8>, SyncError> {
        self.fetch_count += 1;
        let mut engine_ref = self.inner;
        engine_ref.fetch_block(block_hash, source_peers, remote_ref)
    }
}

struct StaticMirrorFetcher {
    payload: Vec<u8>,
}

impl PublicMirrorFetcher for StaticMirrorFetcher {
    fn fetch_public(&self, urls: &[String], _expected_blake3: &str) -> Result<Vec<u8>, SyncError> {
        assert!(!urls.is_empty(), "expected non-empty public URLs");
        Ok(self.payload.clone())
    }
}

#[test]
fn semantic_classification_git_lfs_gguf_and_hot_workspace() {
    let dir = TempDir::new("semantic-classify");
    fs::create_dir_all(dir.path().join(".git")).expect("mkdir .git");
    fs::write(dir.path().join(".git/HEAD"), "ref: refs/heads/main\n").expect("write HEAD");
    fs::write(
        dir.path().join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n[remote \"origin\"]\n\turl = https://github.com/ozma-project/ozma.git\n",
    )
    .expect("write config");

    let git_info = GitRepoInfo::from_repo_root(dir.path()).expect("git repo detected");
    assert_eq!(git_info.head.as_deref(), Some("refs/heads/main"));
    assert_eq!(
        git_info.remote_url.as_deref(),
        Some("https://github.com/ozma-project/ozma.git")
    );

    let lfs_bytes = b"version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 1073741824\n";
    let lfs_ptr = parse_git_lfs_pointer(lfs_bytes).expect("valid lfs pointer");
    assert_eq!(
        lfs_ptr.oid_sha256,
        "4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393"
    );
    assert_eq!(lfs_ptr.size, 1_073_741_824);

    let registry = PublicHashRegistry::new();
    let threshold = 64 * 1024 * 1024;

    let git_meta = classify_file(
        ".git/HEAD",
        23,
        b"ref: refs/heads/main\n",
        None,
        threshold,
        &registry,
        Some(&git_info),
    );
    assert_eq!(git_meta.file_class, FileClass::GitRepoMetadata);
    assert_eq!(
        git_meta.git_remote.as_deref(),
        Some("https://github.com/ozma-project/ozma.git")
    );

    let lfs_meta = classify_file(
        "weights/model.bin",
        lfs_bytes.len() as u64,
        lfs_bytes,
        None,
        threshold,
        &registry,
        Some(&git_info),
    );
    assert_eq!(lfs_meta.file_class, FileClass::GitLfsPointer);
    assert_eq!(
        lfs_meta.lfs_oid.as_deref(),
        Some("4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393")
    );

    let gguf_meta = classify_file(
        "models/llama-3-8b.gguf",
        1024,
        b"GGUF...",
        None,
        threshold,
        &registry,
        Some(&git_info),
    );
    assert_eq!(gguf_meta.file_class, FileClass::LargeReference);

    let hot_meta = classify_file(
        "src/main.rs",
        64,
        b"fn main() {}\n",
        None,
        threshold,
        &registry,
        Some(&git_info),
    );
    assert_eq!(hot_meta.file_class, FileClass::HotWorkspace);
    assert_eq!(
        hot_meta.git_remote.as_deref(),
        Some("https://github.com/ozma-project/ozma.git")
    );
}

#[test]
fn semantic_auto_policy_keeps_large_ref_and_public_asset_non_materialized() {
    let dir = TempDir::new("semantic-auto-policy");
    fs::create_dir_all(dir.path().join("notes")).expect("mkdir notes");
    fs::create_dir_all(dir.path().join("models")).expect("mkdir models");
    fs::create_dir_all(dir.path().join("assets")).expect("mkdir assets");

    let hot_payload = deterministic_bytes(2048, 0xaaaa_bbbb_cccc_dddd);
    let gguf_payload = deterministic_bytes(8192, 0x1234_4321_5678_8765);
    let public_payload = deterministic_bytes(6144, 0xfeed_face_cafe_babe);
    let public_blake3 = blake3_hex(&public_payload);

    fs::write(dir.path().join("notes/todo.md"), &hot_payload).expect("write todo.md");
    fs::write(dir.path().join("models/weights.gguf"), &gguf_payload).expect("write weights.gguf");
    fs::write(dir.path().join("assets/public.dat"), &public_payload).expect("write public.dat");

    let params = ChunkParams {
        min_size: 256,
        avg_size: 1024,
        max_size: 4096,
    };

    let mut registry = PublicHashRegistry::new();
    registry.register(
        &public_blake3,
        ["https://huggingface.co/ozma/demo/resolve/main/public.dat"],
    );

    let mut peer_a = SyncEngine::new("peer-a", params, 16);
    peer_a.set_public_registry(registry.clone());
    peer_a.scan_dir("home", dir.path()).expect("peer-a scan");

    let hot_blocks = peer_a.entries("home").unwrap()["notes/todo.md"]
        .blocks
        .len();
    assert!(hot_blocks > 0);

    let mut peer_b = SyncEngine::new("peer-b", params, 16);
    peer_b.set_public_registry(registry);
    peer_b.configure_folder(
        "home",
        FolderConfig {
            virtual_mode: false,
            semantic_auto_policy: true,
            large_ref_threshold: 64 * 1024 * 1024,
        },
    );

    peer_b
        .reconcile_with_peer("home", &peer_a)
        .expect("reconcile semantic");

    let entries_b = peer_b.entries("home").unwrap();
    assert!(entries_b["notes/todo.md"].materialized);
    assert_eq!(
        entries_b["notes/todo.md"].file_class,
        FileClass::HotWorkspace
    );

    assert!(!entries_b["models/weights.gguf"].materialized);
    assert_eq!(
        entries_b["models/weights.gguf"].file_class,
        FileClass::LargeReference
    );

    assert!(!entries_b["assets/public.dat"].materialized);
    assert_eq!(
        entries_b["assets/public.dat"].file_class,
        FileClass::PublicHashAsset
    );
    assert_eq!(
        entries_b["assets/public.dat"].public_urls,
        vec!["https://huggingface.co/ozma/demo/resolve/main/public.dat".to_string()]
    );

    // Only the hot workspace file's blocks were materialized on peer_b.
    assert_eq!(peer_b.block_count(), hot_blocks);
}

#[test]
fn public_hash_asset_reads_from_mirror_with_zero_peer_fetches_and_rejects_tamper() {
    let dir = TempDir::new("public-mirror-fetch");
    fs::create_dir_all(dir.path().join("assets")).expect("mkdir assets");
    let public_payload = deterministic_bytes(10 * 1024, 0x0102_0304_0506_0708);
    let public_blake3 = blake3_hex(&public_payload);
    fs::write(dir.path().join("assets/model.bin"), &public_payload).expect("write model.bin");

    let params = ChunkParams {
        min_size: 256,
        avg_size: 1024,
        max_size: 4096,
    };

    let mut registry = PublicHashRegistry::new();
    registry.register(&public_blake3, ["https://cas.example.org/blake3/model.bin"]);

    let mut peer_a = SyncEngine::new("peer-a", params, 16);
    peer_a.set_public_registry(registry.clone());
    peer_a.scan_dir("home", dir.path()).expect("peer-a scan");

    let mut peer_b = SyncEngine::new("peer-b", params, 16);
    peer_b.set_public_registry(registry);
    peer_b.configure_folder(
        "home",
        FolderConfig {
            virtual_mode: false,
            semantic_auto_policy: true,
            large_ref_threshold: 64 * 1024 * 1024,
        },
    );
    peer_b
        .reconcile_with_peer("home", &peer_a)
        .expect("reconcile");
    assert_eq!(peer_b.block_count(), 0);

    let mut counting_peer = CountingBlockFetcher {
        inner: &peer_a,
        fetch_count: 0,
    };
    let good_mirror = StaticMirrorFetcher {
        payload: public_payload.clone(),
    };

    let fetched = peer_b
        .read_file_with_mirrors(
            "home",
            "assets/model.bin",
            &mut counting_peer,
            &good_mirror,
            false,
        )
        .expect("fetch from public mirror");
    assert_eq!(fetched, public_payload);
    assert_eq!(counting_peer.fetch_count, 0);
    assert_eq!(peer_b.block_count(), 0);

    // Tampered mirror payload must be rejected with HashMismatch and zero peer fetches.
    let mut tampered = public_payload;
    tampered[0] ^= 0xff;
    let bad_mirror = StaticMirrorFetcher { payload: tampered };
    let err = peer_b
        .read_file_with_mirrors(
            "home",
            "assets/model.bin",
            &mut counting_peer,
            &bad_mirror,
            false,
        )
        .expect_err("must reject tampered mirror payload");
    assert!(matches!(err, SyncError::HashMismatch { .. }));
    assert_eq!(counting_peer.fetch_count, 0);
}

#[test]
fn storage_index_treemap_largest_files_extensions_and_duplicates() {
    let dir = TempDir::new("storage-index-wiztree");
    fs::create_dir_all(dir.path().join("media/videos")).expect("mkdir media/videos");
    fs::create_dir_all(dir.path().join("docs")).expect("mkdir docs");

    let big_payload = deterministic_bytes(12_000, 0x1111_2222_3333_4444);
    let dup_payload = deterministic_bytes(4_096, 0x5555_6666_7777_8888);
    let doc_payload = deterministic_bytes(1_024, 0x9999_aaaa_bbbb_cccc);

    fs::write(dir.path().join("media/videos/clip.mp4"), &big_payload).expect("write clip.mp4");
    fs::write(dir.path().join("media/backup.mp4"), &dup_payload).expect("write backup.mp4");
    fs::write(dir.path().join("docs/copy.mp4"), &dup_payload).expect("write copy.mp4");
    fs::write(dir.path().join("docs/readme.md"), &doc_payload).expect("write readme.md");

    let mut index = StorageIndex::new();
    index
        .scan_dir(dir.path(), &[])
        .expect("scan_dir storage index");

    let expected_total = (12_000 + 4_096 + 4_096 + 1_024) as u64;
    assert_eq!(index.total_logical_bytes(), expected_total);
    assert_eq!(index.file_count(), 4);
    assert_eq!(index.dir_count(), 3); // media, media/videos, docs

    // Treemap sorted descending by total_logical_bytes and accurate percent_of_root.
    let tree = index.treemap(3);
    assert_eq!(tree.len(), 2);
    assert_eq!(tree[0].rel_path, "media");
    assert_eq!(tree[0].total_logical_bytes, 12_000 + 4_096);
    assert_eq!(tree[0].file_count, 2);
    assert_eq!(tree[0].dir_count, 1);
    assert_eq!(tree[1].rel_path, "docs");
    assert_eq!(tree[1].total_logical_bytes, 4_096 + 1_024);
    assert_eq!(tree[1].file_count, 2);
    assert_eq!(tree[1].dir_count, 0);

    let pct_sum: f64 = tree.iter().map(|n| n.percent_of_root).sum();
    assert!((pct_sum - 100.0).abs() < 1e-6);

    // Nested children under media are also sorted descending.
    assert_eq!(tree[0].children.len(), 2);
    assert_eq!(tree[0].children[0].rel_path, "media/videos");
    assert_eq!(tree[0].children[0].total_logical_bytes, 12_000);
    assert_eq!(tree[0].children[0].children.len(), 1);
    assert_eq!(
        tree[0].children[0].children[0].rel_path,
        "media/videos/clip.mp4"
    );
    assert_eq!(tree[0].children[1].rel_path, "media/backup.mp4");

    // Top largest files.
    let top2 = index.top_largest_files(2);
    assert_eq!(top2.len(), 2);
    assert_eq!(top2[0].rel_path, "media/videos/clip.mp4");
    assert_eq!(top2[0].logical_bytes, 12_000);
    assert_eq!(top2[1].logical_bytes, 4_096);

    // Extension breakdown.
    let exts = index.extension_breakdown();
    assert_eq!(exts.len(), 2);
    assert_eq!(exts[0].extension, "mp4");
    assert_eq!(exts[0].file_count, 3);
    assert_eq!(exts[0].logical_bytes, 12_000 + 4_096 + 4_096);
    assert_eq!(exts[1].extension, "md");
    assert_eq!(exts[1].file_count, 1);
    assert_eq!(exts[1].logical_bytes, 1_024);
    let ext_pct_sum: f64 = exts.iter().map(|e| e.percent).sum();
    assert!((ext_pct_sum - 100.0).abs() < 1e-6);

    // Duplicate groups.
    let dups = index.duplicate_groups();
    assert_eq!(dups.len(), 1);
    assert_eq!(dups[0].logical_bytes, 4_096);
    assert_eq!(dups[0].blake3, blake3_hex(&dup_payload));
    assert_eq!(dups[0].count, 2);
    assert_eq!(dups[0].reclaimable_bytes, 4_096);
    assert_eq!(
        dups[0].paths,
        vec!["docs/copy.mp4".to_string(), "media/backup.mp4".to_string()]
    );
}

#[test]
fn storage_index_virtual_entries_have_zero_allocated_bytes() {
    let dir = TempDir::new("storage-index-virtual");
    fs::write(dir.path().join("local.txt"), b"hello local disk").expect("write local.txt");

    let virtual_hash = blake3_hex(b"remote-model-weights");
    let virtual_entry = FileEntry {
        path: "models/llama.gguf".to_string(),
        size: 512 * 1024 * 1024,
        blocks: vec![virtual_hash.clone()],
        blake3: virtual_hash,
        stat: None,
        vclock: VectorClock::new(),
        deleted: false,
        modified_by: "peer-a".to_string(),
        materialized: false,
        source_peers: vec!["peer-a".to_string()],
        remote_ref: Some("ozma://peer-a/models/llama.gguf".to_string()),
        file_class: FileClass::LargeReference,
        public_urls: Vec::new(),
        lfs_oid: None,
        git_remote: None,
    };

    let mut index = StorageIndex::new();
    index
        .scan_dir(dir.path(), &[virtual_entry])
        .expect("scan_dir with virtual entry");

    let virt = index
        .get("models/llama.gguf")
        .expect("virtual entry present");
    assert!(!virt.materialized);
    assert_eq!(virt.logical_bytes, 512 * 1024 * 1024);
    assert_eq!(virt.allocated_bytes, 0);

    let local = index.get("local.txt").expect("local entry present");
    assert!(local.materialized);
    assert_eq!(local.logical_bytes, 16);

    let models_dir = index.get("models").expect("virtual parent dir present");
    assert!(models_dir.is_dir);
    assert_eq!(models_dir.logical_bytes, 512 * 1024 * 1024);
    assert_eq!(models_dir.allocated_bytes, 0);
}

#[test]
fn storage_index_search_and_detect_system_indexes() {
    let dir = TempDir::new("storage-index-search");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/MainEngine.rs"), b"fn main() {}").expect("write MainEngine.rs");
    fs::write(dir.path().join("src/helper.rs"), b"pub fn help() {}").expect("write helper.rs");
    fs::write(dir.path().join("notes.txt"), b"notes").expect("write notes.txt");

    let mut index = StorageIndex::new();
    index.scan_dir(dir.path(), &[]).expect("scan_dir");

    // Case-insensitive substring search.
    let sub = index.search("mainengine", 10);
    assert_eq!(sub.len(), 1);
    assert_eq!(sub[0].rel_path, "src/MainEngine.rs");

    // Case-insensitive glob search.
    let glob = index.search("src/*.RS", 10);
    assert_eq!(glob.len(), 2);
    assert!(glob.iter().all(|e| e.extension == "rs"));

    // Respects limit.
    let limited = index.search("src/*.rs", 1);
    assert_eq!(limited.len(), 1);

    // Pure PATH/binary probe must always report OzmaNative as available and all 8 kinds with platforms.
    let indexes = detect_system_indexes();
    assert_eq!(indexes.len(), 8);
    let ozma = indexes
        .iter()
        .find(|i| i.kind == SystemIndexKind::OzmaNative)
        .expect("OzmaNative present");
    assert!(ozma.available);
    assert!(ozma.binary_path.is_none());
    assert_eq!(ozma.platform, "all");

    for (kind, expected_platform) in [
        (SystemIndexKind::Plocate, "linux"),
        (SystemIndexKind::Mlocate, "linux"),
        (SystemIndexKind::Baloo, "linux"),
        (SystemIndexKind::LocalSearch, "linux"),
        (SystemIndexKind::Spotlight, "macos"),
        (SystemIndexKind::EverythingNtfs, "windows"),
        (SystemIndexKind::WindowsSearch, "windows"),
    ] {
        let info = indexes
            .iter()
            .find(|i| i.kind == kind)
            .expect("index kind present");
        assert_eq!(info.platform, expected_platform);
    }

    // allocated_bytes_for_path works on real files on disk.
    let alloc = allocated_bytes_for_path(&dir.path().join("notes.txt")).expect("allocated bytes");
    assert!(alloc >= 5 || alloc == 0);
}

#[test]
fn cross_platform_unified_index_hit_normalization() {
    // Linux plocate (tab-delimited with logical & allocated sizes)
    let plocate_hit = normalize_system_hit(
        SystemIndexKind::Plocate,
        "linux",
        "/home/matt/Videos/clip.mp4\t12000\t12288\tfile\ttrue",
    )
    .expect("plocate hit");
    assert_eq!(plocate_hit.source, SystemIndexKind::Plocate);
    assert_eq!(plocate_hit.platform, "linux");
    assert_eq!(plocate_hit.path, "/home/matt/Videos/clip.mp4");
    assert_eq!(plocate_hit.name, "clip.mp4");
    assert_eq!(plocate_hit.extension, "mp4");
    assert_eq!(plocate_hit.logical_bytes, 12_000);
    assert_eq!(plocate_hit.allocated_bytes, 12_288);
    assert!(!plocate_hit.is_dir);
    assert!(plocate_hit.materialized);

    // Linux baloo (plain path)
    let baloo_hit = normalize_system_hit(
        SystemIndexKind::Baloo,
        "linux",
        "/home/matt/Documents/Report.PDF",
    )
    .expect("baloo hit");
    assert_eq!(baloo_hit.source, SystemIndexKind::Baloo);
    assert_eq!(baloo_hit.platform, "linux");
    assert_eq!(baloo_hit.name, "Report.PDF");
    assert_eq!(baloo_hit.extension, "pdf");
    assert!(baloo_hit.materialized);

    // Linux localsearch / tracker3 (file:// URI)
    let localsearch_hit = normalize_system_hit(
        SystemIndexKind::LocalSearch,
        "linux",
        "file:///home/matt/models/",
    )
    .expect("localsearch dir hit");
    assert_eq!(localsearch_hit.path, "/home/matt/models");
    assert_eq!(localsearch_hit.name, "models");
    assert_eq!(localsearch_hit.extension, "");
    assert!(localsearch_hit.is_dir);

    // Windows Everything NTFS (`es.exe` CSV and non-materialized placeholder)
    let es_csv_hit = normalize_system_hit(
        SystemIndexKind::EverythingNtfs,
        "windows",
        r#""C:\Users\matt\Videos\clip.mp4",12000"#,
    )
    .expect("es csv hit");
    assert_eq!(es_csv_hit.source, SystemIndexKind::EverythingNtfs);
    assert_eq!(es_csv_hit.platform, "windows");
    assert_eq!(es_csv_hit.path, "C:/Users/matt/Videos/clip.mp4");
    assert_eq!(es_csv_hit.name, "clip.mp4");
    assert_eq!(es_csv_hit.extension, "mp4");
    assert_eq!(es_csv_hit.logical_bytes, 12_000);
    assert_eq!(es_csv_hit.allocated_bytes, 12_000);
    assert!(es_csv_hit.materialized);

    let es_cloud_hit = normalize_system_hit(
        SystemIndexKind::EverythingNtfs,
        "windows",
        "C:\\Users\\matt\\OneDrive\\llama.gguf\t536870912\t0\tplaceholder\tfalse",
    )
    .expect("es cloud hit");
    assert_eq!(es_cloud_hit.logical_bytes, 536_870_912);
    assert_eq!(es_cloud_hit.allocated_bytes, 0);
    assert!(!es_cloud_hit.materialized);
    assert_eq!(es_cloud_hit.extension, "gguf");

    // Windows Search (`file:///C:/...` URI)
    let ws_hit = normalize_system_hit(
        SystemIndexKind::WindowsSearch,
        "windows",
        "file:///C:/Users/matt/Docs/notes.docx\t4096",
    )
    .expect("windows search hit");
    assert_eq!(ws_hit.source, SystemIndexKind::WindowsSearch);
    assert_eq!(ws_hit.platform, "windows");
    assert_eq!(ws_hit.path, "C:/Users/matt/Docs/notes.docx");
    assert_eq!(ws_hit.name, "notes.docx");
    assert_eq!(ws_hit.extension, "docx");
    assert_eq!(ws_hit.logical_bytes, 4096);
    assert_eq!(ws_hit.allocated_bytes, 4096);

    // macOS Spotlight (`mdfind`)
    let spotlight_hit = normalize_system_hit(
        SystemIndexKind::Spotlight,
        "macos",
        "/Users/matt/Movies/demo.mov\t8192\t8192",
    )
    .expect("spotlight hit");
    assert_eq!(spotlight_hit.source, SystemIndexKind::Spotlight);
    assert_eq!(spotlight_hit.platform, "macos");
    assert_eq!(spotlight_hit.path, "/Users/matt/Movies/demo.mov");
    assert_eq!(spotlight_hit.name, "demo.mov");
    assert_eq!(spotlight_hit.extension, "mov");
    assert_eq!(spotlight_hit.logical_bytes, 8192);
    assert_eq!(spotlight_hit.allocated_bytes, 8192);
    assert!(spotlight_hit.materialized);

    assert!(normalize_system_hit(SystemIndexKind::Plocate, "linux", "   \n").is_none());
}

fn collect_widget_shape(node: &serde_json::Value, out: &mut Vec<(String, String, String, bool)>) {
    let id = node["id"].as_str().unwrap_or_default().to_string();
    let role = node["role"].as_str().unwrap_or_default().to_string();
    let label = node["label"].as_str().unwrap_or_default().to_string();
    let interactive = node["interactive"].as_bool().unwrap_or(false);
    out.push((id, role, label, interactive));
    if let Some(children) = node["children"].as_array() {
        for child in children {
            collect_widget_shape(child, out);
        }
    }
}

#[test]
fn storage_display_ir_is_platform_neutral_across_linux_windows_and_macos() {
    let dir = TempDir::new("storage-display-ir");
    fs::create_dir_all(dir.path().join("media")).expect("mkdir media");
    let dup = deterministic_bytes(2048, 0xaaaa_bbbb_cccc_dddd);
    fs::write(dir.path().join("media/a.mp4"), &dup).expect("write a.mp4");
    fs::write(dir.path().join("media/b.mp4"), &dup).expect("write b.mp4");

    let virtual_entry = FileEntry {
        path: "models/weights.gguf".to_string(),
        size: 64 * 1024 * 1024,
        blocks: vec![blake3_hex(b"weights")],
        blake3: blake3_hex(b"weights"),
        stat: None,
        vclock: VectorClock::new(),
        deleted: false,
        modified_by: "peer-a".to_string(),
        materialized: false,
        source_peers: vec!["peer-a".to_string()],
        remote_ref: Some("ozma://peer-a/models/weights.gguf".to_string()),
        file_class: FileClass::LargeReference,
        public_urls: Vec::new(),
        lfs_oid: None,
        git_remote: None,
    };

    let mut index = StorageIndex::new();
    index
        .scan_dir(dir.path(), &[virtual_entry])
        .expect("scan_dir");

    let linux_ir = index.build_storage_display_ir("Workspace", SystemIndexKind::Plocate);
    let windows_ir = index.build_storage_display_ir("Workspace", SystemIndexKind::EverythingNtfs);
    let macos_ir = index.build_storage_display_ir("Workspace", SystemIndexKind::Spotlight);

    for ir in [&linux_ir, &windows_ir, &macos_ir] {
        assert_eq!(ir["viewport"]["width"], 1080);
        assert_eq!(ir["viewport"]["height"], 1920);
        assert_eq!(ir["nodes"][0]["id"], "storage-wiztree-card");
        assert_eq!(ir["nodes"][0]["role"], "card");
    }

    let mut linux_shape = Vec::new();
    let mut windows_shape = Vec::new();
    let mut macos_shape = Vec::new();
    collect_widget_shape(&linux_ir["nodes"][0], &mut linux_shape);
    collect_widget_shape(&windows_ir["nodes"][0], &mut windows_shape);
    collect_widget_shape(&macos_ir["nodes"][0], &mut macos_shape);

    assert_eq!(linux_shape, windows_shape);
    assert_eq!(linux_shape, macos_shape);

    for expected_id in [
        "storage-wiztree-card",
        "storage-active-index-badge",
        "storage-savings-metric",
        "storage-treemap-dirs",
        "storage-largest-files",
        "storage-extension-summary",
        "storage-duplicates-metric",
        "storage-scan",
        "storage-dedupe",
        "storage-dehydrate-cold",
    ] {
        assert!(
            linux_shape.iter().any(|(id, _, _, _)| id == expected_id),
            "missing widget {expected_id}"
        );
    }

    assert_eq!(linux_ir["nodes"][0]["children"][0]["value"], "plocate");
    assert_eq!(
        windows_ir["nodes"][0]["children"][0]["value"],
        "everything_ntfs"
    );
    assert_eq!(macos_ir["nodes"][0]["children"][0]["value"], "spotlight");
}
