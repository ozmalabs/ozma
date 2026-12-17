// SPDX-License-Identifier: MIT
use thiserror::Error;

use crate::id::{AlgorithmId, Purpose};

/// Errors from registry lookups and provider operations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CryptoError {
    #[error("algorithm id '{0}' is not syntactically valid")]
    InvalidAlgorithmId(String),
    #[error("algorithm '{0}' is not in the registry")]
    UnknownAlgorithm(String),
    #[error("algorithm '{algorithm}' is a {actual} algorithm, expected {expected}")]
    WrongPurpose {
        algorithm: AlgorithmId,
        expected: Purpose,
        actual: Purpose,
    },
    #[error("no provider implements '{0}'")]
    Unavailable(AlgorithmId),
    #[error("{field} for '{algorithm}' must be {expected} bytes, got {actual}")]
    InvalidLength {
        algorithm: AlgorithmId,
        field: &'static str,
        expected: usize,
        actual: usize,
    },
    #[error("key rejected by '{0}'")]
    InvalidKey(AlgorithmId),
    #[error("signature verification failed for '{0}'")]
    VerificationFailed(AlgorithmId),
    #[error("authenticated decryption failed")]
    DecryptionFailed,
    #[error("MAC verification failed")]
    MacMismatch,
    #[error("requested output is longer than '{0}' can produce")]
    OutputTooLong(AlgorithmId),
    #[error("provider failure in '{algorithm}': {reason}")]
    Provider {
        algorithm: AlgorithmId,
        reason: String,
    },
    #[error("external signer '{key_reference}' failed: {reason}")]
    ExternalSigner {
        key_reference: String,
        reason: String,
    },
    #[error("system random number generator failed")]
    Rng,
}

impl CryptoError {
    #[allow(dead_code)]
    pub(crate) fn provider(algorithm: &AlgorithmId, reason: impl Into<String>) -> Self {
        Self::Provider {
            algorithm: algorithm.clone(),
            reason: reason.into(),
        }
    }
}
