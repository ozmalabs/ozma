//! Core synchronization primitives for Ozma Mesh Sync.
//!
//! Provides:
//! - [`fastcdc`]: Gear rolling-hash FastCDC content-defined chunking.
//! - [`hash`]: BLAKE3 content addressing and Zstd block compression with integrity verification.
//! - [`vclock`]: Vector clocks for causal ordering and concurrent conflict detection.
//! - [`merkle`]: Deterministic Merkle bucket index diffing (`O(k log N)`).
//! - [`engine`]: Local stat-cache fast-path, rename/move detection, virtual/non-materialized files,
//!   and peer reconciliation.
//! - [`semantic`]: Semantic file classification, Git/Git-LFS inspection, and public-hash CAS registry.
//! - [`storage_index`]: Self-maintained storage index, OS index probing, and WizTree-style disk analyzer.

pub mod backup_snapshot;
pub mod engine;
pub mod fastcdc;
pub mod hash;
pub mod merkle;
pub mod semantic;
pub mod storage_index;
pub mod vclock;

pub use backup_snapshot::{
    BackupChunkStore, PlaceholderState, ShareLinkSpec, SnapshotFileEntry, SnapshotManifest,
    VirtualFileStub,
};
pub use engine::{
    BlockFetcher, FileEntry, FolderConfig, NoopMirrorFetcher, PublicMirrorFetcher, ReconcileAction,
    ScanSummary, StatCache, SyncEngine,
};
pub use fastcdc::{chunk_bytes, ChunkParams};
pub use hash::{blake3_hex, compress_block, decompress_block};
pub use merkle::{MerkleEntry, MerkleIndex};
pub use semantic::{
    classify_file, parse_git_lfs_pointer, FileClass, GitLfsPointer, GitRepoInfo,
    PublicHashRegistry, SemanticMetadata, DEFAULT_LARGE_REF_THRESHOLD,
};
pub use storage_index::{
    allocated_bytes_for_path, detect_system_indexes, normalize_system_hit, DuplicateGroup,
    ExtensionStat, StorageIndex, StorageNodeEntry, StorageVisualizationKind, SystemIndexInfo,
    SystemIndexKind, TreemapNode, UnifiedIndexHit,
};
pub use vclock::{OrderingRelation, VectorClock};

use thiserror::Error;

/// Errors returned by `ozma-sync` operations.
#[derive(Debug, Error)]
pub enum SyncError {
    /// I/O failure while scanning or reading local files.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    /// Zstd compression or decompression failure.
    #[error("compression error: {0}")]
    Compression(String),

    /// Decompressed block failed BLAKE3 integrity verification.
    #[error("block hash mismatch: expected {expected}, got {actual}")]
    HashMismatch { expected: String, actual: String },

    /// Requested block hash is missing from the local or remote block store.
    #[error("missing block: {0}")]
    MissingBlock(String),

    /// Requested folder is not registered in the sync engine.
    #[error("unknown folder: {0}")]
    UnknownFolder(String),

    /// Requested path is not present in the sync index.
    #[error("unknown path: {0}")]
    UnknownPath(String),
}
