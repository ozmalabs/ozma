//! Synthetic policy persistence. The caller separately protects the latest checkpoint.
use super::*;
use local::{
    create_dir, encode, publish_bytes, recovery, sync_dir, verify_bytes, PENDING, UNCERTAIN,
};
use std::{
    fs::{self, File},
    io::ErrorKind,
    path::PathBuf,
};

const FILE: &str = "policy-v1.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    version: u32,
    directory: PathBuf,
    registration: Registration,
    enrolled: BTreeSet<Id>,
    replicas: BTreeSet<Id>,
    removed: BTreeSet<Id>,
}

/// Trusted administrative actions, applied only to a verified policy.
pub enum Action {
    Enroll(Id),
    ApproveReplica(Id),
    Revoke(Id),
}

/// Paths only. Checkpoints are exact canonical bytes held outside this directory.
pub struct PolicyStore(PathBuf);

impl PolicyStore {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self(directory.into())
    }

    /// Bootstrap a new directory exactly once. Protect the returned checkpoint
    /// independently before serving any decisions.
    pub fn provision(&self, policy: Policy) -> Result<Vec<u8>> {
        if policy.registration.evidence_version != 1 {
            return Err(Error::Unsupported);
        }
        Self::write(create_dir(&self.0)?, policy)
    }

    /// Load a decision snapshot for immediate use. Local mutations do not persist.
    pub fn restart(&self, expected: &[u8]) -> Result<Policy> {
        let dir = self.0.canonicalize().map_err(recovery)?;
        if expected.is_empty() {
            return Err(Error::RecoveryRequired);
        }
        for marker in [PENDING, UNCERTAIN] {
            match fs::symlink_metadata(dir.join(marker)) {
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                _ => return Err(Error::RecoveryRequired),
            }
        }
        let path = dir.join(FILE);
        if !fs::symlink_metadata(&path).map_err(recovery)?.is_file() {
            return Err(Error::RecoveryRequired);
        }
        let bytes = verify_bytes(&path, expected)?;
        let record: Record = serde_json::from_slice(&bytes).map_err(recovery)?;
        let r = &record.registration;
        if record.version != 1
            || record.directory != dir
            || r.evidence_version != 1
            || !record.enrolled.is_disjoint(&record.removed)
            || !record.replicas.is_subset(&record.enrolled)
            || record.replicas.contains(&r.scope.authority)
            || (!record.replicas.is_empty() && !r.operations.contains(&Operation::Replicate))
            || record.removed.len() as u64 > r.epoch
            || encode(&record)? != bytes
        {
            return Err(Error::RecoveryRequired);
        }
        Ok(Policy {
            registration: record.registration,
            enrolled: record.enrolled,
            replicas: record.replicas,
            removed: record.removed,
        })
    }

    /// Recheck the independent checkpoint before every change. Replace it with
    /// the returned bytes before acknowledging success or resuming service.
    pub fn update(&self, expected: &[u8], action: Action) -> Result<Vec<u8>> {
        let mut policy = self.restart(expected)?;
        match action {
            Action::Enroll(id) => policy.enroll(id)?,
            Action::ApproveReplica(id) => policy.approve_replica(id)?,
            Action::Revoke(id) => policy.revoke(id)?,
        }
        Self::write(self.0.canonicalize().map_err(recovery)?, policy)
    }

    fn write(directory: PathBuf, policy: Policy) -> Result<Vec<u8>> {
        let record = Record {
            version: 1,
            directory,
            registration: policy.registration,
            enrolled: policy.enrolled,
            replicas: policy.replicas,
            removed: policy.removed,
        };
        let bytes = encode(&record)?;
        let dir = &record.directory;
        let marker = dir.join(UNCERTAIN);
        File::create_new(&marker)
            .and_then(|file| file.sync_all())
            .map_err(recovery)?;
        sync_dir(dir)?;
        publish_bytes(dir, FILE, &bytes)?;
        fs::remove_file(marker).map_err(recovery)?;
        sync_dir(dir)?;
        Ok(bytes)
    }
}
