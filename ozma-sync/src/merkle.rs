//! Deterministic Merkle bucket index for logarithmic peer diffing.

use serde::{Deserialize, Serialize};

/// Canonical entry summarized inside a [`MerkleIndex`] bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MerkleEntry {
    /// Relative POSIX path of the entry.
    pub path: String,
    /// Deterministic state digest (content hash, tombstone flag, and vector clock).
    pub digest: String,
}

/// Fixed-bucket Merkle index partitioning entries deterministically by path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MerkleIndex {
    bucket_count: usize,
    buckets: Vec<String>,
    root: String,
}

impl MerkleIndex {
    /// Builds a [`MerkleIndex`] with `bucket_count` buckets from `entries`.
    pub fn from_entries<'a, I>(bucket_count: usize, entries: I) -> Self
    where
        I: IntoIterator<Item = &'a MerkleEntry>,
    {
        let bucket_count = bucket_count.max(1);
        let mut grouped: Vec<Vec<&'a MerkleEntry>> = vec![Vec::new(); bucket_count];

        for entry in entries {
            let idx = Self::bucket_for_path(&entry.path, bucket_count);
            grouped[idx].push(entry);
        }

        let mut buckets = Vec::with_capacity(bucket_count);
        let mut root_hasher = blake3::Hasher::new();

        for mut group in grouped {
            group.sort_by(|a, b| a.path.cmp(&b.path));
            let mut hasher = blake3::Hasher::new();
            for entry in group {
                hasher.update(entry.path.as_bytes());
                hasher.update(b"\0");
                hasher.update(entry.digest.as_bytes());
                hasher.update(b"\n");
            }
            let bucket_hex = hasher.finalize().to_hex().to_string();
            root_hasher.update(bucket_hex.as_bytes());
            buckets.push(bucket_hex);
        }

        let root = root_hasher.finalize().to_hex().to_string();
        Self {
            bucket_count,
            buckets,
            root,
        }
    }

    /// Maps a relative path deterministically to a bucket index in `0..bucket_count`.
    pub fn bucket_for_path(path: &str, bucket_count: usize) -> usize {
        let bucket_count = bucket_count.max(1);
        let hash = blake3::hash(path.as_bytes());
        let bytes = hash.as_bytes();
        let val = u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        (val as usize) % bucket_count
    }

    /// Returns the number of buckets in this index.
    pub fn bucket_count(&self) -> usize {
        self.bucket_count
    }

    /// Returns the overall root BLAKE3 hash across all buckets.
    pub fn root_hash(&self) -> &str {
        &self.root
    }

    /// Returns the per-bucket BLAKE3 hashes in bucket order.
    pub fn bucket_hashes(&self) -> &[String] {
        &self.buckets
    }

    /// Returns the sorted indices of buckets whose hash differs from `remote`.
    pub fn diff_buckets(&self, remote: &Self) -> Vec<usize> {
        if self.bucket_count != remote.bucket_count {
            return (0..self.bucket_count.max(remote.bucket_count)).collect();
        }
        self.buckets
            .iter()
            .zip(remote.buckets.iter())
            .enumerate()
            .filter_map(|(idx, (a, b))| if a != b { Some(idx) } else { None })
            .collect()
    }
}
