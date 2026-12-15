// SPDX-License-Identifier: AGPL-3.0-only
//! Typed key store failures.
//!
//! The first six mirror `key_at_rest.py`'s error classes (same `code`); the
//! rest mirror `key_store.py` (`KeyLockedError`, `KeyNotInitialisedError`,
//! `KeyBlobError`, `UnlockRateLimitedError`) or are new. A missing, wrong or
//! tampered key is always one of these, never a freshly generated key.

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    /// The configured master-key source is ambiguous or too weak.
    #[error("master key configuration invalid: {0}")]
    MasterConfig(String),
    /// An operator-configured (or existing-ciphertext) master key is missing.
    #[error("master key unavailable: {0}")]
    MasterUnavailable(String),
    #[error("key file missing: {0}")]
    Missing(String),
    /// Symlink, non-regular file, or group/other permission bits.
    #[error("unsafe key file: {0}")]
    Unsafe(String),
    /// Wrong master key, wrong purpose or tampered ciphertext.
    #[error("key envelope decryption failed: {0}")]
    Decrypt(String),
    #[error("key file invalid: {0}")]
    Invalid(String),
    /// A legacy plaintext or passphrase-format key needs the Python
    /// controller's one-time, operator-confirmed migration first.
    #[error("key migration required: {0}")]
    MigrationRequired(String),
    /// `key_store.py` `KeyLockedError`.
    #[error("key store is locked: {0}")]
    Locked(String),
    /// `key_store.py` `KeyNotInitialisedError`.
    #[error("key store not initialised: {0}")]
    NotInitialised(String),
    /// `key_store.py` `KeyBlobError`: malformed, out of policy or unauthenticated blob.
    #[error("key blob rejected: {0}")]
    Blob(String),
    /// `key_store.py` `UnlockRateLimitedError`.
    #[error("unlock rate limited; retry after {retry_after_secs} s")]
    RateLimited { retry_after_secs: u64 },
    /// A re-wrap was interrupted; run `ozma-keystore rewrap --recover`.
    #[error("re-wrap pending: {0}")]
    RewrapPending(String),
    /// A signing policy refused the request (`mesh-x509-tbs-v1`,
    /// `mesh-revocation-feed-v1`).
    #[error("refused by policy: {0}")]
    Policy(String),
    /// No key with this ID (for example a mesh CA key ID that is neither the
    /// current nor the previous CA).
    #[error("unknown key: {0}")]
    UnknownKey(String),
    /// The operation conflicts with the current state (no previous mesh CA,
    /// a CA that already exists).
    #[error("conflict: {0}")]
    Conflict(String),
    /// The audit HMAC key file is unusable (`audit_log`'s message).
    #[error("{0}")]
    AuditKey(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

impl KeyError {
    /// Stable code (`key_at_rest` codes where Python has one).
    pub fn code(&self) -> &'static str {
        match self {
            KeyError::MasterConfig(_) => "master_key_config_invalid",
            KeyError::MasterUnavailable(_) => "master_key_unavailable",
            KeyError::Missing(_) => "key_file_missing",
            KeyError::Unsafe(_) => "unsafe_key_file",
            KeyError::Decrypt(_) => "key_decrypt_failed",
            KeyError::Invalid(_) => "key_at_rest_error",
            KeyError::MigrationRequired(_) => "plaintext_key_migration_required",
            KeyError::Locked(_) => "key_locked",
            KeyError::NotInitialised(_) => "key_not_initialised",
            KeyError::Blob(_) => "key_blob_invalid",
            KeyError::RateLimited { .. } => "unlock_rate_limited",
            KeyError::RewrapPending(_) => "rewrap_pending",
            KeyError::Policy(_) => "policy_denied",
            KeyError::UnknownKey(_) => "unknown_key",
            KeyError::Conflict(_) => "conflict",
            KeyError::AuditKey(_) => "audit_key_invalid",
            KeyError::Io(_) => "io_error",
        }
    }
}

pub(crate) fn rng(buf: &mut [u8]) -> Result<(), KeyError> {
    getrandom::getrandom(buf).map_err(|e| KeyError::Io(std::io::Error::other(e)))
}
