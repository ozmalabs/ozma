// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Deduplicated snapshot backup, Files-On-Demand placeholder VFS, and share links (Pillar 5).

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::fastcdc::{chunk_bytes, ChunkParams};
use crate::hash::{blake3_hex, compress_block, decompress_block};
use crate::SyncError;

/// Hydration state for Files-On-Demand / placeholder VFS files (OneDrive/Syncthing intent).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceholderState {
    OnlineOnly,
    Hydrated,
    PinnedOffline,
}

/// Virtual/on-demand file stub tracked by the mesh sync engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualFileStub {
    pub path: String,
    pub size_bytes: u64,
    pub chunk_hashes: Vec<String>,
    pub state: PlaceholderState,
}

/// A single file entry recorded inside a deduplicated [`SnapshotManifest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotFileEntry {
    pub path: String,
    pub size_bytes: u64,
    pub chunk_hashes: Vec<String>,
}

/// Immutable content-addressed backup snapshot manifest (Borg/Restic intent).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub id: String,
    pub parent_id: Option<String>,
    pub created_unix_ms: u64,
    pub root_path: String,
    pub files: Vec<SnapshotFileEntry>,
    pub total_raw_bytes: u64,
    pub total_unique_bytes: u64,
    pub merkle_root: String,
}

/// Public or scoped file-sharing link descriptor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareLinkSpec {
    pub token: String,
    pub path: String,
    pub expires_unix_ms: u64,
    pub read_only: bool,
}

impl ShareLinkSpec {
    /// Return `true` if the link is still valid at `now_unix_ms`.
    #[must_use]
    pub const fn is_valid_at(&self, now_unix_ms: u64) -> bool {
        self.expires_unix_ms == 0 || now_unix_ms <= self.expires_unix_ms
    }
}

/// Content-addressed BLAKE3 + Zstd deduplicated chunk store.
#[derive(Default)]
pub struct BackupChunkStore {
    chunks: HashMap<String, Vec<u8>>,
}

impl BackupChunkStore {
    /// Create an empty chunk store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of unique compressed chunks stored.
    #[must_use]
    pub fn unique_chunks(&self) -> usize {
        self.chunks.len()
    }

    /// Snapshot an in-memory map of `(relative_path -> bytes)` into a deduplicated [`SnapshotManifest`].
    pub fn create_snapshot(
        &mut self,
        id: &str,
        parent_id: Option<&str>,
        root_path: &str,
        created_unix_ms: u64,
        inputs: &BTreeMap<String, Vec<u8>>,
    ) -> Result<SnapshotManifest, SyncError> {
        let mut files = Vec::with_capacity(inputs.len());
        let mut total_raw = 0_u64;
        let mut unique_bytes = 0_u64;
        let mut root_hasher_input = String::new();
        let params = ChunkParams::default();

        for (path, data) in inputs {
            total_raw += data.len() as u64;
            let raw_chunks = chunk_bytes(data, params);
            let mut hashes = Vec::with_capacity(raw_chunks.len());
            for raw_chunk in raw_chunks {
                let digest = blake3_hex(raw_chunk);
                if !self.chunks.contains_key(&digest) {
                    let compressed = compress_block(raw_chunk, 3)?;
                    unique_bytes += compressed.len() as u64;
                    self.chunks.insert(digest.clone(), compressed);
                }
                root_hasher_input.push_str(&digest);
                hashes.push(digest);
            }
            files.push(SnapshotFileEntry {
                path: path.clone(),
                size_bytes: data.len() as u64,
                chunk_hashes: hashes,
            });
        }

        let merkle_root = blake3_hex(root_hasher_input.as_bytes());
        Ok(SnapshotManifest {
            id: id.to_owned(),
            parent_id: parent_id.map(str::to_owned),
            created_unix_ms,
            root_path: root_path.to_owned(),
            files,
            total_raw_bytes: total_raw,
            total_unique_bytes: unique_bytes,
            merkle_root,
        })
    }

    /// Restore a file's bytes from its chunk hashes (also used for on-demand placeholder hydration).
    pub fn restore_file(&self, entry: &SnapshotFileEntry) -> Result<Vec<u8>, SyncError> {
        let mut out = Vec::with_capacity(entry.size_bytes as usize);
        for hash in &entry.chunk_hashes {
            let compressed = self
                .chunks
                .get(hash)
                .ok_or_else(|| SyncError::MissingBlock(hash.clone()))?;
            let raw = decompress_block(compressed, hash)?;
            out.extend_from_slice(&raw);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicated_snapshot_restore_and_placeholder_vfs() {
        let mut store = BackupChunkStore::new();
        let payload = vec![0x41_u8; 64 * 1024];
        let mut tree1 = BTreeMap::new();
        tree1.insert("docs/a.bin".to_owned(), payload.clone());
        tree1.insert("docs/b.bin".to_owned(), payload.clone());

        let snap1 = store
            .create_snapshot("snap-1", None, "/home/matt", 1_700_000_000_000, &tree1)
            .expect("snap1");
        assert_eq!(snap1.total_raw_bytes, 128 * 1024);
        // Second identical file deduplicates completely
        assert!(snap1.total_unique_bytes < snap1.total_raw_bytes);

        let restored = store.restore_file(&snap1.files[0]).expect("restore");
        assert_eq!(restored, payload);

        let mut stub = VirtualFileStub {
            path: "docs/a.bin".to_owned(),
            size_bytes: snap1.files[0].size_bytes,
            chunk_hashes: snap1.files[0].chunk_hashes.clone(),
            state: PlaceholderState::OnlineOnly,
        };
        assert_eq!(stub.state, PlaceholderState::OnlineOnly);
        stub.state = PlaceholderState::Hydrated;
        assert_eq!(stub.state, PlaceholderState::Hydrated);

        let link = ShareLinkSpec {
            token: "tok-123".to_owned(),
            path: "docs/a.bin".to_owned(),
            expires_unix_ms: 2_000_000_000_000,
            read_only: true,
        };
        assert!(link.is_valid_at(1_800_000_000_000));
        assert!(!link.is_valid_at(2_100_000_000_000));
    }
}
