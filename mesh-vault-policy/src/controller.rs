//! Synthetic policy persistence. The caller separately protects the latest checkpoint.
use super::*;
use ed25519_dalek::{Signature, VerifyingKey};
use local::{
    create_dir, encode, publish_bytes, recovery, sync_dir, verify_bytes, PENDING, UNCERTAIN,
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::ErrorKind,
    path::PathBuf,
};

const FILE: &str = "policy-v1.json";

mod generation;
pub use generation::{GenerationStore, VerifiedCheckpoint};

/// Trusted deployment inputs obtained independently of the signed checkpoint.
#[derive(Clone, Copy)]
pub struct CheckpointPin {
    pub public_key: [u8; 32],
    pub scope: Scope,
    /// Exact latest generation from external monotonic storage, starting at one.
    pub generation: u64,
}

/// Detached evidence. Scope and generation are reconstructed from trusted inputs.
#[derive(Clone, Copy)]
pub struct SignedCheckpoint<'a> {
    pub checkpoint: &'a [u8],
    pub signature: &'a [u8],
}

/// Versioned message for an independent signer. This does not validate the record.
pub fn checkpoint_message(scope: Scope, generation: u64, checkpoint: &[u8]) -> Vec<u8> {
    let mut message = b"mesh-vault-policy/checkpoint/v1\0".to_vec();
    for field in [
        scope.mesh,
        scope.tenant,
        scope.vault,
        scope.authority,
        generation,
    ] {
        message.extend_from_slice(&field.to_be_bytes());
    }
    message.extend_from_slice(&Sha256::digest(checkpoint));
    message
}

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

    /// Authenticate detached evidence before reopening the exact persisted record.
    /// Never fall back to unsigned restart on failure.
    pub fn restart_signed(
        &self,
        pin: CheckpointPin,
        evidence: Option<SignedCheckpoint<'_>>,
    ) -> Result<Policy> {
        let evidence = evidence.ok_or(Error::RecoveryRequired)?;
        if pin.generation == 0 || evidence.checkpoint.is_empty() {
            return Err(Error::RecoveryRequired);
        }
        let key = VerifyingKey::from_bytes(&pin.public_key).map_err(recovery)?;
        let signature = Signature::from_slice(evidence.signature).map_err(recovery)?;
        let message = checkpoint_message(pin.scope, pin.generation, evidence.checkpoint);
        key.verify_strict(&message, &signature).map_err(recovery)?;
        let policy = self.restart(evidence.checkpoint)?;
        if policy.registration.scope != pin.scope {
            return Err(Error::RecoveryRequired);
        }
        Ok(policy)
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
        Self::apply(&mut policy, action)?;
        Self::write(self.0.canonicalize().map_err(recovery)?, policy)
    }

    fn apply(policy: &mut Policy, action: Action) -> Result<()> {
        match action {
            Action::Enroll(id) => policy.enroll(id),
            Action::ApproveReplica(id) => policy.approve_replica(id),
            Action::Revoke(id) => policy.revoke(id),
        }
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
