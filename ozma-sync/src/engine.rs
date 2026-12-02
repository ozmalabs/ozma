//! Sync engine combining stat-cache fast-path, FastCDC+BLAKE3+Zstd block store,
//! VectorClock conflict detection, rename/move matching, Merkle reconciliation,
//! and virtual (non-materialized) on-demand file hydration.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::fastcdc::{chunk_bytes, ChunkParams};
use crate::hash::{blake3_hex, compress_block, decompress_block};
use crate::merkle::{MerkleEntry, MerkleIndex};
use crate::semantic::{
    classify_file, FileClass, GitRepoInfo, PublicHashRegistry, SemanticMetadata,
    DEFAULT_LARGE_REF_THRESHOLD,
};
use crate::vclock::{OrderingRelation, VectorClock};
use crate::SyncError;

/// Cached filesystem stat tuple used to skip re-reading unchanged files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatCache {
    /// Modification timestamp in nanoseconds since Unix epoch.
    pub mtime_ns: u128,
    /// File size in bytes.
    pub size: u64,
    /// Platform inode number (0 on platforms without inode metadata).
    pub inode: u64,
}

impl StatCache {
    fn from_metadata(meta: &fs::Metadata) -> Self {
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let size = meta.len();
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            meta.ino()
        };
        #[cfg(not(unix))]
        let inode = 0;

        Self {
            mtime_ns,
            size,
            inode,
        }
    }
}

/// Indexed metadata for a single file or tombstone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative POSIX path.
    pub path: String,
    /// Uncompressed file size in bytes.
    pub size: u64,
    /// Ordered list of BLAKE3 chunk hex digests.
    pub blocks: Vec<String>,
    /// BLAKE3 digest of the file's block list (or empty string for tombstones).
    pub blake3: String,
    /// Cached stat tuple for fast-path scanning.
    pub stat: Option<StatCache>,
    /// Vector clock tracking causal history.
    pub vclock: VectorClock,
    /// Whether this entry represents a deletion tombstone.
    pub deleted: bool,
    /// Peer ID that last modified this entry.
    pub modified_by: String,
    /// Whether this file's blocks are materialized in the local block store.
    ///
    /// When `false`, zero local blocks are allocated; reads fetch blocks on-demand
    /// from [`Self::source_peers`] or [`Self::remote_ref`].
    pub materialized: bool,
    /// Peer IDs known to hold this file's blocks.
    pub source_peers: Vec<String>,
    /// Optional remote URI reference for non-materialized files.
    pub remote_ref: Option<String>,
    /// Semantic classification of this file.
    pub file_class: FileClass,
    /// Public mirror URLs for known-hash assets (e.g. HuggingFace/Nix/CAS).
    pub public_urls: Vec<String>,
    /// Git LFS SHA-256 object ID if this file is a Git LFS pointer.
    pub lfs_oid: Option<String>,
    /// Git remote URL if this file belongs to a Git repository.
    pub git_remote: Option<String>,
}

impl FileEntry {
    fn merkle_digest(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(if self.deleted { b"D:" } else { b"F:" });
        hasher.update(self.blake3.as_bytes());
        hasher.update(b":");
        for (peer, count) in &self.vclock.0 {
            hasher.update(peer.as_bytes());
            hasher.update(b"=");
            hasher.update(count.to_string().as_bytes());
            hasher.update(b";");
        }
        hasher.finalize().to_hex().to_string()
    }
}

/// Summary of a local directory scan.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScanSummary {
    /// Number of files skipped via the `(mtime_ns, size, inode)` stat-cache fast-path.
    pub unchanged_fast_path: usize,
    /// Number of files newly chunked and hashed.
    pub rechunked: usize,
    /// Detected `(old_path, new_path)` renames/moves.
    pub renamed: Vec<(String, String)>,
    /// Paths newly marked as deleted tombstones (excluding rename sources).
    pub deleted: Vec<String>,
}

/// Action taken while reconciling local state against a remote peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileAction {
    /// Local entry was created or updated from the remote peer.
    UpdatedFromRemote(String),
    /// Remote entry was deleted and local tombstone applied.
    DeletedFromRemote(String),
    /// Local entry was already equal to or causally ahead of remote.
    KeptLocal(String),
    /// Concurrent edit detected; both versions preserved.
    Conflict {
        canonical: String,
        conflict_copy: String,
    },
}

/// Trait for fetching Zstd-compressed blocks on demand from a peer or remote store.
pub trait BlockFetcher {
    /// Fetches the compressed block bytes for `block_hash`.
    fn fetch_block(
        &mut self,
        block_hash: &str,
        source_peers: &[String],
        remote_ref: Option<&str>,
    ) -> Result<Vec<u8>, SyncError>;
}

/// Trait for fetching verified raw file payloads from public CAS/mirror URLs.
pub trait PublicMirrorFetcher {
    /// Fetches raw bytes for a known-hash asset from `urls` and verifies against `expected_blake3`.
    fn fetch_public(&self, urls: &[String], expected_blake3: &str) -> Result<Vec<u8>, SyncError>;
}

/// Default no-op [`PublicMirrorFetcher`] used when no public mirror client is configured.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopMirrorFetcher;

impl PublicMirrorFetcher for NoopMirrorFetcher {
    fn fetch_public(&self, _urls: &[String], expected_blake3: &str) -> Result<Vec<u8>, SyncError> {
        Err(SyncError::MissingBlock(expected_blake3.to_string()))
    }
}

/// Per-folder synchronization and semantic hydration policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderConfig {
    /// When `true`, all files in this folder sync as non-materialized (`materialized = false`).
    pub virtual_mode: bool,
    /// When `true`, [`FileClass::PublicHashAsset`] and [`FileClass::LargeReference`] auto-sync
    /// as non-materialized (`materialized = false`, 0 local blocks) while [`FileClass::HotWorkspace`]
    /// materializes eagerly.
    pub semantic_auto_policy: bool,
    /// Size threshold in bytes at or above which files are classified as [`FileClass::LargeReference`].
    pub large_ref_threshold: u64,
}

impl Default for FolderConfig {
    fn default() -> Self {
        Self {
            virtual_mode: false,
            semantic_auto_policy: false,
            large_ref_threshold: DEFAULT_LARGE_REF_THRESHOLD,
        }
    }
}

impl BlockFetcher for SyncEngine {
    fn fetch_block(
        &mut self,
        block_hash: &str,
        _source_peers: &[String],
        _remote_ref: Option<&str>,
    ) -> Result<Vec<u8>, SyncError> {
        self.blocks
            .get(block_hash)
            .cloned()
            .ok_or_else(|| SyncError::MissingBlock(block_hash.to_string()))
    }
}

impl BlockFetcher for &SyncEngine {
    fn fetch_block(
        &mut self,
        block_hash: &str,
        _source_peers: &[String],
        _remote_ref: Option<&str>,
    ) -> Result<Vec<u8>, SyncError> {
        self.blocks
            .get(block_hash)
            .cloned()
            .ok_or_else(|| SyncError::MissingBlock(block_hash.to_string()))
    }
}

#[derive(Debug, Clone, Default)]
struct FolderState {
    config: FolderConfig,
    entries: BTreeMap<String, FileEntry>,
}

/// Peer-local sync engine managing chunks, folder indexes, virtual files, and reconciliation.
#[derive(Debug, Clone)]
pub struct SyncEngine {
    peer_id: String,
    chunk_params: ChunkParams,
    bucket_count: usize,
    compression_level: i32,
    folders: BTreeMap<String, FolderState>,
    blocks: HashMap<String, Vec<u8>>,
    public_registry: PublicHashRegistry,
}

impl SyncEngine {
    /// Creates a new [`SyncEngine`] for `peer_id`.
    pub fn new(peer_id: impl Into<String>, chunk_params: ChunkParams, bucket_count: usize) -> Self {
        Self {
            peer_id: peer_id.into(),
            chunk_params,
            bucket_count: bucket_count.max(1),
            compression_level: 3,
            folders: BTreeMap::new(),
            blocks: HashMap::new(),
            public_registry: PublicHashRegistry::new(),
        }
    }

    /// Registers a folder with `virtual_mode` (`true` = non-materialized on-demand sync).
    pub fn register_folder(&mut self, folder_id: impl Into<String>, virtual_mode: bool) {
        let folder = self.folders.entry(folder_id.into()).or_default();
        folder.config.virtual_mode = virtual_mode;
    }

    /// Registers or updates a folder with a full [`FolderConfig`].
    pub fn configure_folder(&mut self, folder_id: impl Into<String>, config: FolderConfig) {
        let folder = self.folders.entry(folder_id.into()).or_default();
        folder.config = config;
    }

    /// Returns the [`FolderConfig`] for `folder_id`, if registered.
    pub fn folder_config(&self, folder_id: &str) -> Option<&FolderConfig> {
        self.folders.get(folder_id).map(|f| &f.config)
    }

    /// Replaces the engine's [`PublicHashRegistry`].
    pub fn set_public_registry(&mut self, registry: PublicHashRegistry) {
        self.public_registry = registry;
    }

    /// Returns a read-only reference to the engine's [`PublicHashRegistry`].
    pub fn public_registry(&self) -> &PublicHashRegistry {
        &self.public_registry
    }

    /// Returns a mutable reference to the engine's [`PublicHashRegistry`].
    pub fn public_registry_mut(&mut self) -> &mut PublicHashRegistry {
        &mut self.public_registry
    }

    /// Returns this engine's peer identifier.
    pub fn peer_id(&self) -> &str {
        &self.peer_id
    }

    /// Returns a read-only view of all indexed entries in `folder_id`.
    pub fn entries(&self, folder_id: &str) -> Result<&BTreeMap<String, FileEntry>, SyncError> {
        self.folders
            .get(folder_id)
            .map(|f| &f.entries)
            .ok_or_else(|| SyncError::UnknownFolder(folder_id.to_string()))
    }

    /// Returns the number of compressed blocks currently allocated in the local block store.
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// Scans `root` on disk for `folder_id`, applying stat-cache fast-path,
    /// FastCDC+BLAKE3+Zstd chunking, and `(size, blocks)` rename/move detection.
    pub fn scan_dir(&mut self, folder_id: &str, root: &Path) -> Result<ScanSummary, SyncError> {
        if !self.folders.contains_key(folder_id) {
            self.folders
                .insert(folder_id.to_string(), FolderState::default());
        }

        let git_repo = GitRepoInfo::from_repo_root(root);
        let large_ref_threshold = self.folders[folder_id].config.large_ref_threshold;

        let mut disk_files = Vec::new();
        collect_files(root, root, &mut disk_files)?;
        disk_files.sort();

        let mut summary = ScanSummary::default();
        let mut seen_paths = HashSet::new();
        let mut newly_added: Vec<(
            String,
            u64,
            Vec<String>,
            String,
            StatCache,
            SemanticMetadata,
        )> = Vec::new();

        for rel_path in disk_files {
            seen_paths.insert(rel_path.clone());
            let full_path = root.join(&rel_path);
            let meta = fs::metadata(&full_path)?;
            let stat = StatCache::from_metadata(&meta);

            if let Some(existing) = self.folders[folder_id].entries.get(&rel_path) {
                if !existing.deleted && existing.materialized && existing.stat == Some(stat) {
                    summary.unchanged_fast_path += 1;
                    continue;
                }
            }

            let raw = fs::read(&full_path)?;
            let (blocks, blake3) = self.ingest_bytes(&raw)?;
            let semantic = classify_file(
                &rel_path,
                raw.len() as u64,
                &raw,
                Some(&blake3),
                large_ref_threshold,
                &self.public_registry,
                git_repo.as_ref(),
            );
            summary.rechunked += 1;

            let folder_entries = &mut self
                .folders
                .get_mut(folder_id)
                .expect("folder exists")
                .entries;

            if let Some(existing) = folder_entries.get_mut(&rel_path) {
                existing.size = raw.len() as u64;
                existing.blocks = blocks;
                existing.blake3 = blake3;
                existing.stat = Some(stat);
                existing.deleted = false;
                existing.materialized = true;
                existing.modified_by = self.peer_id.clone();
                if !existing.source_peers.contains(&self.peer_id) {
                    existing.source_peers.push(self.peer_id.clone());
                }
                existing.file_class = semantic.file_class;
                existing.public_urls = semantic.public_urls;
                existing.lfs_oid = semantic.lfs_oid;
                existing.git_remote = semantic.git_remote;
                existing.vclock.increment(&self.peer_id);
            } else {
                newly_added.push((rel_path, raw.len() as u64, blocks, blake3, stat, semantic));
            }
        }

        let folder_entries = &mut self
            .folders
            .get_mut(folder_id)
            .expect("folder exists")
            .entries;

        let disappeared: Vec<String> = folder_entries
            .iter()
            .filter(|(path, entry)| {
                !entry.deleted && entry.materialized && !seen_paths.contains(*path)
            })
            .map(|(path, _)| path.clone())
            .collect();

        let mut fingerprint_map: HashMap<(u64, Vec<String>), Vec<String>> = HashMap::new();
        for old_path in &disappeared {
            let entry = &folder_entries[old_path];
            fingerprint_map
                .entry((entry.size, entry.blocks.clone()))
                .or_default()
                .push(old_path.clone());
        }

        let mut matched_old_paths = HashSet::new();
        for (new_path, size, blocks, blake3, stat, semantic) in newly_added {
            let fp = (size, blocks.clone());
            let matched_old = fingerprint_map
                .get_mut(&fp)
                .and_then(|candidates| candidates.pop());

            let mut vclock = VectorClock::new();
            if let Some(old_path) = matched_old {
                debug!(old_path = %old_path, new_path = %new_path, "detected rename/move");
                matched_old_paths.insert(old_path.clone());
                vclock = folder_entries[&old_path].vclock.clone();
                summary.renamed.push((old_path, new_path.clone()));
            }
            vclock.increment(&self.peer_id);

            folder_entries.insert(
                new_path.clone(),
                FileEntry {
                    path: new_path,
                    size,
                    blocks,
                    blake3,
                    stat: Some(stat),
                    vclock,
                    deleted: false,
                    modified_by: self.peer_id.clone(),
                    materialized: true,
                    source_peers: vec![self.peer_id.clone()],
                    remote_ref: None,
                    file_class: semantic.file_class,
                    public_urls: semantic.public_urls,
                    lfs_oid: semantic.lfs_oid,
                    git_remote: semantic.git_remote,
                },
            );
        }

        for old_path in disappeared {
            if let Some(entry) = folder_entries.get_mut(&old_path) {
                entry.deleted = true;
                entry.materialized = false;
                entry.stat = None;
                entry.blake3.clear();
                entry.blocks.clear();
                entry.modified_by = self.peer_id.clone();
                entry.vclock.increment(&self.peer_id);
                if !matched_old_paths.contains(&old_path) {
                    summary.deleted.push(old_path);
                }
            }
        }

        Ok(summary)
    }

    /// Reads a file's verified raw bytes.
    ///
    /// If the file is non-materialized (`materialized == false`), missing blocks are fetched
    /// on-demand via `block_fetcher` and verified against their BLAKE3 digests. When `hydrate`
    /// is `true`, fetched blocks are stored locally and `materialized` becomes `true`; when
    /// `hydrate` is `false`, zero local blocks are allocated.
    pub fn read_file<F: BlockFetcher>(
        &mut self,
        folder_id: &str,
        rel_path: &str,
        block_fetcher: &mut F,
        hydrate: bool,
    ) -> Result<Vec<u8>, SyncError> {
        self.read_file_with_mirrors(
            folder_id,
            rel_path,
            block_fetcher,
            &NoopMirrorFetcher,
            hydrate,
        )
    }

    /// Reads a file's verified raw bytes, resolving [`FileClass::PublicHashAsset`] entries
    /// from `mirror_fetcher` (verifying BLAKE3!) with zero peer block fetches when available,
    /// falling back to `block_fetcher` if the mirror is unavailable.
    pub fn read_file_with_mirrors<F: BlockFetcher, M: PublicMirrorFetcher>(
        &mut self,
        folder_id: &str,
        rel_path: &str,
        block_fetcher: &mut F,
        mirror_fetcher: &M,
        hydrate: bool,
    ) -> Result<Vec<u8>, SyncError> {
        let entry = self
            .folders
            .get(folder_id)
            .ok_or_else(|| SyncError::UnknownFolder(folder_id.to_string()))?
            .entries
            .get(rel_path)
            .ok_or_else(|| SyncError::UnknownPath(rel_path.to_string()))?
            .clone();

        if entry.deleted {
            return Err(SyncError::UnknownPath(rel_path.to_string()));
        }

        if !entry.materialized
            && entry.file_class == FileClass::PublicHashAsset
            && !entry.public_urls.is_empty()
        {
            match mirror_fetcher.fetch_public(&entry.public_urls, &entry.blake3) {
                Ok(raw) => {
                    let actual = blake3_hex(&raw);
                    if actual != entry.blake3 {
                        return Err(SyncError::HashMismatch {
                            expected: entry.blake3,
                            actual,
                        });
                    }
                    if hydrate {
                        let _ = self.ingest_bytes(&raw)?;
                        if let Some(folder) = self.folders.get_mut(folder_id) {
                            if let Some(e) = folder.entries.get_mut(rel_path) {
                                e.materialized = true;
                            }
                        }
                    }
                    return Ok(raw);
                }
                Err(e @ SyncError::HashMismatch { .. }) => return Err(e),
                Err(_) => {
                    // Fall back to peer block fetching when public mirror is unavailable.
                }
            }
        }

        let mut out = Vec::with_capacity(entry.size as usize);
        let mut fetched_for_hydration = Vec::new();

        for hash in &entry.blocks {
            if let Some(compressed) = self.blocks.get(hash) {
                let raw = decompress_block(compressed, hash)?;
                out.extend_from_slice(&raw);
            } else {
                let compressed = block_fetcher.fetch_block(
                    hash,
                    &entry.source_peers,
                    entry.remote_ref.as_deref(),
                )?;
                let raw = decompress_block(&compressed, hash)?;
                out.extend_from_slice(&raw);
                if hydrate {
                    fetched_for_hydration.push((hash.clone(), compressed));
                }
            }
        }

        if hydrate {
            for (hash, compressed) in fetched_for_hydration {
                self.blocks.insert(hash, compressed);
            }
            if let Some(folder) = self.folders.get_mut(folder_id) {
                if let Some(e) = folder.entries.get_mut(rel_path) {
                    e.materialized = true;
                }
            }
        }

        Ok(out)
    }

    /// Dehydrates a file back to virtual (`materialized = false`) state, evicting any
    /// local blocks no longer referenced by any other materialized file.
    ///
    /// Returns the number of local blocks evicted.
    pub fn dehydrate_file(&mut self, folder_id: &str, rel_path: &str) -> Result<usize, SyncError> {
        let blocks_to_check = {
            let folder = self
                .folders
                .get_mut(folder_id)
                .ok_or_else(|| SyncError::UnknownFolder(folder_id.to_string()))?;
            let entry = folder
                .entries
                .get_mut(rel_path)
                .ok_or_else(|| SyncError::UnknownPath(rel_path.to_string()))?;
            entry.materialized = false;
            entry.stat = None;
            entry.blocks.clone()
        };

        let mut still_referenced = HashSet::new();
        for folder in self.folders.values() {
            for entry in folder.entries.values() {
                if entry.materialized && !entry.deleted {
                    for b in &entry.blocks {
                        still_referenced.insert(b.as_str());
                    }
                }
            }
        }

        let mut evicted = 0;
        for hash in blocks_to_check {
            if !still_referenced.contains(hash.as_str()) && self.blocks.remove(&hash).is_some() {
                evicted += 1;
            }
        }

        Ok(evicted)
    }

    /// Computes the [`MerkleIndex`] over all current entries in `folder_id`.
    pub fn merkle_index(&self, folder_id: &str) -> Result<MerkleIndex, SyncError> {
        let folder = self
            .folders
            .get(folder_id)
            .ok_or_else(|| SyncError::UnknownFolder(folder_id.to_string()))?;
        let merkle_entries: Vec<MerkleEntry> = folder
            .entries
            .values()
            .map(|e| MerkleEntry {
                path: e.path.clone(),
                digest: e.merkle_digest(),
            })
            .collect();
        Ok(MerkleIndex::from_entries(
            self.bucket_count,
            &merkle_entries,
        ))
    }

    /// Reconciles `folder_id` on `self` against `remote` using Merkle bucket diffing and vector clocks.
    pub fn reconcile_with_peer(
        &mut self,
        folder_id: &str,
        remote: &Self,
    ) -> Result<Vec<ReconcileAction>, SyncError> {
        if !self.folders.contains_key(folder_id) {
            self.folders
                .insert(folder_id.to_string(), FolderState::default());
        }
        let remote_folder = remote
            .folders
            .get(folder_id)
            .ok_or_else(|| SyncError::UnknownFolder(folder_id.to_string()))?;

        let local_idx = self.merkle_index(folder_id)?;
        let remote_idx = remote.merkle_index(folder_id)?;
        let dirty_buckets: HashSet<usize> =
            local_idx.diff_buckets(&remote_idx).into_iter().collect();

        if dirty_buckets.is_empty() {
            return Ok(Vec::new());
        }

        let folder_config = self.folders[folder_id].config.clone();
        let mut actions = Vec::new();
        let remote_dirty_paths: Vec<String> = remote_folder
            .entries
            .keys()
            .filter(|path| {
                let b = MerkleIndex::bucket_for_path(path, self.bucket_count);
                dirty_buckets.contains(&b)
            })
            .cloned()
            .collect();

        for path in remote_dirty_paths {
            let remote_entry = &remote_folder.entries[&path];
            let local_existing = self.folders[folder_id].entries.get(&path).cloned();

            match local_existing {
                None => {
                    let accepted = self.accept_remote_entry(
                        folder_id,
                        remote,
                        remote_entry,
                        &folder_config,
                        None,
                    )?;
                    self.folders
                        .get_mut(folder_id)
                        .expect("folder exists")
                        .entries
                        .insert(path.clone(), accepted);
                    if remote_entry.deleted {
                        actions.push(ReconcileAction::DeletedFromRemote(path));
                    } else {
                        actions.push(ReconcileAction::UpdatedFromRemote(path));
                    }
                }
                Some(local_entry) => match local_entry.vclock.compare(&remote_entry.vclock) {
                    OrderingRelation::Equal | OrderingRelation::After => {
                        actions.push(ReconcileAction::KeptLocal(path));
                    }
                    OrderingRelation::Before => {
                        let updated = self.accept_remote_entry(
                            folder_id,
                            remote,
                            remote_entry,
                            &folder_config,
                            Some(&local_entry.vclock),
                        )?;
                        self.folders
                            .get_mut(folder_id)
                            .expect("folder exists")
                            .entries
                            .insert(path.clone(), updated);
                        if remote_entry.deleted {
                            actions.push(ReconcileAction::DeletedFromRemote(path));
                        } else {
                            actions.push(ReconcileAction::UpdatedFromRemote(path));
                        }
                    }
                    OrderingRelation::Concurrent => {
                        let remote_wins = remote_entry.modified_by > local_entry.modified_by;
                        let (winner, loser) = if remote_wins {
                            let accepted_remote = self.accept_remote_entry(
                                folder_id,
                                remote,
                                remote_entry,
                                &folder_config,
                                None,
                            )?;
                            (accepted_remote, local_entry)
                        } else {
                            let accepted_remote = self.accept_remote_entry(
                                folder_id,
                                remote,
                                remote_entry,
                                &folder_config,
                                None,
                            )?;
                            (local_entry, accepted_remote)
                        };

                        let mut merged_clock = winner.vclock.clone();
                        merged_clock.merge(&loser.vclock);

                        let mut canonical_entry = winner;
                        canonical_entry.vclock = merged_clock;
                        canonical_entry.stat = None;

                        let conflict_copy = format!("{}.ozma-conflict-{}", path, loser.modified_by);
                        let mut conflict_entry = loser;
                        conflict_entry.path = conflict_copy.clone();
                        conflict_entry.stat = None;

                        let entries = &mut self
                            .folders
                            .get_mut(folder_id)
                            .expect("folder exists")
                            .entries;
                        entries.insert(path.clone(), canonical_entry);
                        entries.insert(conflict_copy.clone(), conflict_entry);

                        actions.push(ReconcileAction::Conflict {
                            canonical: path,
                            conflict_copy,
                        });
                    }
                },
            }
        }

        Ok(actions)
    }

    fn accept_remote_entry(
        &mut self,
        folder_id: &str,
        remote: &Self,
        remote_entry: &FileEntry,
        config: &FolderConfig,
        merge_clock: Option<&VectorClock>,
    ) -> Result<FileEntry, SyncError> {
        let mut accepted = remote_entry.clone();
        if let Some(clock) = merge_clock {
            accepted.vclock.merge(clock);
        }
        accepted.stat = None;

        if !accepted.source_peers.contains(&remote.peer_id) {
            accepted.source_peers.push(remote.peer_id.clone());
        }
        if accepted.remote_ref.is_none() {
            accepted.remote_ref = Some(format!(
                "ozma://{}/{}/{}",
                remote.peer_id, folder_id, accepted.path
            ));
        }

        let defer_materialization = config.virtual_mode
            || accepted.deleted
            || (config.semantic_auto_policy
                && matches!(
                    accepted.file_class,
                    FileClass::PublicHashAsset | FileClass::LargeReference
                ));

        if defer_materialization {
            accepted.materialized = false;
        } else {
            self.pull_blocks_from(remote, &accepted.blocks)?;
            accepted.materialized = true;
        }

        Ok(accepted)
    }

    fn ingest_bytes(&mut self, raw: &[u8]) -> Result<(Vec<String>, String), SyncError> {
        let chunks = chunk_bytes(raw, self.chunk_params);
        let mut block_hashes = Vec::with_capacity(chunks.len());

        for chunk in chunks {
            let hex = blake3_hex(chunk);
            if !self.blocks.contains_key(&hex) {
                let compressed = compress_block(chunk, self.compression_level)?;
                self.blocks.insert(hex.clone(), compressed);
            }
            block_hashes.push(hex);
        }

        let content_hash = blake3_hex(raw);
        Ok((block_hashes, content_hash))
    }

    fn pull_blocks_from(
        &mut self,
        remote: &Self,
        block_hashes: &[String],
    ) -> Result<(), SyncError> {
        for hash in block_hashes {
            if self.blocks.contains_key(hash) {
                continue;
            }
            let compressed = remote
                .blocks
                .get(hash)
                .ok_or_else(|| SyncError::MissingBlock(hash.clone()))?;
            let _ = decompress_block(compressed, hash)?;
            self.blocks.insert(hash.clone(), compressed.clone());
        }
        Ok(())
    }
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<(), SyncError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_files(root, &path, out)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| SyncError::Io(std::io::Error::other(e)))?;
            let posix = rel.to_string_lossy().replace('\\', "/");
            out.push(posix);
        }
    }
    Ok(())
}
