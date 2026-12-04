//! # ozma-mesh
//!
//! WireGuard mesh networking (userspace boringtun or Linux kernel) + mDNS peer
//! discovery for ozma nodes.
//!
//! ## Crate layout
//!
//! | Module | Contents |
//! |--------|----------|
//! | [`error`] | [`MeshError`] enum and `Result<T>` alias |
//! | [`node`]  | [`MeshNode`], [`WgPublicKey`], [`WgPrivateKey`] |
//! | [`discovery`] | mDNS browse, advertisement validation, dedupe/expiry |
//! | [`manager`] | [`MeshManager`] — userspace lifecycle, peer table, mDNS |
//! | [`kernel`] | [`KernelWireguard`] — Linux `wireguard` link, peers, routes, `wg` status |
//! | [`transport`] | [`MeshTransport`], [`MeshLink`], selection and single-active guard |
//! | [`quic_tunnel`] | IP-over-QUIC datagram tunnel, TLS 1.3 mutual certificate pinning |
//! | [`relay`] | TURN-relayed QUIC paths (`AsyncUdpSocket` adapter, direct-first director) |
//!
//! ## Quick start
//!
//! ```rust,no_run
//! use ozma_mesh::{MeshManager, MeshNode};
//! use ozma_mesh::error::Result;
//!
//! #[tokio::main]
//! async fn main() -> Result<()> {
//!     // Generate a node identity + WireGuard keypair.
//!     let (node, sk) = MeshNode::generate("my-node", "10.200.1.1", 51820);
//!
//!     // Start the manager (binds UDP socket, registers mDNS).
//!     let mgr = MeshManager::new(node, sk).await?;
//!
//!     // Start the background receive loop.
//!     mgr.start().await?;
//!
//!     // Add a remote peer (its identity is discovered via mDNS or the controller).
//!     let (peer_node, _peer_sk) = MeshNode::generate("peer", "10.200.2.1", 51821);
//!     mgr.add_peer(peer_node).await?;
//!
//!     // Initiate the WireGuard handshake.
//!     mgr.initiate_handshake("peer").await?;
//!
//!     Ok(())
//! }
//! ```

pub mod dataplane;
pub mod discovery;
pub mod discovery_auth;
pub mod error;
pub mod kernel;
pub mod keys;
pub mod manager;
#[cfg(feature = "quic")]
pub mod mesh_ca;
pub mod node;
pub mod pump;
#[cfg(feature = "quic")]
pub mod quic_tunnel;
#[cfg(feature = "quic")]
pub mod relay;
#[cfg(feature = "quic")]
pub mod revocations;
pub mod rotation;
pub mod transport;
#[cfg(all(target_os = "linux", feature = "tun"))]
pub mod tun_bridge;
pub mod tunnel;
pub mod ztna_fleet;

// Convenience re-exports — `use ozma_mesh::{MeshManager, MeshNode, ...}`.
pub use dataplane::{
    CommandRunner, CommandSpec, DataplaneConfig, DataplaneError, DataplaneState, DataplaneStatus,
    FileOpener, MeshDataplane, NatConfig, Sysfs,
};
pub use discovery::{
    DiscoveredPeer, DiscoveryAction, DiscoveryAuthStatus, DiscoveryConfig, DiscoveryCounters,
    DiscoveryEngine, DiscoveryStatus, MdnsBrowser, RawAdvertisement, TrustedPeer, MDNS_FQDN,
    MDNS_SERVICE_TYPE,
};
pub use discovery_auth::{
    canonical_payload, key_id_for, AdvertisementAuth, ClusterSigningKey, DiscoveryAuthConfig,
    DiscoveryAuthError, DEFAULT_MAX_SKEW, DEFAULT_REFRESH_INTERVAL, MAX_SIGNATURE_BYTES,
};
pub use error::{MeshError, Result};
pub use kernel::{
    parse_wg_dump, redact_keys, KernelWgSettings, KernelWgStatus, KernelWireguard, WgDump,
    WgDumpPeer, DEFAULT_KERNEL_INTERFACE, DEFAULT_KERNEL_KEEPALIVE, DEFAULT_KERNEL_MTU,
    HANDSHAKE_REJECT_AFTER_SECS, WIREGUARD_MODULE_PATH,
};
pub use manager::{MeshAdvertiser, MeshManager, PeerChange, PeerOrigin, PeerStatus};
pub use node::{MeshNode, WgPrivateKey, WgPublicKey};
pub use pump::{
    ManagerPacketIo, PacketPump, PumpConfig, PumpError, PumpState, PumpStats, PumpStatus,
    SystemTunProvider, TunIo, TunProvider, TunnelIo,
};
pub use rotation::{
    fingerprint, validate_grace, KeyRotation, RotationSchedule, RotationScheduleStatus,
    RotationStatus, DEFAULT_GRACE, DEFAULT_ROTATE_JITTER_SECS, MAX_GRACE, MAX_ROTATE_HOURS,
    MAX_ROTATE_JITTER_SECS, MIN_GRACE, MIN_ROTATE_HOURS,
};
pub use transport::{
    compiled_transports, format_certificate_fingerprint, format_transport_list,
    parse_certificate_fingerprint, parse_transport_list, MeshLink, MeshLinkStats, MeshTransport,
    MeshTransportGuard, MeshTransportPreference, TunnelDescriptor, WgMeshLink, DEFAULT_MESH_ALPN,
    DEFAULT_QUIC_TUNNEL_MTU, MAX_QUIC_TUNNEL_MTU, MESH_TRANSPORT_ENV, MIN_QUIC_TUNNEL_MTU,
    WG_INNER_MTU,
};
pub use tunnel::WgTunnel;
pub use ztna_fleet::{
    evaluate_fleet_compliance, evaluate_ztna_access, summarize_network_health, DevicePosture,
    FleetComplianceReport, FleetPolicySpec, LinkQualitySample, NetworkHealthSummary, ZtnaDecision,
    ZtnaEffect, ZtnaRule,
};

#[cfg(feature = "quic")]
pub use mesh_ca::{
    MeshCa, DEFAULT_CA_VALIDITY, DEFAULT_NODE_CERT_VALIDITY, MESH_CA_CERT_FILE, MESH_CA_KEY_FILE,
};
#[cfg(feature = "quic")]
pub use quic_tunnel::{
    mesh_quic_bind_addr_from_env, parse_mesh_quic_bind, MeshQuicConfig, MeshQuicTrustConfig,
    MeshQuicTrustMode, MeshTlsIdentity, QuicMeshLink, QuicTunnelConfig, QuicTunnelConnector,
    QuicTunnelListener, TrustedMeshPeer, DEFAULT_MESH_QUIC_PORT, MESH_BIND_ENV,
    MESH_QUIC_CA_CERT_FILE, MESH_QUIC_CERT_FILE, MESH_QUIC_CSR_FILE, MESH_QUIC_ISSUER_FILE,
    MESH_QUIC_KEY_FILE, MESH_QUIC_NEXT_KEY_FILE, MESH_QUIC_PORT_ENV, QUIC_TUNNEL_HEADER_LEN,
    QUIC_TUNNEL_VERSION,
};
#[cfg(feature = "quic")]
pub use relay::{
    MeshQuicDirector, MeshQuicPath, MeshRelayConfig, TurnRelaySocket, DEFAULT_RELAY_LIFETIME,
    MESH_RELAY_ENV, MESH_RELAY_PASSWORD_ENV, MESH_RELAY_USERNAME_ENV, TURN_RELAY_QUIC_MTU,
};
#[cfg(feature = "quic")]
pub use revocations::{
    format_serial, leaf_is_revoked, RevocationFeed, RevocationFeedSet, RevocationState,
    RevokedLeaf, MAX_FEED_FUTURE_SKEW, MAX_FEED_VALIDITY, REVOCATION_FEED_VERSION,
    REVOCATION_SIGNATURE_ALGORITHM, REVOCATION_STATE_FILE,
};
