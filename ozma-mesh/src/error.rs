//! Error types for the ozma-mesh crate.

use thiserror::Error;

/// All errors that can be produced by the ozma-mesh crate.
#[derive(Debug, Error)]
pub enum MeshError {
    #[error("WireGuard key error: {0}")]
    KeyError(String),

    #[error("WireGuard tunnel error: {0}")]
    TunnelError(String),

    #[error("Peer not found: {0}")]
    PeerNotFound(String),

    #[error("Peer already exists: {0}")]
    PeerAlreadyExists(String),

    #[error("Invalid mesh IP: {0}")]
    InvalidIp(String),

    #[error("No mesh peer owns the destination: {0}")]
    NoRoute(String),

    #[error("mDNS error: {0}")]
    Mdns(String),

    #[error("invalid mesh peer advertisement: {0}")]
    DiscoveryInvalid(String),

    #[error("unauthorized mesh peer advertisement: {0}")]
    DiscoveryUnauthorized(String),

    #[error("invalid mesh discovery signature: {0}")]
    DiscoverySignatureInvalid(String),

    #[error("stale mesh discovery advertisement: {0}")]
    DiscoveryStale(String),

    #[error("mesh peer discovery conflict: {0}")]
    DiscoveryConflict(String),

    #[error("mesh key rotation failed: {0}")]
    RotationFailed(String),

    #[error("invalid mesh key rotation request: {0}")]
    RotationInvalid(String),

    #[error("Mesh dataplane error: {0}")]
    Dataplane(String),

    #[error("Mesh packet pump error: {0}")]
    Pump(String),

    #[error("mesh transport is not compiled or configured: {0}")]
    TransportUnavailable(String),

    #[error("mesh transport is not supported by the peer: {0}")]
    TransportUnsupported(String),

    #[error("invalid mesh transport configuration: {0}")]
    TransportInvalid(String),

    #[error("mesh transport conflict: {0}")]
    TransportConflict(String),

    #[error("mesh relay is unavailable: {0}")]
    RelayUnavailable(String),

    #[error("mesh relay allocation expired")]
    RelayExpired,

    #[error("unauthenticated mesh tunnel peer: {0}")]
    TunnelUnauthenticated(String),

    #[error("mesh tunnel peer certificate is revoked: {0}")]
    TunnelCertificateRevoked(String),

    #[error("mesh tunnel peer certificate is expired: {0}")]
    TunnelCertificateExpired(String),

    #[error("mesh tunnel peer certificate is not issued by a trusted mesh CA: {0}")]
    TunnelUntrustedCa(String),

    #[error("mesh revocation feed is invalid: {0}")]
    RevocationFeedInvalid(String),

    #[error("mesh revocation feed signature is invalid: {0}")]
    RevocationFeedSignatureInvalid(String),

    #[error("mesh revocation feed is stale: {0}")]
    RevocationFeedStale(String),

    #[error("mesh revocation feed was already applied: {0}")]
    RevocationFeedReplayed(String),

    #[error("mesh revocation feed is from the future: {0}")]
    RevocationFeedFuture(String),

    #[error("mesh tunnel MTU error: {0}")]
    TunnelMtu(String),

    #[error("mesh tunnel packet of {size} bytes exceeds the {limit}-byte limit")]
    TunnelPacketTooLarge { size: usize, limit: usize },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Serialisation error: {0}")]
    Serialisation(#[from] serde_json::Error),

    #[error("Base64 decode error: {0}")]
    Base64(#[from] base64::DecodeError),
}

/// Convenience `Result` alias for this crate.
pub type Result<T> = std::result::Result<T, MeshError>;
