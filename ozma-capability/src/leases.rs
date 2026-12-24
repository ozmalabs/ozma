// SPDX-License-Identifier: AGPL-3.0-only
//! Host lease table and storage fencing (controller plan node B6).
//!
//! The manifest declares lease requests (`resources`); the contract up to
//! ABI 1.0 has no record that grants one, and no fencing epoch. This module
//! is the host side the core needs before that lands (A4.4, ABI 1.1, adds
//! `leaseGrant` records with an `epoch` in lifecycle `register` and the
//! `overlap: forbid` hand-off):
//!
//! * [`LeaseTable`]: per host resource, exclusive or shared use, the current
//!   holders and a fencing epoch. An exclusive resource has at most one
//!   holder; every grant to a new holder, and every [`LeaseTable::hand_off`],
//!   increments its epoch. A shared resource has any number of holders and
//!   no epoch change.
//! * [`StorageMarker`]: the epoch written into a leased storage directory
//!   (`.ozma-lease.json`), and the check a holder runs before each write
//!   ([`StorageMarker::check`]), so a holder the core fenced cannot write
//!   after the next one was granted. This is the P1 grid marker, generalised;
//!   the file format is unchanged. Next to it the core writes A4.4's fence
//!   record [`EPOCH_FILE`] (the epoch in decimal), which ABI 1.1 holders
//!   compare their delivered epoch with; a stale epoch is `conflict`
//!   ([`Fenced::fault`]).
//!
//! Which host resource a manifest lease names ([`ResourceKey`]) is the
//! core's decision: the manifest `name` is free text, so two capabilities
//! naming the same port or directory differently map to one key through
//! core-local policy.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::manifest::{LeaseKind, LeaseUse};

mod recovery;
pub use recovery::{DurableStorageLeases, StorageEvidence, StorageStart};

/// One host resource.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ResourceKey {
    pub kind: LeaseKindName,
    /// Canonical name chosen by the core (a directory, a port, a settings name).
    pub name: String,
}

/// [`LeaseKind`] with an ordering, so keys sort.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseKindName {
    Device,
    Port,
    Storage,
    Secret,
    Setting,
    Network,
    HostNetwork,
    HostService,
}

impl From<LeaseKind> for LeaseKindName {
    fn from(k: LeaseKind) -> Self {
        match k {
            LeaseKind::Device => Self::Device,
            LeaseKind::Port => Self::Port,
            LeaseKind::Storage => Self::Storage,
            LeaseKind::Secret => Self::Secret,
            LeaseKind::Setting => Self::Setting,
            LeaseKind::Network => Self::Network,
            LeaseKind::HostNetwork => Self::HostNetwork,
            LeaseKind::HostService => Self::HostService,
        }
    }
}

impl ResourceKey {
    pub fn new(kind: LeaseKind, name: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            name: name.into(),
        }
    }
}

/// Who holds a lease: a capability and the owner instance within it (an
/// implementation such as `legacy`, `python` or `rust`, or a generation).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Holder {
    pub capability: String,
    pub instance: String,
}

impl Holder {
    pub fn new(capability: impl Into<String>, instance: impl Into<String>) -> Self {
        Self {
            capability: capability.into(),
            instance: instance.into(),
        }
    }
}

impl std::fmt::Display for Holder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.capability, self.instance)
    }
}

/// A granted lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Grant {
    pub key: ResourceKey,
    pub holder: Holder,
    #[serde(rename = "use")]
    pub use_: LeaseUse,
    /// Fencing epoch of the resource at the grant (0 until the first
    /// exclusive grant; unchanged by shared grants).
    pub epoch: u64,
}

/// One resource in [`LeaseTable::snapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeaseEntry {
    pub key: ResourceKey,
    #[serde(rename = "use")]
    pub use_: LeaseUse,
    pub epoch: u64,
    pub holders: Vec<Holder>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LeaseError {
    #[error("{key:?} is held exclusively by {held_by:?}")]
    Held { key: ResourceKey, held_by: Vec<Holder> },
    #[error("{key:?} is in {existing:?} use, not {requested:?}")]
    UseMismatch {
        key: ResourceKey,
        existing: LeaseUse,
        requested: LeaseUse,
    },
}

#[derive(Debug, Clone, Default)]
struct Slot {
    use_: Option<LeaseUse>,
    epoch: u64,
    holders: BTreeSet<Holder>,
}

/// The host's lease table (see the module docs). Cheap to clone; clones
/// share the table.
#[derive(Debug, Clone, Default)]
pub struct LeaseTable {
    slots: Arc<Mutex<BTreeMap<ResourceKey, Slot>>>,
}

impl LeaseTable {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<ResourceKey, Slot>> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Continue the epoch of `key` from at least `epoch` (for example the
    /// epoch found in a storage marker when the core starts).
    pub fn seed_epoch(&self, key: &ResourceKey, epoch: u64) {
        let mut slots = self.lock();
        let slot = slots.entry(key.clone()).or_default();
        slot.epoch = slot.epoch.max(epoch);
    }

    /// Grant `key` to `holder`. Exclusive: refused while another holder
    /// has it; idempotent for the current holder; a new holder gets a new
    /// epoch. Shared: added to the holders, epoch unchanged.
    pub fn grant(&self, key: &ResourceKey, use_: LeaseUse, holder: &Holder) -> Result<Grant, LeaseError> {
        let mut slots = self.lock();
        let slot = slots.entry(key.clone()).or_default();
        if let Some(existing) = slot.use_.filter(|_| !slot.holders.is_empty()) {
            if existing != use_ {
                return Err(LeaseError::UseMismatch {
                    key: key.clone(),
                    existing,
                    requested: use_,
                });
            }
        }
        match use_ {
            LeaseUse::Exclusive => {
                if slot.holders.contains(holder) && slot.holders.len() == 1 {
                    // Already held: same epoch.
                } else if !slot.holders.is_empty() {
                    return Err(LeaseError::Held {
                        key: key.clone(),
                        held_by: slot.holders.iter().cloned().collect(),
                    });
                } else {
                    slot.epoch += 1;
                    slot.holders.insert(holder.clone());
                }
            }
            LeaseUse::Shared => {
                slot.holders.insert(holder.clone());
            }
        }
        slot.use_ = Some(use_);
        Ok(Grant {
            key: key.clone(),
            holder: holder.clone(),
            use_,
            epoch: slot.epoch,
        })
    }

    /// Move an exclusive lease from `from` (or from nobody) to `to` in one
    /// step, with a new epoch. Refused if anyone other than `from` holds it.
    /// This is the `overlap: forbid` hand-off: the caller has drained and
    /// fenced `from` before.
    pub fn hand_off(&self, key: &ResourceKey, from: Option<&Holder>, to: &Holder) -> Result<Grant, LeaseError> {
        let mut slots = self.lock();
        let slot = slots.entry(key.clone()).or_default();
        if slot.use_ == Some(LeaseUse::Shared) && !slot.holders.is_empty() {
            return Err(LeaseError::UseMismatch {
                key: key.clone(),
                existing: LeaseUse::Shared,
                requested: LeaseUse::Exclusive,
            });
        }
        let others: Vec<Holder> = slot.holders.iter().filter(|h| Some(*h) != from).cloned().collect();
        if !others.is_empty() {
            return Err(LeaseError::Held {
                key: key.clone(),
                held_by: others,
            });
        }
        slot.holders.clear();
        slot.holders.insert(to.clone());
        slot.use_ = Some(LeaseUse::Exclusive);
        slot.epoch += 1;
        Ok(Grant {
            key: key.clone(),
            holder: to.clone(),
            use_: LeaseUse::Exclusive,
            epoch: slot.epoch,
        })
    }

    /// Grant an exclusive lease whose manifest allows overlap (ABI 1.1
    /// `overlap: allow`) during a hot update: the new holder joins the
    /// current one and the epoch increases, so a write by the earlier
    /// holder with its old epoch is refused ([`LeaseTable::write`]).
    pub fn grant_overlapping(&self, key: &ResourceKey, holder: &Holder) -> Result<Grant, LeaseError> {
        let mut slots = self.lock();
        let slot = slots.entry(key.clone()).or_default();
        if slot.use_ == Some(LeaseUse::Shared) && !slot.holders.is_empty() {
            return Err(LeaseError::UseMismatch {
                key: key.clone(),
                existing: LeaseUse::Shared,
                requested: LeaseUse::Exclusive,
            });
        }
        slot.holders.insert(holder.clone());
        slot.use_ = Some(LeaseUse::Exclusive);
        slot.epoch += 1;
        Ok(Grant {
            key: key.clone(),
            holder: holder.clone(),
            use_: LeaseUse::Exclusive,
            epoch: slot.epoch,
        })
    }

    /// Take a holder back without a new grant: a generation re-adopted
    /// after a core restart keeps the epoch it was granted (readmit: "leases
    /// stay as granted"). Refused if anyone else holds the resource.
    pub fn restore(&self, key: &ResourceKey, use_: LeaseUse, holder: &Holder, epoch: u64) -> Result<Grant, LeaseError> {
        let mut slots = self.lock();
        let slot = slots.entry(key.clone()).or_default();
        if use_ == LeaseUse::Exclusive && slot.holders.iter().any(|h| h != holder) {
            return Err(LeaseError::Held {
                key: key.clone(),
                held_by: slot.holders.iter().cloned().collect(),
            });
        }
        slot.epoch = slot.epoch.max(epoch);
        slot.holders.insert(holder.clone());
        slot.use_ = Some(use_);
        Ok(Grant {
            key: key.clone(),
            holder: holder.clone(),
            use_,
            epoch: slot.epoch,
        })
    }

    /// Restore a verified readmission as one transaction. Unlike the legacy
    /// single-key `restore`, never promote an old record to a newer epoch or
    /// change the epoch underneath a live holder. The caller verifies the
    /// manifest, holder and uniqueness of the keys before entering the lock.
    pub(crate) fn restore_verified(&self, grants: &[Grant]) -> Result<(), crate::FaultError> {
        let mut slots = self.lock();
        for g in grants {
            let Some(slot) = slots.get(&g.key) else { continue };
            let incompatible = !slot.holders.is_empty()
                && (slot.use_ != Some(g.use_)
                    || slot.epoch != g.epoch
                    || (g.use_ == LeaseUse::Exclusive && slot.holders.iter().any(|h| h != &g.holder)));
            // Shared grants can overwrite the last use without advancing
            // the epoch. Only a seed (no previous use) or shared-to-shared
            // recovery may reuse an empty slot at the same epoch.
            let retired = slot.holders.is_empty() && slot.epoch == g.epoch
                && slot.use_.is_some_and(|prior| prior == LeaseUse::Exclusive || g.use_ == LeaseUse::Exclusive);
            if slot.epoch > g.epoch || incompatible || retired {
                return Err(crate::FaultError::new(
                    crate::Fault::Conflict,
                    format!("{}: readmission conflicts with existing lease or epoch", g.key.name),
                ));
            }
        }
        for g in grants {
            let slot = slots.entry(g.key.clone()).or_default();
            slot.use_ = Some(g.use_);
            slot.epoch = g.epoch;
            slot.holders.insert(g.holder.clone());
        }
        Ok(())
    }

    /// A provider's check of a write to an exclusive resource: the holder
    /// must hold it and present the current epoch (`conflict` otherwise,
    /// changing nothing).
    pub fn write(&self, key: &ResourceKey, holder: &Holder, epoch: u64) -> Result<(), crate::FaultError> {
        let slots = self.lock();
        match slots.get(key) {
            Some(s) if s.holders.contains(holder) && s.epoch == epoch => Ok(()),
            _ => Err(crate::FaultError::new(
                crate::Fault::Conflict,
                format!("{}: epoch {epoch} of {holder} is not current", key.name),
            )),
        }
    }

    /// Revoke every holder of `key` without their cooperation (hung or
    /// gone). The epoch stays; the next grant increases it.
    pub fn fence(&self, key: &ResourceKey) -> Vec<Holder> {
        self.lock()
            .get_mut(key)
            .map(|s| std::mem::take(&mut s.holders).into_iter().collect())
            .unwrap_or_default()
    }

    /// Release `key` held by `holder`; whether it was held.
    pub fn release(&self, key: &ResourceKey, holder: &Holder) -> bool {
        self.lock().get_mut(key).is_some_and(|s| s.holders.remove(holder))
    }

    /// Release everything `holder` holds; the keys released.
    pub fn release_all(&self, holder: &Holder) -> Vec<ResourceKey> {
        let mut out = Vec::new();
        for (k, s) in self.lock().iter_mut() {
            if s.holders.remove(holder) {
                out.push(k.clone());
            }
        }
        out
    }

    pub fn holders(&self, key: &ResourceKey) -> Vec<Holder> {
        self.lock()
            .get(key)
            .map(|s| s.holders.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn epoch(&self, key: &ResourceKey) -> u64 {
        self.lock().get(key).map_or(0, |s| s.epoch)
    }

    /// Every resource with its use, epoch and holders.
    pub fn snapshot(&self) -> Vec<LeaseEntry> {
        self.lock()
            .iter()
            .filter_map(|(k, s)| {
                Some(LeaseEntry {
                    key: k.clone(),
                    use_: s.use_?,
                    epoch: s.epoch,
                    holders: s.holders.iter().cloned().collect(),
                })
            })
            .collect()
    }
}

/// File name of the fencing marker in a leased storage directory.
pub const MARKER_FILE: &str = ".ozma-lease.json";
/// A4.4 fence record at the root of a directly written storage area: the
/// current epoch in decimal, written only by the provider.
pub const EPOCH_FILE: &str = ".ozma-lease-epoch";

/// The fencing marker the core writes into a storage lease before it
/// starts the next holder (P1's grid marker, same file and fields).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageMarker {
    pub capability: String,
    pub resource: String,
    /// The holder instance (`legacy`, `python`, `rust`, ...).
    pub holder: String,
    pub epoch: u64,
}

/// A write refused by [`StorageMarker::check`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("storage lease fenced: held {held:?}, marker now {now:?}")]
pub struct Fenced {
    pub held: StorageMarker,
    pub now: Option<StorageMarker>,
}

impl StorageMarker {
    pub fn read(dir: &Path) -> std::io::Result<Self> {
        let text = std::fs::read(dir.join(MARKER_FILE))?;
        serde_json::from_slice(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Write the marker and the A4.4 epoch record, each atomically
    /// (temporary file 0600, fsync, rename, directory fsync). The epoch
    /// record goes first, so a reader of either never sees an epoch older
    /// than the other's.
    pub fn write(&self, dir: &Path) -> std::io::Result<()> {
        write_atomic(dir, EPOCH_FILE, self.epoch.to_string().as_bytes())?;
        write_atomic(dir, MARKER_FILE, &serde_json::to_vec(self)?)
    }

    /// The epoch in the A4.4 fence record of `dir`.
    pub fn read_epoch(dir: &Path) -> std::io::Result<u64> {
        let text = std::fs::read_to_string(dir.join(EPOCH_FILE))?;
        text.trim()
            .parse()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// The marker for `grant` on storage resource `resource` of `capability`.
    pub fn for_grant(capability: &str, resource: &str, grant: &Grant) -> Self {
        Self {
            capability: capability.into(),
            resource: resource.into(),
            holder: grant.holder.instance.clone(),
            epoch: grant.epoch,
        }
    }

    /// The holder's check before a write: the marker on disk must still be
    /// the one it was granted.
    pub fn check(&self, dir: &Path) -> Result<(), Box<Fenced>> {
        match Self::read(dir) {
            Ok(now) if now == *self => Ok(()),
            Ok(now) => Err(Box::new(Fenced {
                held: self.clone(),
                now: Some(now),
            })),
            Err(_) => Err(Box::new(Fenced {
                held: self.clone(),
                now: None,
            })),
        }
    }
}

impl Fenced {
    /// The contract fault for a write by a stale holder (A4.4).
    pub fn fault(&self) -> crate::Fault {
        crate::Fault::Conflict
    }
}

fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = dir.join(format!("{name}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, dir.join(name))?;
    std::fs::File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: &str) -> ResourceKey {
        ResourceKey::new(LeaseKind::Storage, n)
    }

    #[test]
    fn exclusive_grants_fence_with_epochs() {
        let t = LeaseTable::new();
        let k = key("/s/grid");
        let legacy = Holder::new("grid", "legacy");
        let python = Holder::new("grid", "python");
        t.seed_epoch(&k, 4);
        let g = t.grant(&k, LeaseUse::Exclusive, &legacy).unwrap();
        assert_eq!(g.epoch, 5);
        assert_eq!(t.grant(&k, LeaseUse::Exclusive, &legacy).unwrap().epoch, 5, "idempotent");
        assert!(matches!(t.grant(&k, LeaseUse::Exclusive, &python), Err(LeaseError::Held { .. })));
        assert!(matches!(t.hand_off(&k, None, &python), Err(LeaseError::Held { .. })));
        let h = t.hand_off(&k, Some(&legacy), &python).unwrap();
        assert_eq!((h.epoch, t.holders(&k)), (6, vec![python.clone()]));
        assert!(t.release(&k, &python));
        assert_eq!(t.hand_off(&k, Some(&legacy), &legacy).unwrap().epoch, 7, "a released lease hands off from nobody");
        assert_eq!(t.release_all(&legacy), vec![k.clone()]);
        assert_eq!(t.grant(&k, LeaseUse::Exclusive, &python).unwrap().epoch, 8);
    }

    #[test]
    fn shared_leases() {
        let t = LeaseTable::new();
        let k = ResourceKey::new(LeaseKind::Port, "udp:5353");
        let a = Holder::new("grid", "rust");
        let b = Holder::new("discovery", "legacy");
        assert_eq!(t.grant(&k, LeaseUse::Shared, &a).unwrap().epoch, 0);
        t.grant(&k, LeaseUse::Shared, &b).unwrap();
        assert_eq!(t.holders(&k).len(), 2);
        assert!(matches!(t.grant(&k, LeaseUse::Exclusive, &a), Err(LeaseError::UseMismatch { .. })));
        assert!(matches!(t.hand_off(&k, Some(&a), &b), Err(LeaseError::UseMismatch { .. })));
        assert_eq!(t.snapshot()[0].holders.len(), 2);
    }

    #[test]
    fn shared_turnover_cannot_revive_a_retired_exclusive_epoch() {
        let table = LeaseTable::new();
        let k = key("state");
        let owner = Holder::new("media", "g1");
        let peer = Holder::new("reader", "g2");
        let exclusive = table.grant(&k, LeaseUse::Exclusive, &owner).unwrap();
        assert_eq!(exclusive.epoch, 1);
        assert!(table.release(&k, &owner));
        let shared = table.grant(&k, LeaseUse::Shared, &peer).unwrap();
        assert_eq!(shared.epoch, exclusive.epoch);
        assert!(table.release(&k, &peer));

        let before = table.snapshot();
        assert_eq!(table.restore_verified(std::slice::from_ref(&exclusive)).unwrap_err().fault, crate::Fault::Conflict);
        assert_eq!(table.snapshot(), before);
        table.restore_verified(&[shared]).unwrap();
        assert_eq!(table.holders(&k), vec![peer]);

        let seeded = LeaseTable::new();
        seeded.seed_epoch(&k, exclusive.epoch);
        seeded.restore_verified(&[exclusive]).unwrap();
        seeded.write(&k, &owner, 1).unwrap();
    }

    #[test]
    fn verified_restore_preserves_shared_peers_and_rejects_use_changes() {
        let table = LeaseTable::new();
        let k = key("shared");
        let peer = Holder::new("peer", "g1");
        let owner = Holder::new("owner", "g2");
        table.grant(&k, LeaseUse::Shared, &peer).unwrap();
        let mut record = Grant { key: k.clone(), holder: owner.clone(), use_: LeaseUse::Shared, epoch: 0 };
        table.restore_verified(std::slice::from_ref(&record)).unwrap();
        assert_eq!(table.holders(&k), vec![owner, peer]);
        let before = table.snapshot();
        record.use_ = LeaseUse::Exclusive;
        record.epoch = 1;
        assert_eq!(table.restore_verified(&[record]).unwrap_err().fault, crate::Fault::Conflict);
        assert_eq!(table.snapshot(), before);
    }

    #[test]
    fn marker_check() {
        let dir = tempfile::tempdir().unwrap();
        let t = LeaseTable::new();
        let k = key("d");
        let g = t.grant(&k, LeaseUse::Exclusive, &Holder::new("grid", "legacy")).unwrap();
        let held = StorageMarker::for_grant("grid", "state", &g);
        assert!(held.check(dir.path()).unwrap_err().now.is_none());
        held.write(dir.path()).unwrap();
        held.check(dir.path()).unwrap();
        let next = t.hand_off(&k, Some(&g.holder), &Holder::new("grid", "rust")).unwrap();
        StorageMarker::for_grant("grid", "state", &next).write(dir.path()).unwrap();
        let fenced = held.check(dir.path()).unwrap_err();
        assert_eq!(fenced.now.clone().unwrap().epoch, 2);
        assert_eq!(fenced.fault(), crate::Fault::Conflict);
        assert_eq!(StorageMarker::read_epoch(dir.path()).unwrap(), 2);
        // The P1 format: four fields.
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.path().join(MARKER_FILE)).unwrap()).unwrap();
        assert_eq!(v, serde_json::json!({"capability": "grid", "resource": "state", "holder": "rust", "epoch": 2}));
    }
}
