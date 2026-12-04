// SPDX-License-Identifier: AGPL-3.0-only
//! Typed STUN/TURN errors.
//!
//! Authentication failures never include the credential, the long-term key, or
//! the MESSAGE-INTEGRITY value in their display text.

use thiserror::Error;

use crate::message::IntegrityProfile;

/// Result alias for TURN operations.
pub type Result<T> = std::result::Result<T, TurnError>;

/// A TURN failure that a caller can act on.
#[derive(Debug, Error)]
pub enum TurnError {
    /// The server did not answer within the configured retransmission budget.
    #[error("TURN request timed out")]
    Timeout,

    /// The server rejected the long-term credential.
    #[error("TURN authentication failed: {0}")]
    Unauthorized(String),

    /// The server rotated the nonce and the retry budget was exhausted.
    #[error("TURN nonce is stale")]
    StaleNonce,

    /// The allocation is gone or its LIFETIME elapsed.
    #[error("TURN allocation expired")]
    Expired,

    /// The server sent a 4xx/5xx response that is not retryable.
    #[error("TURN server rejected the request with {code}: {reason}")]
    Server {
        /// STUN error code, for example `403`.
        code: u16,
        /// Server-provided reason phrase.
        reason: String,
    },

    /// A STUN message was malformed or violated the TURN contract.
    #[error("TURN protocol error: {0}")]
    Protocol(String),

    /// A socket or stream operation failed.
    #[error("TURN I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The server URL, transport, or credentials are invalid.
    #[error("invalid TURN configuration: {0}")]
    Config(String),

    /// TLS trust or handshake failure. The message never contains credentials.
    #[error("TURN TLS error: {0}")]
    Tls(String),

    /// The selected client-to-server transport is not compiled in.
    #[error("TURN transport {0} is not supported in this build")]
    UnsupportedTransport(&'static str),

    /// The server only implements a weaker message-integrity profile.
    #[error(
        "TURN server does not support MESSAGE-INTEGRITY-SHA256; \
         it only offers {offered}"
    )]
    UnsupportedIntegrityProfile {
        /// Profile the server accepted (currently HMAC-SHA1).
        offered: IntegrityProfile,
    },
}

impl TurnError {
    /// STUN error code, when the failure came from a server response.
    pub fn code(&self) -> Option<u16> {
        match self {
            Self::Server { code, .. } => Some(*code),
            _ => None,
        }
    }

    /// True when retrying later may succeed.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Timeout
                | Self::Server { code: 438, .. }
                | Self::Server { code: 508, .. }
                | Self::Io(_)
        )
    }

    /// True when the credential was rejected.
    pub fn is_authentication_failure(&self) -> bool {
        matches!(self, Self::Unauthorized(_))
    }

    /// True when TLS trust or the handshake failed.
    pub fn is_tls_failure(&self) -> bool {
        matches!(self, Self::Tls(_))
    }

    /// True when the server refused the requested integrity profile.
    pub fn is_integrity_profile_unsupported(&self) -> bool {
        matches!(self, Self::UnsupportedIntegrityProfile { .. })
    }

    /// Build a typed error from a STUN error response.
    pub fn from_response(message: &crate::message::Message) -> Self {
        let (code, reason) = message
            .error_code()
            .unwrap_or((500, "TURN server error".to_string()));
        match code {
            401 | 441 => Self::Unauthorized(reason),
            438 => Self::StaleNonce,
            403 => Self::Server {
                code,
                reason: if reason.is_empty() {
                    "Forbidden".to_string()
                } else {
                    reason
                },
            },
            _ => Self::Server { code, reason },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_survive_mapping() {
        let error = TurnError::Server {
            code: 486,
            reason: "Allocation Quota Reached".to_string(),
        };
        assert_eq!(error.code(), Some(486));
        assert!(!error.is_retryable());
    }

    #[test]
    fn auth_errors_are_identifiable() {
        let error = TurnError::Unauthorized("bad credential".to_string());
        assert!(error.is_authentication_failure());
        assert!(!error.to_string().contains("secret"));
    }

    #[test]
    fn tls_errors_are_identifiable() {
        let error = TurnError::Tls("invalid peer certificate: UnknownIssuer".to_string());
        assert!(error.is_tls_failure());
        assert!(!error.to_string().contains("secret"));
    }

    #[test]
    fn unsupported_integrity_profile_is_typed() {
        let error = TurnError::UnsupportedIntegrityProfile {
            offered: IntegrityProfile::Sha1,
        };
        assert!(error.is_integrity_profile_unsupported());
        assert!(!error.is_retryable());
        let text = error.to_string();
        assert!(text.contains("MESSAGE-INTEGRITY-SHA256"));
        assert!(text.contains("HMAC-SHA1"));
    }
}
