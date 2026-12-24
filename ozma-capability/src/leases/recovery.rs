// SPDX-License-Identifier: AGPL-3.0-only
//! Private, single-writer evidence for generation-based storage readmission.

use super::{write_atomic, Grant, Holder, LeaseTable, StorageMarker, EPOCH_FILE, MARKER_FILE};
use crate::host::{LeaseHolder, LeaseResolver, LeaseRestoreSource};
use crate::manifest::{Lease, LeaseKind, LeaseUse, Overlap};
use crate::wire::MAX_GENERATION;
use crate::{Fault, FaultError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const FILE: &str = "storage-leases.json";
const LIMIT: u64 = 1 << 20;

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    format: u8,
    capability: String,
    generation: u64,
    retired: bool,
    entries: Vec<Entry>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Entry {
    request: Lease,
    key_name: String,
    directory: PathBuf,
    device: u64,
    inode: u64,
    marker: StorageMarker,
}

fn valid_marker(marker: &StorageMarker, capability: &str, resource: &str, holder: &str) -> bool {
    marker.capability == capability
        && marker.resource == resource
        && marker.holder == holder
        && (1..=MAX_GENERATION).contains(&marker.epoch)
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unverified storage lease evidence",
    )
}

fn owned(meta: &fs::Metadata) -> bool {
    // SAFETY: geteuid has no preconditions.
    meta.uid() == unsafe { libc::geteuid() }
}

fn directory(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir()
        || !owned(&meta)
        || meta.mode() & 0o022 != 0
        || fs::canonicalize(path)?.as_os_str() != path.as_os_str()
    {
        return Err(invalid());
    }
    Ok(meta)
}

fn private_file(path: &Path) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || !owned(&meta) || meta.nlink() != 1 || meta.mode() & 0o7777 != 0o600 {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    if file.take(LIMIT + 1).read_to_end(&mut bytes)? as u64 > LIMIT {
        return Err(invalid());
    }
    Ok(bytes)
}

/// One fixed exclusive storage set in a dedicated, pre-existing 0700 core
/// directory. The caller holds the workload-state lock, serializes transitions
/// and supplies the same deterministic core policy as `TableLeases`. Keep the
/// directory and its ancestors outside worker control. See storage-recovery.md.
#[derive(Clone)]
pub struct StorageEvidence {
    state: PathBuf,
    capability: String,
    resolver: Arc<LeaseResolver>,
}

impl StorageEvidence {
    pub fn new(
        state: PathBuf,
        capability: String,
        resolver: Arc<LeaseResolver>,
    ) -> io::Result<Self> {
        let store = Self {
            state,
            capability,
            resolver,
        };
        store.check_state()?;
        Ok(store)
    }

    fn check_state(&self) -> io::Result<()> {
        if self.capability.is_empty() || directory(&self.state)?.mode() & 0o7777 != 0o700 {
            return Err(invalid());
        }
        Ok(())
    }

    fn read(&self) -> io::Result<Snapshot> {
        self.check_state()?;
        let data = private_file(&self.state.join(FILE))?;
        let snapshot: Snapshot = serde_json::from_slice(&data)?;
        if snapshot.format != 1
            || snapshot.capability != self.capability
            || !(1..=MAX_GENERATION).contains(&snapshot.generation)
            || snapshot.entries.is_empty()
        {
            return Err(invalid());
        }
        // A retired predecessor's disk markers may already belong to its
        // successor. Check its internal bindings before trusting its epochs.
        let holder = format!("g{}", snapshot.generation);
        for entry in &snapshot.entries {
            if !valid_marker(
                &entry.marker,
                &snapshot.capability,
                &entry.request.id,
                &holder,
            ) {
                return Err(invalid());
            }
        }
        Ok(snapshot)
    }

    fn publish(&self, snapshot: &Snapshot) -> io::Result<()> {
        let data = serde_json::to_vec(snapshot)?;
        if data.len() as u64 > LIMIT {
            return Err(invalid());
        }
        write_atomic(&self.state, FILE, &data)
    }

    // Resolve only trusted current policy. Never open a path from the snapshot.
    fn observe(&self, h: &LeaseHolder<'_>) -> io::Result<(Snapshot, Vec<(String, Grant)>)> {
        self.check_state()?;
        if h.capability != self.capability
            || h.manifest.id != self.capability
            || !(1..=MAX_GENERATION).contains(&h.generation)
            || h.manifest.resources.is_empty()
        {
            return Err(invalid());
        }
        let holder = Holder::new(h.capability, format!("g{}", h.generation));
        let mut ids = BTreeSet::new();
        let mut keys = BTreeSet::new();
        let mut dirs = BTreeSet::new();
        let mut entries: Vec<Entry> = Vec::new();
        let mut grants = Vec::new();
        for lease in &h.manifest.resources {
            if lease.kind != LeaseKind::Storage
                || lease.use_ != LeaseUse::Exclusive
                || lease.overlap() != Overlap::Forbid
                || !ids.insert(&lease.id)
            {
                return Err(invalid());
            }
            let (key, wire) = (self.resolver)(h.manifest, lease).map_err(|_| invalid())?;
            if key.kind != lease.kind.into()
                || key.name.is_empty()
                || !keys.insert(key.clone())
                || wire.kind != lease.kind
                || wire.id != lease.id
            {
                return Err(invalid());
            }
            let dir = PathBuf::from(wire.path.ok_or_else(invalid)?);
            let meta = directory(&dir)?;
            if dir.starts_with(&self.state)
                || self.state.starts_with(&dir)
                || !dirs.insert((meta.dev(), meta.ino()))
                || entries.iter().any(|prior| {
                    dir.starts_with(&prior.directory) || prior.directory.starts_with(&dir)
                })
            {
                return Err(invalid());
            }
            let marker: StorageMarker =
                serde_json::from_slice(&private_file(&dir.join(MARKER_FILE))?)?;
            if !valid_marker(&marker, &self.capability, &lease.id, &holder.instance)
                || private_file(&dir.join(EPOCH_FILE))? != marker.epoch.to_string().as_bytes()
            {
                return Err(invalid());
            }
            entries.push(Entry {
                request: lease.clone(),
                key_name: key.name.clone(),
                directory: dir,
                device: meta.dev(),
                inode: meta.ino(),
                marker: marker.clone(),
            });
            grants.push((
                lease.id.clone(),
                Grant {
                    key,
                    holder: holder.clone(),
                    use_: lease.use_,
                    epoch: marker.epoch,
                },
            ));
        }
        entries.sort_by(|a, b| a.request.id.cmp(&b.request.id));
        Ok((
            Snapshot {
                format: 1,
                capability: self.capability.clone(),
                generation: h.generation,
                retired: false,
                entries,
            },
            grants,
        ))
    }

    /// Only for newly provisioned storage with no prior ownership history.
    /// Call after granting and installing both markers, before allowing service.
    pub fn initialize(&self, table: &LeaseTable, h: &LeaseHolder<'_>) -> io::Result<()> {
        self.check_state()?;
        match fs::symlink_metadata(self.state.join(FILE)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
            Ok(_) => return Err(invalid()),
        }
        self.publish(&self.current(table, h)?)
    }

    fn current(&self, table: &LeaseTable, h: &LeaseHolder<'_>) -> io::Result<Snapshot> {
        let (next, grants) = self.observe(h)?;
        let slots = table.lock();
        for (_, grant) in grants {
            let slot = slots.get(&grant.key).ok_or_else(invalid)?;
            if slot.use_ != Some(LeaseUse::Exclusive)
                || slot.epoch != grant.epoch
                || slot.holders.len() != 1
                || !slot.holders.contains(&grant.holder)
            {
                return Err(invalid());
            }
        }
        Ok(next)
    }

    /// A successor requires a retired predecessor and strictly newer epochs.
    pub fn record(&self, table: &LeaseTable, h: &LeaseHolder<'_>) -> io::Result<()> {
        let next = self.current(table, h)?;
        let old = self.read()?;
        if old == next {
            return fs::File::open(&self.state)?.sync_all();
        }
        if !old.retired
            || old.generation >= next.generation
            || old.entries.len() != next.entries.len()
        {
            return Err(invalid());
        }
        for (a, b) in old.entries.iter().zip(&next.entries) {
            if a.request != b.request
                || a.key_name != b.key_name
                || a.directory != b.directory
                || a.device != b.device
                || a.inode != b.inode
                || a.marker.epoch >= b.marker.epoch
            {
                return Err(invalid());
            }
        }
        self.publish(&next)
    }

    /// Durably disable readmission before release/fence. Does not stop a writer.
    pub fn retire(&self, generation: u64) -> io::Result<()> {
        let mut snapshot = self.read()?;
        if snapshot.generation != generation {
            return Err(invalid());
        }
        snapshot.retired = true;
        self.publish(&snapshot)
    }

    /// Pin to the live generation independently established by the workload
    /// journal. Install with `TableLeases::with_restore_source`.
    pub fn restore_source(&self, generation: u64) -> Box<LeaseRestoreSource> {
        let store = self.clone();
        Box::new(move |h| {
            let conflict = || FaultError::new(Fault::Conflict, "unverified storage lease evidence");
            if h.generation != generation {
                return Err(conflict());
            }
            let saved = store.read().map_err(|_| conflict())?;
            if saved.retired || saved.generation != generation {
                return Err(conflict());
            }
            let (observed, grants) = store.observe(h).map_err(|_| conflict())?;
            if saved != observed {
                return Err(conflict());
            }
            Ok(grants)
        })
    }
}
