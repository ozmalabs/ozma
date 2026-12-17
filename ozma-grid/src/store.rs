// SPDX-License-Identifier: AGPL-3.0-only
//! `grid_state.json` in the leased storage directory, in the legacy format
//! (`GridService._save` / `_load`), so the legacy, Python and Rust
//! implementations hand the same state to each other.
//!
//! Format: `{"desks": {key: desk}, "claims": {key: claim}, "feeds": {key:
//! feed}}`, indented by two spaces, written to `grid_state.tmp` with mode
//! 0600 and renamed over `grid_state.json`. Differences from Python's
//! writer: non-ASCII text is written as UTF-8 rather than `\uXXXX` escapes
//! (both are the same JSON), and the file and directory are fsynced.
//!
//! Every write first checks the lease marker (see [`crate::leases`]): if
//! the epoch is no longer the one this owner started with, the write is
//! refused and nothing changes on disk.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::leases::LeaseMarker;
use crate::ordered::J;

pub const STATE_FILE: &str = "grid_state.json";
pub const TMP_FILE: &str = "grid_state.tmp";

/// Write `bytes` to `dir/name` atomically with mode 0600.
pub fn write_atomic(dir: &Path, name: &str, bytes: &[u8], sync: bool) -> std::io::Result<()> {
    let tmp = dir.join(format!(".{name}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(bytes)?;
    if sync {
        f.sync_all()?;
    }
    drop(f);
    std::fs::rename(&tmp, dir.join(name))?;
    if sync {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

#[derive(Debug)]
pub enum StoreError {
    /// The lease marker names another epoch or holder: this owner is fenced.
    Fenced(String),
    Io(std::io::Error),
}

impl std::error::Error for StoreError {}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Fenced(why) => write!(f, "storage lease lost: {why}"),
            StoreError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// The leased directory and the epoch this owner holds.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
    marker: LeaseMarker,
}

impl Store {
    /// Open the leased directory: the marker must exist (the core wrote it
    /// before starting this owner); its epoch is the one held from now on.
    pub fn open(dir: &Path, holder: &str) -> Result<Self, StoreError> {
        let marker = LeaseMarker::read(dir)?;
        if marker.holder != holder {
            return Err(StoreError::Fenced(format!(
                "the lease is held by {} (epoch {}), not {holder}",
                marker.holder, marker.epoch
            )));
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            marker,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn epoch(&self) -> u64 {
        self.marker.epoch
    }

    /// The raw state document, or `None` when there is no state file.
    pub fn load(&self) -> std::io::Result<Option<Vec<u8>>> {
        match std::fs::read(self.dir.join(STATE_FILE)) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Check the lease, then write `{"desks", "claims", "feeds"}`.
    pub fn save(&self, desks: J, claims: J, feeds: J) -> Result<(), StoreError> {
        self.check()?;
        let doc = J::obj(vec![("desks", desks), ("claims", claims), ("feeds", feeds)]);
        let text = serde_json::to_vec_pretty(&doc).map_err(std::io::Error::other)?;
        std::fs::create_dir_all(&self.dir)?;
        // As GridService._save: grid_state.tmp, chmod 0600, rename.
        let tmp = self.dir.join(TMP_FILE);
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&text)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, self.dir.join(STATE_FILE))?;
        std::fs::File::open(&self.dir)?.sync_all()?;
        Ok(())
    }

    /// Whether this owner still holds the lease.
    pub fn check(&self) -> Result<(), StoreError> {
        let now = LeaseMarker::read(&self.dir)?;
        if now != self.marker {
            return Err(StoreError::Fenced(format!(
                "held epoch {} as {}, marker now epoch {} for {}",
                self.marker.epoch, self.marker.holder, now.epoch, now.holder
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(holder: &str, epoch: u64) -> LeaseMarker {
        LeaseMarker {
            capability: "grid".into(),
            resource: "state".into(),
            holder: holder.into(),
            epoch,
        }
    }

    #[test]
    fn fenced_owner_cannot_write() {
        let dir = tempfile::tempdir().unwrap();
        marker("rust", 3).write(dir.path()).unwrap();
        let store = Store::open(dir.path(), "rust").unwrap();
        store.save(J::O(vec![]), J::O(vec![]), J::O(vec![])).unwrap();
        let first = std::fs::read(dir.path().join(STATE_FILE)).unwrap();
        // The core moves the lease to the next owner.
        marker("python", 4).write(dir.path()).unwrap();
        let desks = J::O(vec![("d".into(), J::V(serde_json::Value::Null))]);
        assert!(matches!(store.save(desks, J::O(vec![]), J::O(vec![])), Err(StoreError::Fenced(_))));
        assert_eq!(std::fs::read(dir.path().join(STATE_FILE)).unwrap(), first);
        assert!(matches!(Store::open(dir.path(), "rust"), Err(StoreError::Fenced(_))));
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join(STATE_FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn no_marker_no_store() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(Store::open(dir.path(), "rust"), Err(StoreError::Io(_))));
    }
}
