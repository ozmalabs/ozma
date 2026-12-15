// SPDX-License-Identifier: AGPL-3.0-only
//! Development manifest-signing key.
//!
//! DEVELOPMENT ONLY. The core signs the legacy manifest at startup with an
//! ML-DSA-65 key whose 32-byte seed is generated on first run and stored
//! under the state directory with mode 0600, and trusts only that key. This
//! proves nothing about where the manifest came from: anyone who can write
//! the state directory can sign. Production manifests are signed in the
//! release step with a publisher key, and the core trusts the release key
//! from local policy instead of generating one.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::signing::{sign_with_seed, ManifestKey};
use sha2::{Digest, Sha256};

pub const ALGORITHM: &str = "ml-dsa-65";
pub const SEED_FILE: &str = "dev-manifest-signing.seed";

/// The development key: its seed and the key ID derived from it.
pub struct DevKey {
    seed: [u8; 32],
    pub key_id: String,
    pub path: PathBuf,
    pub created: bool,
}

impl std::fmt::Debug for DevKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevKey")
            .field("key_id", &self.key_id)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl DevKey {
    /// Load the key from `dir`, or generate it there on first run. An
    /// existing seed readable or writable by group or others is refused.
    pub fn load_or_create(dir: &Path) -> anyhow::Result<Self> {
        ensure_private_dir(dir)?;
        let path = dir.join(SEED_FILE);
        let (seed, created) = match fs::metadata(&path) {
            Ok(meta) => {
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o077 != 0 {
                    bail!(
                        "{} has mode {mode:o}; the development signing key must be 0600",
                        path.display()
                    );
                }
                let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
                let seed: [u8; 32] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("{} is not a 32-byte seed", path.display()))?;
                (seed, false)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut seed = [0u8; 32];
                getrandom::getrandom(&mut seed).map_err(|e| anyhow::anyhow!("random seed: {e}"))?;
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&path)
                    .with_context(|| format!("create {}", path.display()))?;
                file.write_all(&seed)?;
                file.sync_all()?;
                (seed, true)
            }
            Err(e) => return Err(e).with_context(|| format!("stat {}", path.display())),
        };
        // The key ID names the key, not the secret: a domain-separated hash.
        let digest = Sha256::digest([b"ozma-controller-dev-key-id\0".as_slice(), &seed].concat());
        let key_id = format!("ozma-controller-dev-{}", hex(&digest[..8]));
        Ok(Self {
            seed,
            key_id,
            path,
            created,
        })
    }

    /// Sign `doc` (replacing its signatures) and return the trusted key.
    pub fn sign(&self, doc: &mut ManifestDocument) -> anyhow::Result<ManifestKey> {
        doc.signatures.clear();
        let public_key = sign_with_seed(doc, ALGORITHM, &self.key_id, &self.seed)
            .map_err(|e| anyhow::anyhow!("sign legacy manifest: {e}"))?;
        Ok(ManifestKey {
            algorithm: ALGORITHM.into(),
            key_id: self.key_id.clone(),
            public_key,
        })
    }
}

/// Create `dir` (and parents) with mode 0700, or tighten an existing one we own.
pub fn ensure_private_dir(dir: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let meta = fs::metadata(dir)?;
    if meta.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod 0700 {}", dir.display()))?;
    }
    Ok(())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn created_once_with_0600_and_stable_id() {
        let dir = tempfile::tempdir().unwrap();
        let keys = dir.path().join("keys");
        let a = DevKey::load_or_create(&keys).unwrap();
        assert!(a.created);
        let mode = fs::metadata(&a.path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(fs::metadata(&keys).unwrap().permissions().mode() & 0o777, 0o700);
        let b = DevKey::load_or_create(&keys).unwrap();
        assert!(!b.created);
        assert_eq!(a.key_id, b.key_id);
    }

    #[test]
    fn loose_permissions_refused() {
        let dir = tempfile::tempdir().unwrap();
        let a = DevKey::load_or_create(dir.path()).unwrap();
        fs::set_permissions(&a.path, fs::Permissions::from_mode(0o644)).unwrap();
        let err = DevKey::load_or_create(dir.path()).unwrap_err().to_string();
        assert!(err.contains("must be 0600"), "{err}");
    }
}
