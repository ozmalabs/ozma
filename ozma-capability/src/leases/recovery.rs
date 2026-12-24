// SPDX-License-Identifier: AGPL-3.0-only
//! Private, single-writer evidence for generation-based storage readmission.

use super::{
    write_atomic, Grant, Holder, LeaseTable, ResourceKey, StorageMarker, EPOCH_FILE, MARKER_FILE,
};
use crate::host::{LeaseHolder, LeaseProvider, LeaseResolver, LeaseRestoreSource};
use crate::manifest::{Lease, LeaseKind, LeaseUse, Overlap};
use crate::wire::{check_lease_grants_at, LeaseGrant, MAX_GENERATION};
use crate::{Fault, FaultError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const FILE: &str = "storage-leases.json";
const LIMIT: u64 = 1 << 20;

/// Workload manager's independently established starting condition.
pub enum StorageStart {
    /// Explicit first provisioning. Snapshot and both markers must be absent.
    Provision,
    /// Recover only this authenticated surviving generation.
    Readmit(u64),
    /// Continue from a retired, intact predecessor after fencing its writer.
    Retired,
}

enum State {
    Ready(StorageStart),
    Owned { saved: Snapshot, retiring: bool },
    Blocked,
}

/// Opt-in provider for one fixed storage set. Serializes synchronous publication
/// and retirement. The manager must still hold its external state lock.
pub struct DurableStorageLeases {
    store: StorageEvidence,
    table: LeaseTable,
    state: Mutex<State>,
}

fn conflict() -> FaultError {
    FaultError::new(
        Fault::Conflict,
        "storage ownership could not be verified or persisted",
    )
}

impl DurableStorageLeases {
    pub fn new(table: LeaseTable, store: StorageEvidence, start: StorageStart) -> Self {
        Self {
            table,
            store,
            state: Mutex::new(State::Ready(start)),
        }
    }

    fn predecessor(
        &self,
        h: &LeaseHolder<'_>,
        bindings: &[Binding],
        start: &StorageStart,
    ) -> io::Result<Vec<u64>> {
        match start {
            StorageStart::Readmit(_) => Err(invalid()),
            StorageStart::Provision => {
                let absent = |path| match fs::symlink_metadata(path) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    _ => Err(invalid()),
                };
                absent(self.store.state.join(FILE))?;
                for b in bindings {
                    absent(b.directory.join(EPOCH_FILE))?;
                    absent(b.directory.join(MARKER_FILE))?;
                }
                Ok(vec![0; bindings.len()])
            }
            StorageStart::Retired => {
                let old = self.store.read()?;
                if !old.retired || old.generation >= h.generation {
                    return Err(invalid());
                }
                let prior = LeaseHolder {
                    generation: old.generation,
                    ..*h
                };
                let (mut observed, grants) = self.store.inspect(&prior, bindings)?;
                observed.retired = true;
                if observed != old {
                    return Err(invalid());
                }
                Ok(grants.into_iter().map(|(_, g)| g.epoch).collect())
            }
        }
    }

    fn retire(&self, capability: &str, generation: u64) -> Result<(), FaultError> {
        if capability != self.store.capability {
            return Ok(());
        }
        let mut state = self.state.lock().map_err(|_| conflict())?;
        let State::Owned { saved, retiring } = &mut *state else {
            return Ok(());
        };
        if saved.generation != generation {
            return Ok(());
        }
        *retiring = true;
        // Retain the reservation on error. Never release_all: rollback also
        // runs for tickets whose grant/restore failed and for stale handles.
        if self.store.read().map_err(|_| conflict())? != *saved {
            return Err(conflict());
        }
        self.store.retire(generation).map_err(|_| conflict())?;
        let holder = Holder::new(capability, format!("g{generation}"));
        let mut slots = self.table.lock();
        for entry in &saved.entries {
            let key = ResourceKey::new(LeaseKind::Storage, &entry.key_name);
            if let Some(slot) = slots.get_mut(&key) {
                if slot.epoch == entry.marker.epoch {
                    slot.holders.remove(&holder);
                }
            }
        }
        *state = State::Ready(StorageStart::Retired);
        Ok(())
    }
}

impl LeaseProvider for DurableStorageLeases {
    fn grant(&self, h: &LeaseHolder<'_>, overlap: bool) -> Result<Vec<LeaseGrant>, FaultError> {
        if overlap || h.minor == 0 {
            return Err(conflict());
        }
        let mut state = self.state.lock().map_err(|_| conflict())?;
        let State::Ready(start) = &*state else {
            return Err(conflict());
        };
        let bindings = self.store.resolve(h).map_err(|_| conflict())?;
        let floors = self
            .predecessor(h, &bindings, start)
            .map_err(|_| conflict())?;
        // Hold the table across the commit so no competing grant can race the
        // vacancy checks. Do not invoke resolver callbacks under this lock.
        let mut slots = self.table.lock();
        let mut wires = Vec::new();
        for (b, floor) in bindings.iter().zip(floors) {
            let slot = slots.get(&b.key);
            if slot.is_some_and(|s| !s.holders.is_empty()) {
                return Err(conflict());
            }
            let epoch = floor.max(slot.map_or(0, |s| s.epoch));
            if epoch >= MAX_GENERATION {
                return Err(conflict());
            }
            let mut wire = b.wire.clone();
            wire.epoch = Some(epoch + 1);
            wires.push(wire);
        }
        check_lease_grants_at(h.manifest, Some(&wires), h.minor)?;
        // A partial disk update needs reconciliation, never automatic retry.
        *state = State::Blocked;
        let holder = Holder::new(h.capability, format!("g{}", h.generation));
        for (b, wire) in bindings.iter().zip(&wires) {
            StorageMarker {
                capability: h.capability.into(),
                resource: wire.id.clone(),
                holder: holder.instance.clone(),
                epoch: wire.epoch.ok_or_else(conflict)?,
            }
            .write(&b.directory)
            .map_err(|_| conflict())?;
        }
        let (next, grants) = self.store.inspect(h, &bindings).map_err(|_| conflict())?;
        if grants
            .iter()
            .zip(&wires)
            .any(|((_, g), w)| Some(g.epoch) != w.epoch)
        {
            return Err(conflict());
        }
        self.store.publish(&next).map_err(|_| conflict())?;
        if self.store.read().map_err(|_| conflict())? != next {
            return Err(conflict());
        }
        for (_, g) in grants {
            let slot = slots.entry(g.key).or_default();
            slot.use_ = Some(g.use_);
            slot.epoch = g.epoch;
            slot.holders.insert(g.holder);
        }
        *state = State::Owned {
            saved: next,
            retiring: false,
        };
        Ok(wires)
    }

    fn requires_vacant_handoff_on_readmit(&self) -> bool {
        true
    }

    fn restore(&self, h: &LeaseHolder<'_>) -> Result<(), FaultError> {
        let mut state = self.state.lock().map_err(|_| conflict())?;
        if h.minor == 0
            || !matches!(&*state, State::Ready(StorageStart::Readmit(g)) if *g == h.generation)
        {
            return Err(conflict());
        }
        let (saved, grants) = self.store.verified(h).map_err(|_| conflict())?;
        self.table
            .restore_verified(&grants.into_iter().map(|(_, g)| g).collect::<Vec<_>>())?;
        *state = State::Owned {
            saved,
            retiring: false,
        };
        Ok(())
    }

    fn before_serve(&self, h: &LeaseHolder<'_>) -> Result<(), FaultError> {
        let state = self.state.lock().map_err(|_| conflict())?;
        let State::Owned {
            saved,
            retiring: false,
        } = &*state
        else {
            return Err(conflict());
        };
        if self.store.read().map_err(|_| conflict())? != *saved
            || self.store.current(&self.table, h).map_err(|_| conflict())? != *saved
        {
            return Err(conflict());
        }
        Ok(())
    }

    fn finish(&self, capability: &str, generation: u64, _answered: bool) -> Result<(), FaultError> {
        self.retire(capability, generation)
    }

    fn release(&self, capability: &str, generation: u64) {
        if let Err(e) = self.retire(capability, generation) {
            tracing::error!(capability, generation, %e, "storage retirement failed; retaining leases");
        }
    }
}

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

struct Binding {
    key: ResourceKey,
    wire: LeaseGrant,
    directory: PathBuf,
    device: u64,
    inode: u64,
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
    fn resolve(&self, h: &LeaseHolder<'_>) -> io::Result<Vec<Binding>> {
        self.check_state()?;
        if h.capability != self.capability
            || h.manifest.id != self.capability
            || !(1..=MAX_GENERATION).contains(&h.generation)
            || h.manifest.resources.is_empty()
        {
            return Err(invalid());
        }
        let mut ids = BTreeSet::new();
        let mut keys = BTreeSet::new();
        let mut dirs = BTreeSet::new();
        let mut entries: Vec<Binding> = Vec::new();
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
            let dir = PathBuf::from(wire.path.as_ref().ok_or_else(invalid)?);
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
            entries.push(Binding {
                key,
                wire,
                directory: dir,
                device: meta.dev(),
                inode: meta.ino(),
            });
        }
        Ok(entries)
    }

    fn observe(&self, h: &LeaseHolder<'_>) -> io::Result<(Snapshot, Vec<(String, Grant)>)> {
        self.inspect(h, &self.resolve(h)?)
    }

    fn inspect(
        &self,
        h: &LeaseHolder<'_>,
        bindings: &[Binding],
    ) -> io::Result<(Snapshot, Vec<(String, Grant)>)> {
        let holder = Holder::new(h.capability, format!("g{}", h.generation));
        let mut entries = Vec::new();
        let mut grants = Vec::new();
        for (lease, binding) in h.manifest.resources.iter().zip(bindings) {
            let dir = &binding.directory;
            let marker: StorageMarker =
                serde_json::from_slice(&private_file(&dir.join(MARKER_FILE))?)?;
            if !valid_marker(&marker, &self.capability, &lease.id, &holder.instance)
                || private_file(&dir.join(EPOCH_FILE))? != marker.epoch.to_string().as_bytes()
            {
                return Err(invalid());
            }
            entries.push(Entry {
                request: lease.clone(),
                key_name: binding.key.name.clone(),
                directory: dir.clone(),
                device: binding.device,
                inode: binding.inode,
                marker: marker.clone(),
            });
            grants.push((
                lease.id.clone(),
                Grant {
                    key: binding.key.clone(),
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

    fn verified(&self, h: &LeaseHolder<'_>) -> io::Result<(Snapshot, Vec<(String, Grant)>)> {
        let saved = self.read()?;
        if saved.retired || saved.generation != h.generation {
            return Err(invalid());
        }
        let (observed, grants) = self.observe(h)?;
        if saved != observed {
            return Err(invalid());
        }
        Ok((saved, grants))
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
            let (_, grants) = store.verified(h).map_err(|_| conflict())?;
            Ok(grants)
        })
    }
}
