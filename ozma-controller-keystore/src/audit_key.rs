// SPDX-License-Identifier: AGPL-3.0-only
//! The audit log HMAC key (`OZMA_AUDIT_HMAC_KEY_FILE`, `audit_log._load_hmac_key`).
//!
//! The key stays a raw file (regular, `O_NOFOLLOW`, mode 0600, 32 bytes to
//! 64 KiB) because the Python `AuditLogger` still appends to the same chain
//! with the same key; wrapping it under the master key waits until the core
//! is the audit log's only writer. The store loads and validates it and
//! hands the bytes to exactly one consumer, the audit chain
//! (`ozma_controller_auth::audit`), through [`AuditKey::expose_to_audit_chain`].
//! `ozma-keystore audit-key-init` provisions a new file and never overwrites.

use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::error::{rng, KeyError};
use crate::fsio::{hex, write_private};

pub const ENV: &str = "OZMA_AUDIT_HMAC_KEY_FILE";
pub const MIN_BYTES: usize = 32;
const MAX_BYTES: u64 = 65536;

pub struct AuditKey {
    bytes: Zeroizing<Vec<u8>>,
    pub path: PathBuf,
}

impl std::fmt::Debug for AuditKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditKey").field("path", &self.path).field("key_id", &self.key_id()).finish()
    }
}

/// Errors carry `audit_log`'s messages.
fn cfg(m: String) -> KeyError {
    KeyError::AuditKey(m)
}

impl AuditKey {
    /// The key named by `OZMA_AUDIT_HMAC_KEY_FILE`, if set.
    pub fn from_env() -> Result<Option<Self>, KeyError> {
        match std::env::var(ENV).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            None => Ok(None),
            Some(p) => Self::load(Path::new(&p)).map(Some),
        }
    }

    pub fn load(path: &Path) -> Result<Self, KeyError> {
        use std::io::Read;
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map_err(|e| cfg(format!("audit HMAC key file {} is unavailable: {e}", path.display())))?;
        let md = f.metadata()?;
        if !md.is_file() {
            return Err(cfg(format!("audit HMAC key file {} is not a regular file", path.display())));
        }
        if md.mode() & 0o077 != 0 {
            return Err(cfg(format!(
                "audit HMAC key file {} must be mode 0600 (not group/other accessible)",
                path.display()
            )));
        }
        if md.len() > MAX_BYTES {
            return Err(cfg(format!("audit HMAC key file {} is too large", path.display())));
        }
        let mut data = Zeroizing::new(Vec::new());
        f.read_to_end(&mut data)?;
        if data.len() < MIN_BYTES {
            return Err(cfg(format!("audit HMAC key file {} must contain at least {MIN_BYTES} bytes", path.display())));
        }
        Ok(Self {
            bytes: data,
            path: path.to_path_buf(),
        })
    }

    /// Write a new random 32-byte key file (0600); refuses to overwrite.
    pub fn provision(path: &Path) -> Result<Self, KeyError> {
        if std::fs::symlink_metadata(path).is_ok() {
            return Err(KeyError::Invalid(format!("{} exists; refusing to replace an audit key", path.display())));
        }
        let mut k = Zeroizing::new(vec![0u8; MIN_BYTES]);
        rng(&mut k)?;
        write_private(path, &k)?;
        Self::load(path)
    }

    /// `audit_log._key_id`: first 16 hex of SHA-256("ozma-audit-key-id:" || key).
    pub fn key_id(&self) -> String {
        let mut d = b"ozma-audit-key-id:".to_vec();
        d.extend_from_slice(&self.bytes);
        hex(&Sha256::digest(&d))[..16].to_string()
    }

    /// The key bytes, for the audit chain's HMAC only (C1's `audit` module).
    pub fn expose_to_audit_chain(&self) -> &[u8] {
        &self.bytes
    }
}
