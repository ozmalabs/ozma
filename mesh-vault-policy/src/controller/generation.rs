use super::*;
use std::path::Path;

const CURRENT: &str = "generation-v1.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct Current {
    version: u32,
    directory: PathBuf,
    generation: u64,
    checkpoint: Vec<u8>,
    signature: Vec<u8>,
}

/// A snapshot for immediate use under the caller's serialization lock.
pub struct VerifiedCheckpoint {
    current: Current,
    pin: CheckpointPin,
    policy: Policy,
}

impl VerifiedCheckpoint {
    pub fn pin(&self) -> CheckpointPin {
        self.pin
    }

    pub fn evidence(&self) -> SignedCheckpoint<'_> {
        self.current.evidence()
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }
}

impl Current {
    fn evidence(&self) -> SignedCheckpoint<'_> {
        SignedCheckpoint {
            checkpoint: &self.checkpoint,
            signature: &self.signature,
        }
    }
}

/// Independently protected local storage. Always supply the verifier and scope
/// from trusted configuration. Serialize all operations across both stores.
pub struct GenerationStore {
    directory: PathBuf,
    public_key: [u8; 32],
    scope: Scope,
}

impl GenerationStore {
    pub fn new(directory: impl Into<PathBuf>, public_key: [u8; 32], scope: Scope) -> Self {
        Self {
            directory: directory.into(),
            public_key,
            scope,
        }
    }

    /// One-time bootstrap after policy provisioning. The callback receives the
    /// exact checkpoint_message bytes and returns a detached signature.
    pub fn provision(
        &self,
        store: &PolicyStore,
        checkpoint: &[u8],
        sign: impl FnOnce(&[u8]) -> Result<[u8; 64]>,
    ) -> Result<VerifiedCheckpoint> {
        if store.restart(checkpoint)?.registration.scope != self.scope {
            return Err(Error::RecoveryRequired);
        }
        let parent = self.directory.parent().ok_or(Error::RecoveryRequired)?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if parent
            .canonicalize()
            .map_err(recovery)?
            .starts_with(store.0.canonicalize().map_err(recovery)?)
        {
            return Err(Error::RecoveryRequired);
        }
        let dir = create_dir(&self.directory)?;
        Self::begin(&dir)?;
        self.commit(store, dir, 1, checkpoint.to_vec(), sign)
    }

    /// Reload and verify the exact current generation, signature and policy.
    pub fn restart(&self, store: &PolicyStore) -> Result<VerifiedCheckpoint> {
        if !fs::symlink_metadata(&self.directory)
            .map_err(recovery)?
            .is_dir()
        {
            return Err(Error::RecoveryRequired);
        }
        let dir = self.directory.canonicalize().map_err(recovery)?;
        let policy_dir = store.0.canonicalize().map_err(recovery)?;
        if dir.starts_with(&policy_dir) || policy_dir.starts_with(&dir) {
            return Err(Error::RecoveryRequired);
        }
        for marker in [PENDING, UNCERTAIN] {
            match fs::symlink_metadata(dir.join(marker)) {
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                _ => return Err(Error::RecoveryRequired),
            }
        }
        let path = dir.join(CURRENT);
        if !fs::symlink_metadata(&path).map_err(recovery)?.is_file() {
            return Err(Error::RecoveryRequired);
        }
        let bytes = fs::read(path).map_err(recovery)?;
        let current: Current = serde_json::from_slice(&bytes).map_err(recovery)?;
        if current.version != 1 || current.directory != dir || encode(&current)? != bytes {
            return Err(Error::RecoveryRequired);
        }
        self.verify(store, current)
    }

    /// Compare against the caller's observed generation and advance exactly once.
    /// Any failure after beginning publication requires independent review.
    pub fn update(
        &self,
        store: &PolicyStore,
        expected: u64,
        action: Action,
        sign: impl FnOnce(&[u8]) -> Result<[u8; 64]>,
    ) -> Result<VerifiedCheckpoint> {
        let VerifiedCheckpoint {
            current,
            mut policy,
            ..
        } = self.restart(store)?;
        if current.generation != expected {
            return Err(Error::RecoveryRequired);
        }
        let next = expected.checked_add(1).ok_or(Error::RecoveryRequired)?;
        PolicyStore::apply(&mut policy, action)?;
        Self::begin(&current.directory)?;
        let checkpoint = PolicyStore::write(store.0.canonicalize().map_err(recovery)?, policy)?;
        self.commit(store, current.directory, next, checkpoint, sign)
    }

    fn begin(dir: &Path) -> Result<()> {
        File::create_new(dir.join(UNCERTAIN))
            .and_then(|file| file.sync_all())
            .map_err(recovery)?;
        sync_dir(dir)
    }

    fn verify(&self, store: &PolicyStore, current: Current) -> Result<VerifiedCheckpoint> {
        let pin = CheckpointPin {
            public_key: self.public_key,
            scope: self.scope,
            generation: current.generation,
        };
        let policy = store.restart_signed(pin, Some(current.evidence()))?;
        Ok(VerifiedCheckpoint {
            current,
            pin,
            policy,
        })
    }

    fn commit(
        &self,
        store: &PolicyStore,
        directory: PathBuf,
        generation: u64,
        checkpoint: Vec<u8>,
        sign: impl FnOnce(&[u8]) -> Result<[u8; 64]>,
    ) -> Result<VerifiedCheckpoint> {
        let message = checkpoint_message(self.scope, generation, &checkpoint);
        let signature = sign(&message).map_err(recovery)?.to_vec();
        let verified = self.verify(
            store,
            Current {
                version: 1,
                directory,
                generation,
                checkpoint,
                signature,
            },
        )?;
        let dir = &verified.current.directory;
        publish_bytes(dir, CURRENT, &encode(&verified.current)?)?;
        fs::remove_file(dir.join(UNCERTAIN)).map_err(recovery)?;
        sync_dir(dir)?;
        Ok(verified)
    }
}
