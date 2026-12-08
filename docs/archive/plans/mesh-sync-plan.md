# Ozma Mesh Sync Architecture Plan

## Overview

Ozma Mesh Sync provides zero-cloud, peer-to-peer synchronization for arbitrary folders and user home directories across Ozma nodes, controllers, and workstations. While the initial Python prototype (`controller/mesh_sync.py`) established fixed 256 KiB SHA-256 chunking, tombstones, and `.ozma-conflict-*` preservation, scaling to multi-gigabyte home directories, frequent small edits, and multi-node meshes requires high-throughput content-defined chunking, cryptographic-grade fast hashing, causal conflict tracking, logarithmic index reconciliation, and swarming/on-demand hydration.

The `ozma-sync` Rust workspace crate implements the core algorithmic primitives and local/peer reconciliation engine so they can be embedded in `ozma-node`, `ozma-agent`, and controller FFI bindings without external cloud infrastructure.

## Competitive Comparison

| Capability | Syncthing | Seafile | Dropbox | Ozma Mesh Sync |
| :--- | :--- | :--- | :--- | :--- |
| **Trust & Topology** | Zero-cloud P2P (BEP over TLS/QUIC) | Client-server (central Seafile server) | Proprietary cloud-only | Zero-cloud P2P over Ozma WireGuard Mesh / LAN HTTP(S) |
| **Chunking** | Fixed blocks (128 KiB – 16 MiB) | Content-defined (Rabin-like CDC) | Fixed 4 MiB blocks | **FastCDC** (Gear rolling hash, normalized chunking, prepend-invariant) |
| **Content Hash** | SHA-256 | SHA-1 / SHA-256 | SHA-256 | **BLAKE3** (SIMD-accelerated, tree-hashable, 32-byte digest) |
| **Wire / Store Compression** | LZ4 per message | Zlib / Zstd | Brotli / Zstd | **Zstd** per block with BLAKE3 integrity verification |
| **Causality & Conflicts** | Vector Clocks (`{device: counter}`) | Linear commit DAG per library | Server-assigned monotonic revisions | **Vector Clocks** (`BTreeMap<PeerId, u64>`) evolving to **Dotted Version Vectors (DVV)** |
| **Rename / Move Detection** | Block-list matching (local + remote) | Directory tree object diff | Server-side inode/path tracking | Content-fingerprint `(size, blocks)` matching preserving blocks |
| **Index Reconciliation** | Full index exchange on connect, delta updates | Commit-object tree traversal | Long-poll cursor delta | **Merkle Bucket / Tree Index Diffing** (`O(k log N)`) + **stat-cache fast-path** (`mtime_ns`, `size`, `inode`) |
| **Home Directory Ergonomics** | Manual `.stignore` | Library-scoped | Selective sync / Smart Sync | Built-in Home preset exclusions, POSIX mode/exec bit, Virtual Home hydration |

---

## Phased Implementation Plan

### Phase 1: FastCDC + BLAKE3 + Zstd Block Store

**Goal:** Eliminate the "prepend shift" problem of fixed-size chunking, maximize hashing throughput, and minimize storage/wire bandwidth.

1. **FastCDC Gear Rolling Hash (`ozma-sync/src/fastcdc.rs`)**:
   - Uses a deterministic 64-bit Gear lookup table (`[u64; 256]`) for single-instruction-per-byte rolling hash updates: `fp = (fp << 1).wrapping_add(GEAR[byte])`.
   - Configurable `ChunkParams { min_size, avg_size, max_size }` (default e.g. 16 KiB / 64 KiB / 256 KiB for medium files, or smaller profiles for tests/metadata).
   - **Normalized Chunking**: Applies a stricter mask (`mask_s`, more `1` bits) below `avg_size` and a looser mask (`mask_l`, fewer `1` bits) at or above `avg_size` to tighten chunk-size distribution around `avg_size` while skipping `0..min_size`.
   - **Prepend Invariance**: Inserting or prepending bytes at offset `0` only re-chunks the affected prefix until the Gear hash realigns at the next natural cut point, leaving all downstream chunks identical.

2. **BLAKE3 Content Addressing (`ozma-sync/src/hash.rs`)**:
   - Every chunk is addressed by its 64-character lowercase hex BLAKE3 digest (`blake3_hex`).
   - BLAKE3 provides multi-GB/s throughput on modern CPUs (AVX2/NEON) while maintaining 256-bit cryptographic collision resistance.

3. **Zstd Block Compression with Integrity Verification (`ozma-sync/src/hash.rs`)**:
   - `compress_block(raw, level)` compresses raw chunk bytes using Zstd before disk storage or peer transfer.
   - `decompress_block(compressed, expected_hash)` decompresses the payload and immediately verifies `blake3_hex(&raw) == expected_hash`, rejecting corrupted or tampered blocks before they reach the filesystem.

---

### Phase 2: Vector Clocks / Dotted Version Vectors + Rename/Move Detection

**Goal:** Accurately distinguish causal updates from concurrent edits across disconnected or partitioned peers, and avoid re-transferring data when files or directories are renamed.

1. **Vector Clocks (`ozma-sync/src/vclock.rs`)**:
   - `VectorClock` wraps `BTreeMap<String, u64>` mapping each peer ID to its monotonic logical counter.
   - Operations:
     - `increment(peer_id)`: advances the local peer's counter on each mutation.
     - `merge(other)`: component-wise `max` across all peer keys.
     - `compare(other) -> OrderingRelation`: returns `Equal`, `Before`, `After`, or `Concurrent`.
   - **Conflict Policy**: When `compare` yields `Concurrent`, both versions are preserved—the deterministic winner (e.g., lexicographically higher peer ID or newer timestamp tie-breaker) remains at the canonical path, while the losing version is materialized as a `.ozma-conflict-<peer>-<seq>` sibling file.
   - **Evolution to Dotted Version Vectors (DVV)**: In Phase 2b, per-entry clocks will attach a `(dot_peer, dot_counter)` pair to prevent false conflicts when multiple peers concurrently update sibling state or compact tombstones.

2. **Rename / Move Detection (`ozma-sync/src/engine.rs`)**:
   - During local directory scanning, if a previously indexed path disappears and a new path appears with an identical content fingerprint `(size, blocks)` (ordered list of BLAKE3 chunk hashes), the engine classifies the transition as a **rename/move** rather than a delete + create.
   - All existing blocks remain in the local store with zero re-chunking/re-compression overhead for already-cached content, and peers only receive metadata updates (old path tombstone + new path pointing to the same `blocks`) rather than re-fetching block payloads.

---

### Phase 3: Merkle Bucket / Tree Index Diffing (`O(k log N)`) + Stat-Cache Fast-Path

**Goal:** Reduce idle rescan CPU/I/O to near-zero and exchange only logarithmic index summaries when peers reconnect.

1. **Stat-Cache Fast-Path (`ozma-sync/src/engine.rs`)**:
   - Each indexed file records `StatCache { mtime_ns: u128, size: u64, inode: u64 }`.
   - On rescan, if a file's `(mtime_ns, size, inode)` matches its cached entry, the engine skips reading, chunking, and hashing the file completely (`O(1)` syscall cost per file).
   - Any mismatch triggers FastCDC re-chunking and BLAKE3 verification.

2. **Merkle Bucket / Tree Index Diffing (`ozma-sync/src/merkle.rs`)**:
   - Entries are deterministically partitioned into `B` buckets (e.g., `B = 64` or power-of-two bucket count) using a stable hash of the relative POSIX path.
   - Each bucket computes a canonical BLAKE3 digest over its sorted `(path, content_digest, vclock, deleted)` entries.
   - `MerkleIndex::root_hash()` hashes all bucket digests in order.
   - **Reconciliation Protocol**:
     1. Peers exchange `root_hash()` (`32` bytes). If equal, indexes are identical (`O(1)`).
     2. If `root_hash()` differs, peers exchange `bucket_hashes()` (`B * 32` bytes) and call `diff_buckets(remote)` to identify only the `k` mismatched buckets (`O(k log N)` with hierarchical sub-buckets as `N` grows).
     3. Only entries within the `k` dirty buckets are exchanged and reconciled via `VectorClock`.

---

### Phase 4: Multi-Peer Swarming & Virtual Home Directory Hydration

**Goal:** Scale to large fleets and bandwidth-constrained endpoints without requiring every device to store the full dataset eagerly.

1. **Multi-Peer Swarming**:
   - Once a peer reconciles metadata and identifies missing BLAKE3 block hashes, it queries connected mesh peers (over Ozma WireGuard / mDNS) for block availability bitmaps.
   - Rarest-first / latency-weighted scheduling pulls distinct blocks concurrently from multiple peers in parallel, verifying every block against its BLAKE3 hash on arrival.

2. **Virtual Home Directory Hydration (Non-Materialized Files)**:
   - Workstations and thin nodes can mount or materialize a **Virtual Home Directory** (via FUSE on Linux or ProjFS/CloudFiles on Windows) backed by the `MerkleIndex` and `FileEntry` metadata.
   - Each `FileEntry` carries `materialized: bool`, `source_peers: Vec<String>`, and `remote_ref: Option<String>`.
   - Folders or individual files synced in virtual/on-demand mode (`materialized = false`) have **zero local blocks allocated** in the local block store and **zero bytes written to disk**, yet remain fully visible in the folder index (`size`, `blake3`, `blocks`, `vclock`).
   - On `read_file(folder_id, rel_path, block_fetcher, hydrate)`:
     - If `materialized == false`, blocks are fetched on-demand from `source_peers` / `remote_ref` via `BlockFetcher`, verified against their BLAKE3 digests, and returned to the caller.
     - When `hydrate == true`, fetched blocks are persisted into the local block store and `materialized` transitions to `true`; when `hydrate == false`, zero local blocks are retained.
   - `dehydrate_file(folder_id, rel_path)` evicts local blocks no longer referenced by any materialized entry and resets `materialized = false`, reclaiming local storage without losing mesh availability.

---

### Phase 5: Semantic File Classification & Public-Hash CAS

**Goal:** Avoid wasting mesh bandwidth and local disk on large static references, Git/LFS metadata, build outputs, and assets already mirrored in public content-addressed stores.

Synthesizes proven patterns from:
- **`git-annex`**: Distinguishing lightweight pointer/key metadata from heavy annexed payloads, allowing repositories to track large artifacts without eagerly materializing their bytes on every peer.
- **HuggingFace `xet-core`**: Content-defined chunking paired with content-addressed shard/mirror resolution for multi-gigabyte ML weights (`.safetensors`, `.gguf`, `.onnx`, `.parquet`).
- **`P4VFS`**: Policy-driven virtual file hydration where workspace metadata syncs immediately while large binary references hydrate lazily on read.
- **`Nix` / `Bazel CAS`**: Cryptographic digest-to-substituter/mirror lookup (`PublicHashRegistry`) with strict client-side hash verification before accepting fetched bytes.

1. **Semantic Classification (`ozma-sync/src/semantic.rs`)**:
   - `classify_file(...)` assigns each scanned file a `FileClass` (`HotWorkspace`, `GitRepoMetadata`, `GitLfsPointer`, `PublicHashAsset`, `LargeReference`, `BuildArtifact`) using path rules, `.git/HEAD` & `.git/config` inspection (`GitRepoInfo`), Git LFS v1 pointer parsing (`parse_git_lfs_pointer`), large-reference extensions / `large_ref_threshold`, and `PublicHashRegistry` digest lookups.
   - Each `FileEntry` records `file_class`, `public_urls`, `lfs_oid`, and `git_remote`.

2. **Semantic Auto-Policy & Public Mirror Hydration (`ozma-sync/src/engine.rs`)**:
   - `FolderConfig { virtual_mode, semantic_auto_policy, large_ref_threshold }`: when `semantic_auto_policy` is enabled, `HotWorkspace` files materialize eagerly on peer reconciliation while `PublicHashAsset` and `LargeReference` entries sync as non-materialized (`materialized = false`, `0` local blocks).
   - `PublicMirrorFetcher::fetch_public(urls, expected_blake3)` lets `read_file_with_mirrors` resolve `PublicHashAsset` entries directly from public mirrors—verifying the BLAKE3 digest before returning or hydrating—with `0` peer block requests, falling back to mesh peers if the mirror is unavailable.

---

### Phase 6: Self-Maintained Storage Index & WizTree-Style Disk Analyzer

**Goal:** Provide instant local storage introspection, duplicate detection, and OS search-index linking without external dependencies or shell invocations.

1. **System Index Linking (`ozma-sync/src/storage_index.rs`)**:
   - `detect_system_indexes()` probes `PATH` and standard binary locations (without spawning a shell) to report availability of `OzmaNative` (always available), `Plocate`, `Mlocate`, `Spotlight`, `EverythingNtfs`, and `WindowsSearch`.

2. **Self-Maintained Storage Index & WizTree-Style Analytics (`StorageIndex`)**:
   - `scan_dir(root, virtual_entries)` indexes local files with both `logical_bytes` and physical `allocated_bytes` (`blocks() * 512` on Unix), while recording `allocated_bytes == 0` for non-materialized virtual entries.
   - `treemap(max_depth)` builds a recursive directory tree sorted descending by `total_logical_bytes` with `total_allocated_bytes`, `file_count`, `dir_count`, and `percent_of_root`.
   - `top_largest_files(limit)`, `extension_breakdown()`, `duplicate_groups()` (grouping identical `(logical_bytes, blake3)` pairs with `reclaimable_bytes`), and `search(query, limit)` (case-insensitive substring and glob matching) power fast disk-usage and deduplication views.
