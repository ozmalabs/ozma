//! [`MeshManager`] — WireGuard tunnel management + mDNS peer discovery.
//!
//! # Design
//!
//! Each `MeshManager` instance represents one node in the ozma mesh.  It:
//!
//! 1. Owns a userspace WireGuard tunnel per peer (via `boringtun`).
//! 2. Advertises itself over mDNS (`_ozma-mesh._udp.local`) so other nodes on
//!    the same LAN segment discover each other without a central registry.
//! 3. Maintains a peer table — add/remove peers at runtime.
//! 4. Runs an async receive loop (started by [`MeshManager::start`]) that
//!    decapsulates incoming WireGuard packets and auto-replies to handshakes.
//!
//! # Thread / async safety
//!
//! `MeshManager` is `Send + Sync`.  All mutable peer state is protected by a
//! `tokio::sync::RwLock`.
//!
//! # Example
//!
//! ```rust,no_run
//! use ozma_mesh::{MeshManager, MeshNode};
//!
//! #[tokio::main]
//! async fn main() -> ozma_mesh::error::Result<()> {
//!     let (node, sk) = MeshNode::generate("my-node", "10.200.1.1", 51820);
//!     let mgr = MeshManager::new(node, sk).await?;
//!     mgr.start().await?;
//!     Ok(())
//! }
//! ```

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime};

use boringtun::noise::{Tunn, TunnResult};
use libmdns::{Responder, Service};
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket as TokioUdpSocket;
use tokio::sync::mpsc;
use tokio::sync::{Notify, RwLock};
use tracing::{debug, info, warn};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};

use crate::discovery::{
    normalize_capabilities, normalize_previous_pubkeys, validate_peer_node, MAX_ID_BYTES,
    MDNS_SERVICE_TYPE,
};
use crate::discovery_auth::{ClusterSigningKey, DEFAULT_REFRESH_INTERVAL};
use crate::error::{MeshError, Result};
#[cfg(feature = "quic")]
use crate::mesh_ca::MeshCa;
use crate::node::{MeshNode, WgPrivateKey, WgPublicKey};
#[cfg(feature = "quic")]
use crate::quic_tunnel::MeshTlsIdentity;
#[cfg(feature = "quic")]
use crate::quic_tunnel::{
    MeshQuicConfig, MeshQuicTrustMode, QuicTunnelConnector, QuicTunnelListener, TrustedMeshPeer,
};
#[cfg(feature = "quic")]
use crate::relay::{MeshQuicDirector, MeshQuicPath, MeshRelayConfig};

/// Placeholder so the constructor signature is stable when the crate is built
/// without the `quic` feature. It carries no identity and activates nothing.
#[cfg(not(feature = "quic"))]
#[derive(Clone, Debug, Default)]
pub struct MeshQuicConfig;
use crate::rotation::{validate_grace, KeyRotation, RotationSchedule, RotationStatus};
#[cfg(feature = "quic")]
use crate::transport::format_certificate_fingerprint;
#[cfg(feature = "quic")]
use crate::transport::{compiled_transports, TunnelDescriptor};
use crate::transport::{
    format_transport_list, parse_certificate_fingerprint, MeshLink, MeshLinkStats, MeshTransport,
    MeshTransportGuard, MeshTransportPreference, WG_INNER_MTU,
};

// ── Per-peer state ────────────────────────────────────────────────────────────

/// Interval between `Tunn::update_timers` calls. boringtun rounds its internal
/// timers to seconds, so one tick per second is enough to drive keepalives,
/// rekeys, and session expiry.
const DEFAULT_TIMER_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// A handshake older than WireGuard's `REJECT_AFTER_TIME` cannot be used.
/// boringtun clears the session itself, but the manager also refuses to report
/// `established` past this age so a stale snapshot can never look reachable.
const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(180);

/// Maximum additional bytes boringtun needs for a data packet.
const WIREGUARD_OVERHEAD_BYTES: usize = 148;

fn wireguard_buffer_len(plaintext_len: usize) -> Result<usize> {
    plaintext_len
        .checked_add(WIREGUARD_OVERHEAD_BYTES)
        .ok_or_else(|| MeshError::TunnelError("WireGuard packet size overflows usize".to_owned()))
}

/// The peer link table carries both transports. WireGuard peers get a
/// boringtun tunnel; QUIC peers get an authenticated [`MeshLink`].
fn ensure_wireguard_link(transport: MeshTransport, peer_id: &str) -> Result<()> {
    if transport != MeshTransport::WireGuard {
        return Err(MeshError::TransportUnavailable(format!(
            "peer {peer_id} selected the {transport} mesh transport, but this manager \
             has no QUIC transport configured"
        )));
    }
    Ok(())
}

/// Minimal boringtun surface used by [`MeshManager`]. Extracted so timer
/// driving and expiry can be tested with a fake/clocked tunnel.
pub(crate) trait PeerTunnel: Send + Sync {
    fn decapsulate<'a>(
        &mut self,
        src_addr: Option<IpAddr>,
        datagram: &[u8],
        dst: &'a mut [u8],
    ) -> TunnResult<'a>;

    fn encapsulate<'a>(&mut self, src: &[u8], dst: &'a mut [u8]) -> TunnResult<'a>;

    fn update_timers<'a>(&mut self, dst: &'a mut [u8]) -> TunnResult<'a>;

    fn format_handshake_initiation<'a>(
        &mut self,
        dst: &'a mut [u8],
        force_resend: bool,
    ) -> TunnResult<'a>;

    fn stats(&self) -> (Option<Duration>, usize, usize, f32, Option<u32>);
}

impl PeerTunnel for Tunn {
    fn decapsulate<'a>(
        &mut self,
        src_addr: Option<IpAddr>,
        datagram: &[u8],
        dst: &'a mut [u8],
    ) -> TunnResult<'a> {
        Tunn::decapsulate(self, src_addr, datagram, dst)
    }

    fn encapsulate<'a>(&mut self, src: &[u8], dst: &'a mut [u8]) -> TunnResult<'a> {
        Tunn::encapsulate(self, src, dst)
    }

    fn update_timers<'a>(&mut self, dst: &'a mut [u8]) -> TunnResult<'a> {
        Tunn::update_timers(self, dst)
    }

    fn format_handshake_initiation<'a>(
        &mut self,
        dst: &'a mut [u8],
        force_resend: bool,
    ) -> TunnResult<'a> {
        Tunn::format_handshake_initiation(self, dst, force_resend)
    }

    fn stats(&self) -> (Option<Duration>, usize, usize, f32, Option<u32>) {
        Tunn::stats(self)
    }
}

/// Creates the userspace tunnel for one peer.  Injectable so rotation and
/// rollback can be tested without real key material or a network.
pub(crate) trait TunnelFactory: Send + Sync {
    fn create(
        &self,
        local_key: &WgPrivateKey,
        peer: &MeshNode,
        index: u32,
    ) -> Result<Box<dyn PeerTunnel>>;
}

/// Real boringtun factory used in production.
struct BoringtunTunnelFactory;

impl TunnelFactory for BoringtunTunnelFactory {
    fn create(
        &self,
        local_key: &WgPrivateKey,
        peer: &MeshNode,
        index: u32,
    ) -> Result<Box<dyn PeerTunnel>> {
        let local_sk = StaticSecret::from(local_key.to_bytes());
        let peer_pk_bytes = peer.wg_pubkey.to_bytes()?;
        let peer_pk = X25519PublicKey::from(peer_pk_bytes);
        // Tunn::new(static_private, peer_public, preshared_key, keepalive, index, rate_limiter)
        let tunnel = Tunn::new(
            local_sk,
            peer_pk,
            None,     // no preshared key
            Some(25), // persistent keepalive every 25 s
            index,
            None,
        );
        Ok(Box::new(tunnel))
    }
}

pub(crate) struct PeerState {
    node: MeshNode,
    /// WireGuard UDP underlay endpoint actually used for this peer. The
    /// `MeshNode::mesh_ip` remains its overlay identity/address and is never
    /// used to infer the endpoint when an explicit candidate is configured.
    endpoint: SocketAddr,
    /// boringtun userspace WireGuard tunnel for this peer, using the current
    /// local private key. `None` for QUIC-transport peers.
    tunnel: Option<Box<dyn PeerTunnel>>,
    /// Outbound authenticated QUIC link (this node dialled the peer).
    quic_outbound: Option<Arc<dyn MeshLink>>,
    /// Inbound authenticated QUIC link (the peer dialled this node).
    quic_inbound: Option<Arc<dyn MeshLink>>,
    /// Old-key tunnel kept only for the bounded rotation grace window so
    /// in-flight handshakes can complete.
    grace_tunnel: Option<Box<dyn PeerTunnel>>,
    /// Monotonic deadline for `grace_tunnel`.
    grace_expires: Option<Instant>,
    /// Whether this peer came from static configuration or discovery.
    origin: PeerOrigin,
    /// Capabilities advertised by a discovered peer.
    capabilities: Vec<String>,
}

impl PeerState {
    fn quic_link(&self) -> Option<&Arc<dyn MeshLink>> {
        self.quic_outbound
            .as_ref()
            .filter(|link| link.is_established())
            .or_else(|| {
                self.quic_inbound
                    .as_ref()
                    .filter(|link| link.is_established())
            })
    }

    /// Aggregate counters across both directions of the QUIC relationship.
    fn quic_stats(&self) -> Option<MeshLinkStats> {
        let links: Vec<&Arc<dyn MeshLink>> =
            [self.quic_outbound.as_ref(), self.quic_inbound.as_ref()]
                .into_iter()
                .flatten()
                .filter(|link| link.is_established())
                .collect();
        let mut links = links.into_iter();
        let mut stats = links.next()?.stats();
        for link in links {
            let other = link.stats();
            stats.established = true;
            stats.tx_bytes = stats.tx_bytes.saturating_add(other.tx_bytes);
            stats.rx_bytes = stats.rx_bytes.saturating_add(other.rx_bytes);
            stats.tx_packets = stats.tx_packets.saturating_add(other.tx_packets);
            stats.rx_packets = stats.rx_packets.saturating_add(other.rx_packets);
            stats.loss = stats.loss.max(other.loss);
            stats.rtt_ms = match (stats.rtt_ms, other.rtt_ms) {
                (Some(current), Some(other)) => Some(current.min(other)),
                (current, other) => current.or(other),
            };
        }
        Some(stats)
    }
}

/// Where a peer entry came from.
///
/// Static peers (`--mesh-peer`) are authoritative. Discovered peers are
/// additive and can only be added/updated/removed by the discovery reconciler.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PeerOrigin {
    #[default]
    Static,
    Discovered,
}

/// Read-only snapshot of one peer's tunnel, returned by
/// [`MeshManager::peer_statuses`].
///
/// `established` is only true after boringtun reports a completed handshake;
/// merely adding a peer never claims an active tunnel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PeerStatus {
    /// Peer identity as registered.
    pub node: MeshNode,
    /// Whether the peer was statically configured or discovered.
    #[serde(default)]
    pub origin: PeerOrigin,
    /// Capabilities advertised by a discovered peer.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// UDP endpoint used for this peer's WireGuard transport.
    #[serde(default)]
    pub endpoint: String,
    /// Whether a WireGuard handshake has completed.
    pub established: bool,
    /// Seconds since the last handshake (`None` before the first one).
    pub last_handshake_age_secs: Option<u64>,
    /// Data bytes sent through the tunnel.
    pub tx_bytes: usize,
    /// Data bytes received through the tunnel.
    pub rx_bytes: usize,
    /// boringtun's estimated packet loss in `0.0..=1.0`.
    pub loss: f32,
    /// Last handshake RTT in milliseconds, when known.
    pub rtt_ms: Option<u32>,
}

/// Bound on decapsulated packets waiting for a packet pump.
pub const DEFAULT_PACKET_QUEUE: usize = 256;

/// Result of adding a discovered peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerChange {
    /// A new discovered peer and tunnel were created.
    Added,
    /// The advertisement was identical; nothing changed.
    Unchanged,
    /// The same authorized peer changed endpoint; its tunnel was replaced.
    Updated { previous: MeshNode },
}

// ── QUIC runtime ─────────────────────────────────────────────────────────────

#[cfg(feature = "quic")]
struct MeshQuicRuntime {
    listener: Arc<QuicTunnelListener>,
    /// Listener whose underlay is a TURN allocation, when one was granted.
    relay_listener: Option<Arc<QuicTunnelListener>>,
    connector: QuicTunnelConnector,
    relay: Option<MeshRelayConfig>,
    fingerprint: Arc<StdMutex<String>>,
    trust_mode: Arc<StdMutex<MeshQuicTrustMode>>,
    /// Local CA key, when this node issues/rotates its own node certificate.
    signing_ca: Option<Arc<MeshCa>>,
    /// Serializes identity rotations (key/cert persistence is per-file atomic).
    rotation: StdMutex<()>,
    /// Inbound links accepted before the peer record was installed.
    pending_inbound: Arc<StdMutex<HashMap<String, Arc<dyn MeshLink>>>>,
}

#[cfg(feature = "quic")]
impl MeshQuicRuntime {
    fn take_pending_inbound(&self, peer_id: &str) -> Option<Arc<dyn MeshLink>> {
        self.pending_inbound
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(peer_id)
    }

    fn listeners(&self) -> impl Iterator<Item = &Arc<QuicTunnelListener>> {
        std::iter::once(&self.listener).chain(self.relay_listener.iter())
    }
}

// ── Lock-protected inner state ────────────────────────────────────────────────

pub(crate) struct Inner {
    pub(crate) peers: HashMap<String, PeerState>,
    pub(crate) next_peer_index: u32,
}

// ── mDNS advertising ─────────────────────────────────────────────────────────

/// A registered `_ozma-mesh._udp.local` advertisement for one node.
///
/// Keeping the responder and service handles together lets both the userspace
/// manager and the kernel backend advertise the same identity without owning a
/// userspace WireGuard socket.
pub struct MeshAdvertiser {
    responder: Option<Responder>,
    service: Option<Service>,
    port: u16,
    node: MeshNode,
    previous_public_keys: Vec<String>,
    capabilities: Vec<String>,
    signer: Option<Arc<ClusterSigningKey>>,
    signed_at: Option<Instant>,
    refresh_interval: Duration,
}

impl MeshAdvertiser {
    /// Register this node's mesh identity on the local network.
    pub fn new(node: &MeshNode, port: u16, capabilities: &[String]) -> Result<Self> {
        Self::new_with_previous_and_signer(node, &[], port, capabilities, None)
    }

    /// Register this node's mesh identity, optionally publishing the previous
    /// public key while a rotation grace window is open.
    ///
    /// Only public keys are advertised; the private key never leaves the
    /// backend.
    pub fn new_with_previous(
        node: &MeshNode,
        previous_public_keys: &[String],
        port: u16,
        capabilities: &[String],
    ) -> Result<Self> {
        Self::new_with_previous_and_signer(node, previous_public_keys, port, capabilities, None)
    }

    /// Register a possibly cluster-signed advertisement.
    ///
    /// When `signer` is present the TXT record carries `key_id`, `ts`, `nonce`,
    /// and `sig` over the canonical advertisement payload. The signing key is
    /// retained only to refresh the signature before it goes stale; it is never
    /// placed in TXT or status.
    pub fn new_with_previous_and_signer(
        node: &MeshNode,
        previous_public_keys: &[String],
        port: u16,
        capabilities: &[String],
        signer: Option<Arc<ClusterSigningKey>>,
    ) -> Result<Self> {
        let mut advertiser = Self {
            responder: None,
            service: None,
            port,
            node: node.clone(),
            previous_public_keys: previous_public_keys.to_vec(),
            capabilities: capabilities.to_vec(),
            signer,
            signed_at: None,
            refresh_interval: DEFAULT_REFRESH_INTERVAL,
        };
        advertiser.register()?;
        Ok(advertiser)
    }

    /// Replace the advertised node record and re-register mDNS.
    ///
    /// Used after a QUIC identity rotation so the TXT record carries the new
    /// leaf fingerprint. No private material is advertised.
    pub fn set_node(&mut self, node: &MeshNode) -> Result<()> {
        self.node = node.clone();
        self.register()
    }

    fn register(&mut self) -> Result<()> {
        // Drop the old responder before binding a replacement on port 5353.
        self.service = None;
        self.responder = None;

        let properties = advertisement_properties(
            &self.node,
            &self.previous_public_keys,
            self.port,
            &self.capabilities,
            self.signer.as_deref(),
            SystemTime::now(),
        )?;
        let responder = Responder::new().map_err(|e| MeshError::Mdns(e.to_string()))?;
        let instance = mdns_instance_name(&self.node.id);
        let property_refs: Vec<&str> = properties.iter().map(String::as_str).collect();
        let service = responder.register(
            MDNS_SERVICE_TYPE.to_owned(),
            instance,
            self.port,
            &property_refs,
        );
        self.responder = Some(responder);
        self.service = Some(service);
        self.signed_at = self.signer.as_ref().map(|_| Instant::now());
        Ok(())
    }

    /// Re-sign and re-register the advertisement when its signature is nearing
    /// expiry. Unsigned advertisers never refresh. Returns whether a new
    /// advertisement was registered.
    pub fn refresh(&mut self, now: Instant) -> Result<bool> {
        if self.signer.is_none() {
            return Ok(false);
        }
        if self
            .signed_at
            .is_some_and(|signed| now.saturating_duration_since(signed) < self.refresh_interval)
        {
            return Ok(false);
        }
        self.register()?;
        Ok(true)
    }

    /// Override the signed-advertisement refresh cadence (tests/diagnostics).
    pub fn set_refresh_interval(&mut self, interval: Duration) {
        self.refresh_interval = interval;
    }

    /// UDP port advertised for this node.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Public cluster key id, when this advertisement is signed.
    pub fn cluster_key_id(&self) -> Option<&str> {
        self.signer.as_ref().map(|signer| signer.key_id())
    }
}

/// Build the bounded TXT properties for one mesh advertisement.
///
/// Public so tests can assert the signed TXT stays well below DNS limits. The
/// function never returns private key material.
pub fn advertisement_properties(
    node: &MeshNode,
    previous_public_keys: &[String],
    port: u16,
    capabilities: &[String],
    signer: Option<&ClusterSigningKey>,
    now: SystemTime,
) -> Result<Vec<String>> {
    // Canonical identity values must match what the verifier reconstructs from
    // the (trimmed) TXT record, and must not be able to inject payload lines.
    let id = node.id.trim();
    let mesh_ip = node
        .mesh_ip
        .trim()
        .parse::<Ipv4Addr>()
        .map_err(|_| {
            MeshError::DiscoveryInvalid(format!("mesh IPv4 address {:?} is invalid", node.mesh_ip))
        })?
        .to_string();
    let wg_pubkey = node.wg_pubkey.0.trim();
    if id.is_empty() || id.len() > MAX_ID_BYTES || id.chars().any(char::is_control) {
        return Err(MeshError::DiscoveryInvalid(
            "mesh node id must be non-empty, bounded, and free of control characters".to_owned(),
        ));
    }
    WgPublicKey(wg_pubkey.to_owned()).to_bytes()?;
    let mut properties = vec![
        format!("id={id}"),
        format!("mesh_ip={mesh_ip}"),
        format!("pubkey={wg_pubkey}"),
        format!("wg_port={port}"),
        format!(
            "mesh_transports={}",
            format_transport_list(&node.mesh_transports)
        ),
        "proto=1".to_owned(),
    ];
    if node.mesh_quic_port != 0 {
        properties.push(format!("mesh_quic_port={}", node.mesh_quic_port));
    }
    if let Some(fingerprint) = &node.mesh_quic_fingerprint {
        parse_certificate_fingerprint(fingerprint)?;
        properties.push(format!("mesh_quic_fingerprint={fingerprint}"));
    }
    if let Some(endpoint) = &node.mesh_quic_relay_endpoint {
        let address: SocketAddr = endpoint.trim().parse().map_err(|_| {
            MeshError::DiscoveryInvalid(format!(
                "mesh QUIC relay endpoint {endpoint:?} is not IP:PORT"
            ))
        })?;
        if address.port() == 0 {
            return Err(MeshError::DiscoveryInvalid(
                "mesh QUIC relay endpoint has a zero port".to_owned(),
            ));
        }
        properties.push(format!("mesh_quic_relay_endpoint={address}"));
    }

    let previous = normalize_previous_pubkeys(previous_public_keys, wg_pubkey)?;
    if !previous.is_empty() {
        // Bounded: the whole TXT record must stay well below one DNS
        // character-string limit for practical responders.
        properties.push(format!("prev_pubkey={}", previous.join(",")));
    }

    if let Some(signer) = signer {
        // The signed form canonicalises capabilities identically on both sides
        // (validated, sorted, bounded).
        let capabilities = normalize_capabilities(capabilities)?;
        if !capabilities.is_empty() {
            properties.push(format!("cap={}", capabilities.join(",")));
        }
        let auth =
            signer.sign_advertisement(id, &mesh_ip, wg_pubkey, port, &previous, &capabilities, now);
        properties.push(format!("key_id={}", auth.key_id));
        properties.push(format!("ts={}", auth.timestamp));
        properties.push(format!("nonce={}", auth.nonce));
        properties.push(format!("sig={}", auth.signature));
    } else {
        let capability_text = mdns_capability_text(capabilities);
        if !capability_text.is_empty() {
            properties.push(format!("cap={capability_text}"));
        }
    }
    Ok(properties)
}

// ── MeshManager ───────────────────────────────────────────────────────────────

/// Manages WireGuard peers and mDNS advertising for one ozma mesh node.
pub struct MeshManager {
    /// Current node identity. The public key changes on rotation.
    identity: Arc<StdMutex<MeshNode>>,

    pub(crate) inner: Arc<RwLock<Inner>>,

    /// UDP socket used to send/receive WireGuard-encapsulated packets.
    pub socket: Arc<UdpSocket>,

    /// mDNS responder + service registration handles, kept alive for the
    /// lifetime of the manager.
    ///
    /// `libmdns::Responder` contains a `RefCell` and is therefore `Send` but
    /// not `Sync`. Wrapping the handles in a `Mutex` keeps `MeshManager`
    /// `Sync`, so node services can call it from `Send` async trait methods.
    _mdns: Arc<StdMutex<Option<MeshAdvertiser>>>,

    /// Capabilities included in every mDNS (re-)registration.
    capabilities: Arc<Vec<String>>,

    /// Optional shared cluster signing key. Only the advertiser uses it; it is
    /// never serialised or logged.
    signer: Option<Arc<ClusterSigningKey>>,

    /// Current and grace-window key lineage.
    rotation: Arc<StdMutex<KeyRotation>>,

    /// Serialises rotations (the std key mutex cannot be held across awaits).
    rotation_op: Arc<tokio::sync::Mutex<()>>,

    /// Serialises failover drains and guard switches for one manager.
    failover_op: Arc<tokio::sync::Mutex<()>>,

    /// Tunnel constructor seam (real boringtun in production).
    factory: Arc<dyn TunnelFactory>,

    /// Whether the receive loop is currently running.
    started: Arc<AtomicBool>,

    /// Wakes the receive loop so [`MeshManager::stop`] can end it.
    stop_notify: Arc<Notify>,

    /// Bounded channel of decapsulated IPv4 packets for the packet pump.
    packet_tx: mpsc::Sender<Vec<u8>>,
    /// Taken once by [`MeshManager::take_packet_receiver`].
    packet_rx: StdMutex<Option<mpsc::Receiver<Vec<u8>>>>,
    /// Packets dropped because the packet queue was full or no pump subscribed.
    packet_drops: Arc<AtomicU64>,

    /// How often every peer tunnel's timers are driven.
    timer_poll_interval: Duration,

    /// Age after which a handshake is no longer reported as established.
    handshake_timeout: Duration,

    /// `OZMA_MESH_TRANSPORT` preference used for every peer link.
    transport_preference: MeshTransportPreference,

    /// Transports this manager can actually activate (QUIC only when a
    /// listener/connector was provisioned).
    local_transports: Vec<MeshTransport>,

    /// Provisioned QUIC listener + connector. `None` keeps WireGuard-only
    /// behaviour and never advertises QUIC.
    #[cfg(feature = "quic")]
    quic: Option<Arc<MeshQuicRuntime>>,

    /// At most one active transport per peer.
    transports: Arc<MeshTransportGuard>,
}

impl MeshManager {
    /// Create a new `MeshManager` for `node`, using `private_key` as the local
    /// WireGuard identity.
    ///
    /// Binds a non-blocking UDP socket on `node.wg_port` (use `0` for an
    /// OS-assigned ephemeral port) and registers an mDNS service
    /// `_ozma-mesh._udp.local` advertising the node's id, mesh IP, public key,
    /// and WireGuard endpoint.
    pub async fn new(node: MeshNode, private_key: WgPrivateKey) -> Result<Self> {
        Self::new_with_capabilities(node, private_key, Vec::new()).await
    }

    /// Like [`MeshManager::new`], with node capabilities included in the mDNS
    /// TXT record.
    pub async fn new_with_capabilities(
        node: MeshNode,
        private_key: WgPrivateKey,
        capabilities: Vec<String>,
    ) -> Result<Self> {
        Self::new_with_capabilities_and_signer(node, private_key, capabilities, None).await
    }

    /// Like [`MeshManager::new_with_capabilities`], with an optional shared
    /// cluster key that signs every mDNS advertisement.
    pub async fn new_with_capabilities_and_signer(
        node: MeshNode,
        private_key: WgPrivateKey,
        capabilities: Vec<String>,
        signer: Option<Arc<ClusterSigningKey>>,
    ) -> Result<Self> {
        Self::new_with_capabilities_and_signer_and_transport(
            node,
            private_key,
            capabilities,
            signer,
            MeshTransportPreference::Auto,
        )
        .await
    }

    /// Like [`MeshManager::new_with_capabilities_and_signer`], with the local
    /// mesh transport preference used for every peer link.
    pub async fn new_with_capabilities_and_signer_and_transport(
        node: MeshNode,
        private_key: WgPrivateKey,
        capabilities: Vec<String>,
        signer: Option<Arc<ClusterSigningKey>>,
        transport_preference: MeshTransportPreference,
    ) -> Result<Self> {
        Self::new_with_capabilities_signer_transport_and_quic(
            node,
            private_key,
            capabilities,
            signer,
            transport_preference,
            None,
        )
        .await
    }

    /// Full constructor with an optional provisioned QUIC identity/listener.
    ///
    /// With `quic = Some`, the listener binds before the mDNS advertisement so
    /// the TXT record carries the real QUIC port and certificate fingerprint.
    /// Without it the manager is WireGuard-only and stops advertising QUIC.
    pub async fn new_with_capabilities_signer_transport_and_quic(
        mut node: MeshNode,
        private_key: WgPrivateKey,
        capabilities: Vec<String>,
        signer: Option<Arc<ClusterSigningKey>>,
        transport_preference: MeshTransportPreference,
        quic: Option<MeshQuicConfig>,
    ) -> Result<Self> {
        // Bind the WireGuard UDP socket on all interfaces.
        // Use port 0 to let the OS pick an ephemeral port when wg_port == 0.
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), node.wg_port);
        let socket = UdpSocket::bind(bind_addr)
            .map_err(|e| MeshError::TunnelError(format!("bind {bind_addr}: {e}")))?;
        socket
            .set_nonblocking(true)
            .map_err(|e| MeshError::TunnelError(format!("set_nonblocking: {e}")))?;

        let actual_port = socket.local_addr()?.port();

        #[cfg(feature = "quic")]
        let quic_runtime = match quic {
            Some(config) => {
                let trust_mode = config.trust_mode()?;
                let fingerprint = config.identity.fingerprint();
                let listener =
                    QuicTunnelListener::bind_dynamic_from_config(config.bind_addr, &config)?;
                let quic_port = listener.local_addr()?.port();
                let connector = QuicTunnelConnector::from_config(&config)?;
                let signing_ca = config.signing_ca.clone();
                let relay = config.relay.clone();
                let mut relay_listener = None;
                node.mesh_quic_relay_endpoint = None;
                if let Some(relay_config) = relay.clone() {
                    match QuicTunnelListener::bind_relayed_dynamic_from_config(
                        &config,
                        &relay_config,
                    )
                    .await
                    {
                        Ok(relayed) => {
                            if let Some(endpoint) = relayed.relay_endpoint() {
                                node.mesh_quic_relay_endpoint = Some(endpoint.to_string());
                                info!(
                                    node_id = %node.id,
                                    relay_endpoint = %endpoint,
                                    server = %relay_config.server_authority(),
                                    "MeshManager: QUIC mesh relay allocation succeeded"
                                );
                            }
                            relay_listener = Some(Arc::new(relayed));
                        }
                        Err(error) => {
                            warn!(
                                node_id = %node.id,
                                error = %error,
                                "MeshManager: TURN relay allocation failed; not advertising a relay endpoint"
                            );
                        }
                    }
                }
                node.mesh_quic_port = quic_port;
                node.mesh_quic_fingerprint = Some(fingerprint.clone());
                if !node.mesh_transports.contains(&MeshTransport::Quic) {
                    node.mesh_transports.push(MeshTransport::Quic);
                }
                if !node.mesh_transports.contains(&MeshTransport::WireGuard) {
                    node.mesh_transports.push(MeshTransport::WireGuard);
                }
                info!(
                    node_id = %node.id,
                    quic_port,
                    fingerprint = %fingerprint,
                    trust_mode = %trust_mode,
                    "MeshManager: QUIC mesh listener bound"
                );
                Some(Arc::new(MeshQuicRuntime {
                    listener: Arc::new(listener),
                    relay_listener,
                    connector,
                    relay,
                    fingerprint: Arc::new(StdMutex::new(fingerprint)),
                    trust_mode: Arc::new(StdMutex::new(trust_mode)),
                    signing_ca,
                    rotation: StdMutex::new(()),
                    pending_inbound: Arc::new(StdMutex::new(HashMap::new())),
                }))
            }
            None => {
                node.mesh_quic_port = 0;
                node.mesh_quic_fingerprint = None;
                node.mesh_quic_relay_endpoint = None;
                node.mesh_transports
                    .retain(|transport| *transport != MeshTransport::Quic);
                if node.mesh_transports.is_empty() {
                    node.mesh_transports.push(MeshTransport::WireGuard);
                }
                None
            }
        };
        #[cfg(not(feature = "quic"))]
        {
            node.mesh_quic_port = 0;
            node.mesh_quic_fingerprint = None;
            node.mesh_transports
                .retain(|transport| *transport != MeshTransport::Quic);
            if node.mesh_transports.is_empty() {
                node.mesh_transports.push(MeshTransport::WireGuard);
            }
            let _ = quic;
        }

        #[cfg(feature = "quic")]
        let local_transports = if quic_runtime.is_some() {
            compiled_transports()
        } else {
            vec![MeshTransport::WireGuard]
        };
        #[cfg(not(feature = "quic"))]
        let local_transports = vec![MeshTransport::WireGuard];

        info!(
            node_id = %node.id,
            mesh_ip = %node.mesh_ip,
            wg_port = actual_port,
            pubkey = %node.wg_pubkey,
            "MeshManager: WireGuard socket bound"
        );

        // Advertise over a dedicated mesh service type so the node's
        // controller-facing `_ozma._udp` record (HTTP port/TXT) is untouched.
        let advertiser = MeshAdvertiser::new_with_previous_and_signer(
            &node,
            &[],
            actual_port,
            &capabilities,
            signer.clone(),
        )?;

        if signer.is_some() {
            info!(
                node_id = %node.id,
                cluster_key_id = %advertiser.cluster_key_id().unwrap_or(""),
                "MeshManager: signed mDNS service registered (_ozma-mesh._udp.local)"
            );
        } else {
            info!(
                node_id = %node.id,
                "MeshManager: mDNS service registered (_ozma-mesh._udp.local)"
            );
        }

        let (packet_tx, packet_rx) = mpsc::channel(DEFAULT_PACKET_QUEUE);
        let rotation = Arc::new(StdMutex::new(KeyRotation::new(private_key)));

        let manager = Self {
            identity: Arc::new(StdMutex::new(node)),
            inner: Arc::new(RwLock::new(Inner {
                peers: HashMap::new(),
                next_peer_index: 0,
            })),
            socket: Arc::new(socket),
            _mdns: Arc::new(StdMutex::new(Some(advertiser))),
            capabilities: Arc::new(capabilities),
            signer,
            rotation,
            rotation_op: Arc::new(tokio::sync::Mutex::new(())),
            failover_op: Arc::new(tokio::sync::Mutex::new(())),
            factory: Arc::new(BoringtunTunnelFactory),
            started: Arc::new(AtomicBool::new(false)),
            stop_notify: Arc::new(Notify::new()),
            packet_tx,
            packet_rx: StdMutex::new(Some(packet_rx)),
            packet_drops: Arc::new(AtomicU64::new(0)),
            timer_poll_interval: DEFAULT_TIMER_POLL_INTERVAL,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            transport_preference,
            local_transports,
            #[cfg(feature = "quic")]
            quic: quic_runtime,
            transports: Arc::new(MeshTransportGuard::default()),
        };
        manager.spawn_quic_accept_loop();
        Ok(manager)
    }

    /// Select the single transport for `peer`.
    ///
    /// `auto` prefers WireGuard only when both this build and the peer list
    /// it; otherwise QUIC is selected. Explicit `wg`/`quic` never silently
    /// fall back and return a typed error when either side lacks it.
    pub fn select_transport(&self, peer: &MeshNode) -> Result<MeshTransport> {
        self.transport_preference
            .select(&self.local_transports, &peer.mesh_transports)
    }

    /// Transport currently active for a peer, if any.
    pub fn active_transport(&self, peer_id: &str) -> Option<MeshTransport> {
        self.transports.active(peer_id)
    }

    /// Smallest effective inner MTU across the active peer links.
    ///
    /// A single mesh TUN serves all peers, so it must respect the narrowest
    /// established QUIC datagram budget. WireGuard uses its fixed inner MTU.
    /// An active QUIC peer without a live link, or an empty peer set, cannot
    /// provide a trustworthy MTU and returns a typed error.
    pub async fn packet_mtu(&self) -> Result<usize> {
        let guard = self.inner.read().await;
        let mut mtu = None;
        for (peer_id, peer) in &guard.peers {
            let peer_mtu = match self.transports.active(peer_id) {
                Some(MeshTransport::WireGuard) => WG_INNER_MTU,
                Some(MeshTransport::Quic) => {
                    peer.quic_link().map(|link| link.mtu()).ok_or_else(|| {
                        MeshError::TransportUnavailable(format!(
                            "active QUIC peer {peer_id} has no established link MTU"
                        ))
                    })?
                }
                None => {
                    return Err(MeshError::TransportUnavailable(format!(
                        "mesh peer {peer_id} has no active transport MTU"
                    )))
                }
            };
            mtu = Some(mtu.map_or(peer_mtu, |current: usize| current.min(peer_mtu)));
        }
        mtu.ok_or_else(|| {
            MeshError::TransportUnavailable(
                "no active mesh peer link is available to determine the packet MTU".to_owned(),
            )
        })
    }

    /// Fail over a peer after its active link failed.
    ///
    /// Only the `auto` preference fails over. An explicit `wg`/`quic`
    /// preference is a typed [`MeshError::TransportConflict`]; it never
    /// switches silently. The failed link is drained and closed before the
    /// replacement is dialled, and the guard is switched atomically, so two
    /// transports are never active for the same peer.
    ///
    /// When no different transport is available, a failed QUIC link is
    /// re-dialled on the same transport so the direct-first/TURN-second path
    /// selection can pick a relay. A failed WireGuard link with no alternate
    /// transport is an error rather than an endless retry.
    pub async fn failover_transport(
        &self,
        peer_id: &str,
        failed: MeshTransport,
    ) -> Result<MeshTransport> {
        let _failover = self.failover_op.lock().await;
        if self.transport_preference != MeshTransportPreference::Auto {
            return Err(MeshError::TransportConflict(format!(
                "peer {peer_id} is pinned to {}; explicit mesh transports never fail over",
                match self.transport_preference {
                    MeshTransportPreference::WireGuard => "wg",
                    MeshTransportPreference::Quic => "quic",
                    MeshTransportPreference::Auto => "auto",
                }
            )));
        }

        let (peer, endpoint, links) = {
            let mut guard = self.inner.write().await;
            let Some(state) = guard.peers.get_mut(peer_id) else {
                return Err(MeshError::PeerNotFound(peer_id.to_owned()));
            };
            let active = self.transports.active(peer_id).ok_or_else(|| {
                MeshError::TransportConflict(format!(
                    "peer {peer_id} has no active transport to fail over"
                ))
            })?;
            if active != failed {
                return Err(MeshError::TransportConflict(format!(
                    "peer {peer_id} is active on {active}, not the failed {failed}"
                )));
            }
            let peer = state.node.clone();
            let endpoint = state.endpoint;
            let links: Vec<Arc<dyn MeshLink>> =
                [state.quic_outbound.take(), state.quic_inbound.take()]
                    .into_iter()
                    .flatten()
                    .collect();
            // Drop the WireGuard tunnel only after the QUIC handles were taken;
            // the caller closes the QUIC links before dialling the replacement.
            state.tunnel.take();
            (peer, endpoint, links)
        };

        for link in links {
            let _ = link.close().await;
        }

        let next = match self.failover_target(&peer, failed) {
            Ok(next) => next,
            Err(error) => {
                self.transports.deactivate(peer_id);
                return Err(error);
            }
        };
        let underlay = match endpoint {
            SocketAddr::V4(address) => Some(*address.ip()),
            SocketAddr::V6(_) => None,
        };
        let quic_link = match next {
            MeshTransport::Quic => match self.connect_quic(&peer, underlay).await {
                Ok(link) => Some(link),
                Err(error) => {
                    self.transports.deactivate(peer_id);
                    return Err(error);
                }
            },
            MeshTransport::WireGuard => None,
        };
        let tunnel = if next == MeshTransport::WireGuard {
            let mut guard = self.inner.write().await;
            match self.create_tunnel(&peer, &mut guard) {
                Ok(tunnel) => Some(tunnel),
                Err(error) => {
                    drop(guard);
                    self.transports.deactivate(peer_id);
                    return Err(error);
                }
            }
        } else {
            None
        };

        if let Err(error) = self.transports.switch(peer_id, failed, next) {
            if let Some(link) = quic_link.as_ref() {
                let _ = link.close().await;
            }
            return Err(error);
        }

        let pending = self.take_pending_quic_inbound(peer_id);
        {
            let mut guard = self.inner.write().await;
            let Some(state) = guard.peers.get_mut(peer_id) else {
                drop(guard);
                self.transports.deactivate(peer_id);
                if let Some(link) = quic_link.as_ref() {
                    let _ = link.close().await;
                }
                return Err(MeshError::PeerNotFound(peer_id.to_owned()));
            };
            state.tunnel = tunnel;
            state.quic_outbound = quic_link.clone();
            state.quic_inbound = pending.clone();
        }
        for link in [quic_link.as_ref(), pending.as_ref()].into_iter().flatten() {
            spawn_quic_link_receiver(
                Arc::clone(link),
                self.packet_tx.clone(),
                Arc::clone(&self.packet_drops),
            );
        }
        info!(
            peer_id = %peer_id,
            from = %failed,
            to = %next,
            "MeshManager: mesh transport failed over"
        );
        Ok(next)
    }

    /// Pick the replacement transport after `failed` was drained.
    ///
    /// `auto` excludes the failed transport first. A QUIC-only peer keeps QUIC
    /// so the connector can fall back from a direct socket to TURN; a
    /// WireGuard-only peer has nothing left and gets a typed error.
    fn failover_target(&self, peer: &MeshNode, failed: MeshTransport) -> Result<MeshTransport> {
        let local: Vec<MeshTransport> = self
            .local_transports
            .iter()
            .copied()
            .filter(|transport| *transport != failed)
            .collect();
        let remote: Vec<MeshTransport> = peer
            .mesh_transports
            .iter()
            .copied()
            .filter(|transport| *transport != failed)
            .collect();
        if local.is_empty() || remote.is_empty() {
            if failed == MeshTransport::Quic {
                return Ok(MeshTransport::Quic);
            }
            return Err(MeshError::TransportUnavailable(format!(
                "no alternate mesh transport after {failed} failed for peer {}",
                peer.id
            )));
        }
        MeshTransportPreference::Auto.select(&local, &remote)
    }

    /// Local transport preference.
    pub fn transport_preference(&self) -> MeshTransportPreference {
        self.transport_preference
    }

    /// Transports this manager can actually activate.
    pub fn local_transports(&self) -> &[MeshTransport] {
        &self.local_transports
    }

    /// Bound QUIC mesh listener port, when provisioned.
    pub fn quic_port(&self) -> Option<u16> {
        #[cfg(feature = "quic")]
        {
            self.quic
                .as_ref()
                .and_then(|runtime| runtime.listener.local_addr().ok())
                .map(|address| address.port())
                .or_else(|| {
                    let port = self.node().mesh_quic_port;
                    (port != 0).then_some(port)
                })
        }
        #[cfg(not(feature = "quic"))]
        {
            None
        }
    }

    /// Local certificate fingerprint advertised to peers, when provisioned.
    pub fn quic_fingerprint(&self) -> Option<String> {
        #[cfg(feature = "quic")]
        {
            self.quic
                .as_ref()
                .map(|runtime| {
                    runtime
                        .fingerprint
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .clone()
                })
                .or_else(|| self.node().mesh_quic_fingerprint)
        }
        #[cfg(not(feature = "quic"))]
        {
            None
        }
    }

    /// Relayed QUIC endpoint, present only after a successful allocation.
    pub fn quic_relay_endpoint(&self) -> Option<SocketAddr> {
        #[cfg(feature = "quic")]
        {
            self.quic
                .as_ref()
                .and_then(|runtime| runtime.relay_listener.as_ref())
                .and_then(|listener| listener.relay_endpoint())
                .or_else(|| {
                    self.node()
                        .mesh_quic_relay_endpoint
                        .and_then(|endpoint| endpoint.parse().ok())
                })
        }
        #[cfg(not(feature = "quic"))]
        {
            None
        }
    }

    /// Trust mode used by the QUIC listener/connector, when provisioned.
    #[cfg(feature = "quic")]
    pub fn quic_trust_mode(&self) -> Option<MeshQuicTrustMode> {
        self.quic.as_ref().map(|runtime| {
            runtime
                .trust_mode
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        })
    }

    /// Rotate the local QUIC node certificate through the configured mesh CA.
    ///
    /// A fresh key/certificate is issued and persisted (`0600`), the listener
    /// reloads its TLS server configuration and the connector uses the new
    /// identity for its next dial. Existing QUIC links keep their original
    /// session. Peers that trust the CA need no re-pinning. Returns the new
    /// leaf fingerprint.
    ///
    /// Emits a secret-free `mesh.identity.rotated` structured log event.
    pub fn rotate_identity(&self) -> Result<String> {
        #[cfg(feature = "quic")]
        {
            let runtime = self.quic.as_ref().ok_or_else(|| {
                MeshError::TransportUnavailable(
                    "this manager has no QUIC mesh listener configured".to_owned(),
                )
            })?;
            let _rotation = runtime
                .rotation
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let ca = runtime.signing_ca.as_ref().ok_or_else(|| {
                MeshError::RotationInvalid(
                    "mesh QUIC identity is self-signed; configure a mesh signing CA to rotate"
                        .to_owned(),
                )
            })?;
            let current = runtime.listener.identity();
            let rotated = current.rotate(ca)?;
            for listener in runtime.listeners() {
                listener.reload_identity(rotated.clone())?;
            }
            runtime.connector.set_identity(rotated.clone());
            let fingerprint = rotated.fingerprint();
            *runtime
                .fingerprint
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = fingerprint.clone();
            let node = {
                let mut node = self
                    .identity
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                node.mesh_quic_fingerprint = Some(fingerprint.clone());
                node.clone()
            };
            if let Some(advertiser) = self
                ._mdns
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_mut()
            {
                advertiser.set_node(&node)?;
            }
            info!(
                event = "mesh.identity.rotated",
                node_id = %node.id,
                fingerprint = %fingerprint,
                ca_fingerprint = %ca.fingerprint(),
                "MeshManager: mesh QUIC identity rotated"
            );
            Ok(fingerprint)
        }
        #[cfg(not(feature = "quic"))]
        {
            Err(MeshError::TransportUnavailable(
                "this build has no QUIC mesh transport".to_owned(),
            ))
        }
    }

    /// Reload a controller-issued identity and, optionally, a rotated CA.
    ///
    /// This is the runtime seam for controller enrollment/rotation. The leaf
    /// and CA chain are already validated and persisted by the caller. Existing
    /// QUIC links keep their TLS session; the next handshake uses the new leaf
    /// and trusts the new CA. Passing `None` for `ca_certificate_der` keeps the
    /// current trust anchor (same-CA leaf renewal). Returns the new leaf
    /// fingerprint.
    pub fn reload_identity(
        &self,
        identity: MeshTlsIdentity,
        ca_certificate_der: Option<Vec<u8>>,
        trusted_ca_fingerprint: Option<String>,
    ) -> Result<String> {
        self.reload_identity_chain(
            identity,
            ca_certificate_der.map(|der| vec![der]),
            trusted_ca_fingerprint,
        )
    }

    /// Reload an identity with a full CA chain (current first, previous during
    /// a rotation overlap). Passing `None` keeps the current trust anchors.
    pub fn reload_identity_chain(
        &self,
        identity: MeshTlsIdentity,
        ca_certificates_der: Option<Vec<Vec<u8>>>,
        trusted_ca_fingerprint: Option<String>,
    ) -> Result<String> {
        self.reload_identity_chain_with_deadline(
            identity,
            ca_certificates_der,
            trusted_ca_fingerprint,
            None,
        )
    }

    /// Reload an identity and CA chain with an explicit rotation-overlap
    /// deadline. The deadline is enforced at every handshake.
    pub fn reload_identity_chain_with_deadline(
        &self,
        identity: MeshTlsIdentity,
        ca_certificates_der: Option<Vec<Vec<u8>>>,
        trusted_ca_fingerprint: Option<String>,
        previous_ca_not_after: Option<i64>,
    ) -> Result<String> {
        #[cfg(feature = "quic")]
        {
            let runtime = self.quic.as_ref().ok_or_else(|| {
                MeshError::TransportUnavailable(
                    "this manager has no QUIC mesh listener configured".to_owned(),
                )
            })?;
            let _rotation = runtime
                .rotation
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            for listener in runtime.listeners() {
                match &ca_certificates_der {
                    Some(ca) => listener.reload_identity_with_ca_chain_and_deadline(
                        identity.clone(),
                        ca.clone(),
                        trusted_ca_fingerprint.as_deref(),
                        previous_ca_not_after,
                    )?,
                    None => listener.reload_identity(identity.clone())?,
                }
            }
            match &ca_certificates_der {
                Some(ca) => runtime
                    .connector
                    .reload_identity_with_ca_chain_and_deadline(
                        identity.clone(),
                        ca.clone(),
                        trusted_ca_fingerprint.as_deref(),
                        previous_ca_not_after,
                    )?,
                None => runtime.connector.set_identity(identity.clone()),
            }
            let fingerprint = identity.fingerprint();
            *runtime
                .fingerprint
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = fingerprint.clone();
            if let Some(listener) = runtime.listeners().next() {
                *runtime
                    .trust_mode
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = listener.trust_mode();
            }
            let node = {
                let mut node = self
                    .identity
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                node.mesh_quic_fingerprint = Some(fingerprint.clone());
                node.clone()
            };
            if let Some(advertiser) = self
                ._mdns
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_mut()
            {
                advertiser.set_node(&node)?;
            }
            info!(
                event = "mesh.identity.reloaded",
                node_id = %node.id,
                fingerprint = %fingerprint,
                ca_rotated = ca_certificates_der.is_some(),
                "MeshManager: mesh QUIC identity reloaded"
            );
            Ok(fingerprint)
        }
        #[cfg(not(feature = "quic"))]
        {
            let _ = (
                identity,
                ca_certificates_der,
                trusted_ca_fingerprint,
                previous_ca_not_after,
            );
            Err(MeshError::TransportUnavailable(
                "this build has no QUIC mesh transport".to_owned(),
            ))
        }
    }

    /// Replace the revoked leaf set on every QUIC listener and connector.
    ///
    /// Existing links whose peer certificate is revoked are closed immediately;
    /// every later handshake checks the new fingerprint and issuer-scoped
    /// serial set. An invalid entry leaves the previous set.
    pub fn reload_revocations(
        &self,
        revoked_fingerprints: &[String],
        revoked_serials: &[String],
    ) -> Result<()> {
        self.reload_scoped_revocations(
            revoked_fingerprints,
            revoked_serials,
            &std::collections::BTreeMap::new(),
        )
    }

    /// Replace the revoked sets, including serials scoped to the issuing CA
    /// fingerprint, and close any revoked active link.
    pub fn reload_scoped_revocations(
        &self,
        revoked_fingerprints: &[String],
        revoked_serials: &[String],
        issuer_serials: &std::collections::BTreeMap<String, Vec<String>>,
    ) -> Result<()> {
        #[cfg(feature = "quic")]
        {
            let runtime = self.quic.as_ref().ok_or_else(|| {
                MeshError::TransportUnavailable(
                    "this manager has no QUIC mesh listener configured".to_owned(),
                )
            })?;
            for listener in runtime.listeners() {
                listener.set_scoped_revocations(
                    revoked_fingerprints,
                    revoked_serials,
                    issuer_serials,
                )?;
            }
            runtime.connector.set_scoped_revocations(
                revoked_fingerprints,
                revoked_serials,
                issuer_serials,
            )?;
            Ok(())
        }
        #[cfg(not(feature = "quic"))]
        {
            let _ = (revoked_fingerprints, revoked_serials, issuer_serials);
            Err(MeshError::TransportUnavailable(
                "this build has no QUIC mesh transport".to_owned(),
            ))
        }
    }

    /// Add a peer certificate to the QUIC listener's trusted set.
    ///
    /// The manager does this itself before dialling a QUIC peer; it is public
    /// so an embedding service can pre-trust peers that will dial in first. In
    /// CA mode the node id is the trust key and a leaf fingerprint is optional;
    /// in pin mode the advertised fingerprint is required.
    pub fn trust_quic_peer(&self, peer: &MeshNode) -> Result<()> {
        #[cfg(feature = "quic")]
        {
            let runtime = self.quic.as_ref().ok_or_else(|| {
                MeshError::TransportUnavailable(
                    "this manager has no QUIC mesh listener configured".to_owned(),
                )
            })?;
            let trust_mode = runtime
                .trust_mode
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            let fingerprint = match peer.mesh_quic_fingerprint.as_deref() {
                Some(fingerprint) => fingerprint.to_owned(),
                None if matches!(trust_mode, MeshQuicTrustMode::MeshCa { .. }) => {
                    format_certificate_fingerprint(&[0u8; 32])
                }
                None => {
                    return Err(MeshError::TunnelUnauthenticated(format!(
                        "peer {} advertises the QUIC transport without a certificate fingerprint",
                        peer.id
                    )))
                }
            };
            let trusted = TrustedMeshPeer::new(peer.clone(), fingerprint)?;
            for listener in runtime.listeners() {
                listener.trust_peer(trusted.clone())?;
            }
            Ok(())
        }
        #[cfg(not(feature = "quic"))]
        {
            let _ = peer;
            Err(MeshError::TransportUnavailable(
                "this build has no QUIC mesh transport".to_owned(),
            ))
        }
    }

    /// Stop trusting a peer on every QUIC listener.
    fn untrust_quic_peer(&self, peer_id: &str) {
        #[cfg(feature = "quic")]
        if let Some(runtime) = self.quic.as_ref() {
            for listener in runtime.listeners() {
                listener.untrust_peer(peer_id);
            }
        }
        #[cfg(not(feature = "quic"))]
        let _ = peer_id;
    }

    /// Create TURN permissions for a peer on the relayed listener.
    ///
    /// Permissions are per-IP. The peer's underlay, mesh and advertised relay
    /// addresses are covered; when both nodes share a relay server, its relay
    /// address is the source the server presents.
    async fn authorize_relay_peer(
        &self,
        peer: &MeshNode,
        underlay_ip: Option<Ipv4Addr>,
    ) -> Result<()> {
        #[cfg(feature = "quic")]
        {
            let Some(runtime) = self.quic.as_ref() else {
                return Ok(());
            };
            let Some(listener) = runtime.relay_listener.as_ref() else {
                return Ok(());
            };
            let mut addresses = Vec::new();
            if let Some(address) = underlay_ip {
                addresses.push(SocketAddr::new(IpAddr::V4(address), 1));
            }
            if let Ok(address) = peer.mesh_ip.parse::<IpAddr>() {
                addresses.push(SocketAddr::new(address, 1));
            }
            if let Some(endpoint) = &peer.mesh_quic_relay_endpoint {
                if let Ok(address) = endpoint.parse::<SocketAddr>() {
                    addresses.push(SocketAddr::new(address.ip(), 1));
                }
            }
            if let Some(endpoint) = listener.relay_endpoint() {
                addresses.push(SocketAddr::new(endpoint.ip(), 1));
            }
            addresses.sort_unstable();
            addresses.dedup();
            for address in addresses {
                listener.authorize_relay_peer(address).await?;
            }
            Ok(())
        }
        #[cfg(not(feature = "quic"))]
        {
            let _ = (peer, underlay_ip);
            Ok(())
        }
    }

    /// Dial a peer with its advertised certificate pin and return the link.
    async fn connect_quic(
        &self,
        peer: &MeshNode,
        underlay_ip: Option<Ipv4Addr>,
    ) -> Result<Arc<dyn MeshLink>> {
        #[cfg(feature = "quic")]
        {
            let runtime = self.quic.as_ref().ok_or_else(|| {
                MeshError::TransportUnavailable(
                    "this manager has no QUIC mesh transport configured".to_owned(),
                )
            })?;
            if peer.mesh_quic_port == 0 && peer.mesh_quic_relay_endpoint.is_none() {
                return Err(MeshError::TransportInvalid(format!(
                    "peer {} advertises the QUIC transport without a listener or relay endpoint",
                    peer.id
                )));
            }
            let trust_mode = runtime
                .trust_mode
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            let fingerprint = match peer.mesh_quic_fingerprint.clone() {
                Some(fingerprint) => fingerprint,
                None if matches!(trust_mode, MeshQuicTrustMode::MeshCa { .. }) => {
                    format_certificate_fingerprint(&[0u8; 32])
                }
                None => {
                    return Err(MeshError::TunnelUnauthenticated(format!(
                        "peer {} advertises the QUIC transport without a certificate fingerprint",
                        peer.id
                    )))
                }
            };
            let direct = if peer.mesh_quic_port != 0 {
                let address = match underlay_ip {
                    Some(address) => address,
                    None => peer
                        .mesh_ip
                        .parse::<Ipv4Addr>()
                        .map_err(|_| MeshError::InvalidIp(peer.mesh_ip.clone()))?,
                };
                let endpoint = SocketAddr::new(IpAddr::V4(address), peer.mesh_quic_port);
                let descriptor =
                    TunnelDescriptor::quic(endpoint.to_string(), fingerprint.clone(), None, 0);
                descriptor.validate()?;
                Some(descriptor)
            } else {
                None
            };
            let relay = peer
                .mesh_quic_relay_endpoint
                .as_deref()
                .map(|endpoint| TunnelDescriptor::quic(endpoint, fingerprint.clone(), None, 0));

            // The remote listener authenticates our client certificate, so it must
            // already trust us. Trusting the peer here covers the server side of
            // the same relationship before we dial. A relayed listener also needs
            // a TURN permission for the peer address.
            self.trust_quic_peer(peer)?;
            if let Err(error) = self.authorize_relay_peer(peer, underlay_ip).await {
                warn!(
                    peer_id = %peer.id,
                    error = %error,
                    "MeshManager: could not authorize a TURN relay permission; direct QUIC still attempted"
                );
            }
            let director = MeshQuicDirector {
                connector: &runtime.connector,
                relay: runtime.relay.as_ref(),
            };
            match director
                .connect(peer, direct.as_ref(), relay.as_ref())
                .await
            {
                Ok((link, path)) => {
                    info!(
                        peer_id = %peer.id,
                        endpoint = %if path == MeshQuicPath::Relay {
                            peer.mesh_quic_relay_endpoint.as_deref().unwrap_or("")
                        } else {
                            direct.as_ref().map(|descriptor| descriptor.endpoint.as_str()).unwrap_or("")
                        },
                        path = path.as_str(),
                        mtu = link.mtu(),
                        "MeshManager: QUIC mesh link established"
                    );
                    Ok(Arc::new(link))
                }
                Err(error) => {
                    self.untrust_quic_peer(&peer.id);
                    Err(error)
                }
            }
        }
        #[cfg(not(feature = "quic"))]
        {
            let _ = (peer, underlay_ip);
            Err(MeshError::TransportUnavailable(
                "this build has no QUIC mesh transport".to_owned(),
            ))
        }
    }

    /// Adopt an inbound QUIC link that arrived before the peer record.
    fn take_pending_quic_inbound(&self, peer_id: &str) -> Option<Arc<dyn MeshLink>> {
        #[cfg(feature = "quic")]
        {
            self.quic
                .as_ref()
                .and_then(|runtime| runtime.take_pending_inbound(peer_id))
        }
        #[cfg(not(feature = "quic"))]
        {
            let _ = peer_id;
            None
        }
    }

    /// Spawn the listener accept loop. Inbound links are matched to a peer
    /// record; a trusted certificate with no registered peer is closed rather
    /// than installed silently.
    fn spawn_quic_accept_loop(&self) {
        #[cfg(feature = "quic")]
        let Some(runtime) = self.quic.as_ref() else {
            return;
        };
        #[cfg(not(feature = "quic"))]
        return;

        #[cfg(feature = "quic")]
        {
            for listener in runtime.listeners() {
                let listener = Arc::clone(listener);
                let pending_inbound = Arc::clone(&runtime.pending_inbound);
                let inner = Arc::clone(&self.inner);
                let packet_tx = self.packet_tx.clone();
                let packet_drops = Arc::clone(&self.packet_drops);
                tokio::spawn(async move {
                    loop {
                        match listener.accept().await {
                            Ok(link) => {
                                let link: Arc<dyn MeshLink> = Arc::new(link);
                                let peer_id = link.peer().id.clone();
                                let mut guard = inner.write().await;
                                let Some(peer) = guard.peers.get_mut(&peer_id) else {
                                    drop(guard);
                                    // The peer is trusted but its record may not be
                                    // installed yet (the other side dialled first).
                                    // Park the authenticated link until add_peer
                                    // adopts it; never close a working handshake.
                                    let previous = {
                                        let mut pending = pending_inbound
                                            .lock()
                                            .unwrap_or_else(|error| error.into_inner());
                                        pending.insert(peer_id.clone(), link)
                                    };
                                    if let Some(previous) = previous {
                                        let _ = previous.close().await;
                                    }
                                    debug!(peer_id = %peer_id,
                                           "QUIC mesh inbound link parked until the peer is added");
                                    continue;
                                };
                                if let Some(previous) = peer.quic_inbound.take() {
                                    let _ = previous.close().await;
                                }
                                peer.quic_inbound = Some(Arc::clone(&link));
                                drop(guard);
                                spawn_quic_link_receiver(
                                    link,
                                    packet_tx.clone(),
                                    packet_drops.clone(),
                                );
                            }
                            Err(error) => {
                                if listener.is_closed() {
                                    debug!(%error, "QUIC mesh listener closed");
                                    break;
                                }
                                // An idle accept timeout is normal: keep listening.
                                if !matches!(error, MeshError::TransportUnavailable(_)) {
                                    warn!(%error, "QUIC mesh accept failed");
                                }
                            }
                        }
                    }
                });
            }
        }
    }

    /// Close QUIC links and the listener (called from [`MeshManager::stop`]).
    async fn close_quic(&self) {
        #[cfg(feature = "quic")]
        {
            let Some(runtime) = self.quic.as_ref() else {
                return;
            };
            for listener in runtime.listeners() {
                listener.close();
            }
        }
        let links: Vec<Arc<dyn MeshLink>> = {
            let guard = self.inner.read().await;
            guard
                .peers
                .values()
                .flat_map(|peer| {
                    [peer.quic_outbound.as_ref(), peer.quic_inbound.as_ref()]
                        .into_iter()
                        .flatten()
                        .cloned()
                })
                .collect()
        };
        #[cfg(feature = "quic")]
        let links = {
            let mut links = links;
            if let Some(runtime) = self.quic.as_ref() {
                let mut pending = runtime
                    .pending_inbound
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                links.extend(pending.drain().map(|(_, link)| link));
            }
            links
        };
        for link in links {
            let _ = link.close().await;
        }
    }

    /// Current node identity (public key changes after rotation).
    pub fn node(&self) -> MeshNode {
        self.identity
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// Current local public key.
    pub fn public_key(&self) -> WgPublicKey {
        self.node().wg_pubkey
    }

    /// Current local private key.
    ///
    /// Used by the node backend to recreate a stopped manager without losing a
    /// rotated identity.  The value is never serialised or logged.
    #[doc(hidden)]
    pub fn private_key_for_restart(&self) -> WgPrivateKey {
        self.rotation
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .current_private()
            .clone()
    }

    /// Secret-free key rotation status.
    pub fn rotation_status(&self) -> RotationStatus {
        let rotation = self
            .rotation
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        rotation.status(Instant::now())
    }

    /// Configure the reported scheduled-rotation policy (the node owns the
    /// timer; the manager only reports it).
    pub fn set_rotation_schedule(&self, schedule: Option<RotationSchedule>) {
        self.rotation
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .set_schedule(schedule);
    }

    /// Return the UDP port this manager is actually listening on.
    ///
    /// Useful when `wg_port = 0` was passed to [`MeshNode::generate`] and the
    /// OS assigned an ephemeral port.
    pub fn wg_port(&self) -> u16 {
        self.socket.local_addr().unwrap().port()
    }

    /// Re-sign and re-register the advertisement when its signature is nearing
    /// expiry. No-op for unsigned managers. Safe to call on a timer.
    pub fn refresh_advertisement(&self) -> Result<bool> {
        let mut guard = self._mdns.lock().unwrap_or_else(|error| error.into_inner());
        match guard.as_mut() {
            Some(advertiser) => advertiser.refresh(Instant::now()),
            None => Ok(false),
        }
    }

    /// Start the background async receive loop (spawns a Tokio task).
    ///
    /// The loop reads WireGuard-encapsulated UDP datagrams, routes each packet
    /// to the matching peer tunnel for decapsulation, and automatically replies
    /// to WireGuard handshake messages.
    pub async fn start(&self) -> Result<()> {
        // Starting twice must not spawn a second reader on the same socket.
        if self.started.swap(true, Ordering::SeqCst) {
            return Ok(());
        }

        let socket_clone = match self.socket.try_clone() {
            Ok(socket) => socket,
            Err(e) => {
                self.started.store(false, Ordering::SeqCst);
                return Err(MeshError::TunnelError(format!(
                    "socket clone for recv loop: {e}"
                )));
            }
        };
        // from_std requires the socket to already be non-blocking (set in new())
        let async_sock = match TokioUdpSocket::from_std(socket_clone) {
            Ok(socket) => socket,
            Err(e) => {
                self.started.store(false, Ordering::SeqCst);
                return Err(MeshError::TunnelError(format!(
                    "tokio UdpSocket::from_std: {e}"
                )));
            }
        };
        let inner = Arc::clone(&self.inner);
        let started = Arc::clone(&self.started);
        let stop_notify = Arc::clone(&self.stop_notify);
        let packet_tx = self.packet_tx.clone();
        let packet_drops = Arc::clone(&self.packet_drops);
        let timer_poll_interval = self.timer_poll_interval;
        let rotation = Arc::clone(&self.rotation);
        let identity = Arc::clone(&self.identity);
        let mdns = Arc::clone(&self._mdns);
        let capabilities = Arc::clone(&self.capabilities);
        let signer = self.signer.clone();
        let port = self.wg_port();

        tokio::spawn(async move {
            let mut buf = vec![0u8; 65535];
            let mut out = vec![0u8; 65535];
            let mut ticker = tokio::time::interval(timer_poll_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

            loop {
                let received = tokio::select! {
                    _ = stop_notify.notified() => break,
                    _ = ticker.tick() => {
                        refresh_advertisement(&mdns);
                        expire_grace(
                            &inner,
                            &rotation,
                            &identity,
                            &mdns,
                            &capabilities,
                            &signer,
                            port,
                        )
                        .await;
                        drive_timers(&inner, &async_sock, &mut out).await;
                        continue;
                    }
                    received = async_sock.recv_from(&mut buf) => received,
                };
                match received {
                    Err(e) => {
                        warn!("WireGuard recv loop error: {e}");
                        break;
                    }
                    Ok((n, src)) => {
                        let pkt = &buf[..n];
                        let mut guard = inner.write().await;

                        // Find the peer whose configured UDP endpoint matches
                        // `src`. Discovered peers may use an underlay address
                        // distinct from their overlay mesh IP.
                        let peer = guard.peers.values_mut().find(|p| p.endpoint == src);

                        if let Some(peer) = peer {
                            let Some(tunnel) = peer.tunnel.as_mut() else {
                                debug!(src = %src, "WireGuard: packet for a QUIC-only peer, ignoring");
                                continue;
                            };
                            let mut result = tunnel.decapsulate(None, pkt, &mut out);
                            // During rotation grace, a handshake from a peer
                            // that still knows the old public key is accepted by
                            // the old tunnel. Only consult it after the current
                            // tunnel rejects the datagram.
                            if matches!(result, TunnResult::Err(_)) {
                                let grace_live = peer
                                    .grace_expires
                                    .is_some_and(|deadline| Instant::now() < deadline);
                                if grace_live {
                                    if let Some(grace) = peer.grace_tunnel.as_mut() {
                                        result = grace.decapsulate(None, pkt, &mut out);
                                    }
                                }
                            }
                            match result {
                                TunnResult::WriteToTunnelV4(data, source) => {
                                    // The overlay address identifies this key's peer to local services.
                                    if peer.node.mesh_ip.parse::<Ipv4Addr>().ok() != Some(source) {
                                        packet_drops.fetch_add(1, Ordering::Relaxed);
                                        continue;
                                    }
                                    debug!(src = %src, bytes = data.len(),
                                           "WireGuard: decapsulated IPv4 packet");
                                    match packet_tx.try_send(data.to_vec()) {
                                        Ok(()) => {}
                                        Err(mpsc::error::TrySendError::Full(_)) => {
                                            packet_drops.fetch_add(1, Ordering::Relaxed);
                                        }
                                        Err(mpsc::error::TrySendError::Closed(_)) => {}
                                    }
                                }
                                TunnResult::WriteToTunnelV6(data, _) => {
                                    debug!(src = %src, bytes = data.len(),
                                           "WireGuard: decapsulated IPv6 packet (pump is IPv4-only)");
                                }
                                TunnResult::WriteToNetwork(data) => {
                                    // Handshake response — send it back.
                                    if let Err(e) = async_sock.send_to(data, src).await {
                                        warn!("WireGuard: failed to send handshake response: {e}");
                                    }
                                }
                                TunnResult::Err(e) => {
                                    warn!(src = %src, "WireGuard tunnel error: {e:?}");
                                }
                                TunnResult::Done => {}
                            }
                        } else {
                            debug!(src = %src, "WireGuard: packet from unknown peer, ignoring");
                        }
                    }
                }
            }
            started.store(false, Ordering::SeqCst);
        });

        Ok(())
    }

    /// Stop the background receive loop.
    ///
    /// This does not remove peers or drop the mDNS registration; callers that
    /// want the manager fully gone should drop it. It exists so a node service
    /// can report an honest stopped state without abandoning a running task.
    pub fn stop(&self) {
        self.started.store(false, Ordering::SeqCst);
        self.stop_notify.notify_waiters();
        #[cfg(feature = "quic")]
        if let Some(runtime) = self.quic.as_ref() {
            runtime.listener.close();
        }
    }

    /// Stop the receive loops and close every QUIC link/listener.
    pub async fn shutdown(&self) {
        self.stop();
        self.close_quic().await;
    }

    // ── Key rotation ─────────────────────────────────────────────────────────

    /// Rotate the local WireGuard keypair and rebuild every peer tunnel.
    ///
    /// The new public key is advertised over mDNS immediately, with the old
    /// public key carried as `prev_pubkey` for the grace window.  Every static
    /// and discovered peer is updated atomically: if a tunnel cannot be
    /// created, or the new mDNS registration fails, no key, tunnel, or
    /// advertisement changes and a typed [`MeshError::RotationFailed`] is
    /// returned.
    pub async fn rotate_keys(&self, grace: Duration) -> Result<RotationStatus> {
        let grace = validate_grace(grace).map_err(MeshError::RotationInvalid)?;
        let new_key = WgPrivateKey::generate();
        let now = Instant::now();
        let wall = SystemTime::now();

        // Serialise rotations so two calls cannot interleave tunnel swaps.
        let _operation = self.rotation_op.lock().await;

        // Drop an expired previous key first so its tunnels cannot linger.
        self.sweep_grace_at(now).await;

        let mut guard = self.inner.write().await;
        // Build all replacements before touching live state. This is the
        // rollback boundary: an error here leaves the old key fully in use.
        let peers: Vec<(String, MeshNode)> = guard
            .peers
            .iter()
            .filter(|(_, peer)| peer.tunnel.is_some())
            .map(|(id, peer)| (id.clone(), peer.node.clone()))
            .collect();
        let mut created: Vec<(String, Box<dyn PeerTunnel>)> = Vec::with_capacity(peers.len());
        for (id, node) in peers {
            let index = guard.next_peer_index;
            guard.next_peer_index = guard.next_peer_index.wrapping_add(1);
            match self.factory.create(&new_key, &node, index) {
                Ok(tunnel) => created.push((id, tunnel)),
                Err(error) => {
                    return Err(MeshError::RotationFailed(format!(
                        "peer {id} could not be updated; rotation rolled back: {error}"
                    )));
                }
            }
        }

        let old_public = self
            .identity
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .wg_pubkey
            .clone();
        let mut candidate = self.node();
        candidate.wg_pubkey = new_key.public_key();

        // Re-register the advertisement with the new public key before the
        // in-memory switch. If this fails the old key and tunnels are intact.
        let advertise = self
            ._mdns
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some();
        if advertise {
            // Drop the old responder before binding a replacement on port 5353.
            self._mdns
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
        }
        let previous = vec![old_public.0.clone()];
        let advertiser = if advertise {
            match MeshAdvertiser::new_with_previous_and_signer(
                &candidate,
                &previous,
                self.wg_port(),
                &self.capabilities,
                self.signer.clone(),
            ) {
                Ok(advertiser) => Some(advertiser),
                Err(error) => {
                    if let Ok(restored) = MeshAdvertiser::new_with_previous_and_signer(
                        &self.node(),
                        &[],
                        self.wg_port(),
                        &self.capabilities,
                        self.signer.clone(),
                    ) {
                        *self._mdns.lock().unwrap_or_else(|error| error.into_inner()) =
                            Some(restored);
                    }
                    return Err(MeshError::RotationFailed(format!(
                        "mDNS advertisement for the new key failed; rotation rolled back: {error}"
                    )));
                }
            }
        } else {
            None
        };

        // Commit: every old tunnel becomes the bounded grace tunnel.
        let grace_expires = now + grace;
        for (id, tunnel) in created {
            if let Some(peer) = guard.peers.get_mut(&id) {
                if let Some(current) = peer.tunnel.as_mut() {
                    let old_tunnel = std::mem::replace(current, tunnel);
                    peer.grace_tunnel = Some(old_tunnel);
                    peer.grace_expires = Some(grace_expires);
                }
            }
        }
        drop(guard);
        if let Some(advertiser) = advertiser {
            *self._mdns.lock().unwrap_or_else(|error| error.into_inner()) = Some(advertiser);
        }
        *self
            .identity
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = candidate;

        let status = self
            .rotation
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .begin(new_key, grace, now, wall);
        info!(
            key_id = status.key_id,
            fingerprint = %status.fingerprint,
            grace_secs = status.grace_secs,
            "MeshManager: rotated WireGuard key"
        );
        Ok(status)
    }

    /// Remove grace tunnels whose window elapsed. Returns true when state
    /// changed (tests/diagnostics).
    pub async fn expire_grace(&self) -> bool {
        self.sweep_grace_at(Instant::now()).await
    }

    async fn sweep_grace_at(&self, now: Instant) -> bool {
        let expired = self
            .rotation
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .expire(now);
        if !expired {
            return false;
        }
        {
            let mut guard = self.inner.write().await;
            for peer in guard.peers.values_mut() {
                peer.grace_tunnel = None;
                peer.grace_expires = None;
            }
        }
        // Stop advertising the old key now that it can no longer be used.
        let node = self.node();
        let advertised = self
            ._mdns
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some();
        if !advertised {
            return true;
        }
        // Drop the old responder before binding a replacement.
        self._mdns
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        match MeshAdvertiser::new_with_previous_and_signer(
            &node,
            &[],
            self.wg_port(),
            &self.capabilities,
            self.signer.clone(),
        ) {
            Ok(advertiser) => {
                *self._mdns.lock().unwrap_or_else(|error| error.into_inner()) = Some(advertiser);
            }
            Err(error) => {
                warn!(%error, "MeshManager: could not re-advertise after grace expiry");
                if let Ok(restored) = MeshAdvertiser::new_with_previous_and_signer(
                    &node,
                    &[],
                    self.wg_port(),
                    &self.capabilities,
                    self.signer.clone(),
                ) {
                    *self._mdns.lock().unwrap_or_else(|error| error.into_inner()) = Some(restored);
                }
            }
        }
        info!("MeshManager: rotation grace window elapsed; previous key removed");
        true
    }

    // ── Peer management ───────────────────────────────────────────────────────

    /// Add a remote peer and create a WireGuard tunnel to it, using the legacy
    /// `mesh_ip:wg_port` endpoint convention.
    ///
    /// `peer_node.mesh_ip` and `peer_node.wg_port` are used as the UDP
    /// endpoint for outgoing packets. The peer is tagged [`PeerOrigin::Static`]
    /// and cannot be replaced by discovery.
    ///
    /// Returns [`MeshError::PeerAlreadyExists`] if a peer with the same id is
    /// already registered.
    pub async fn add_peer(&self, peer_node: MeshNode) -> Result<()> {
        let endpoint = peer_endpoint(&peer_node, None)?;
        self.add_peer_with_endpoint(peer_node, endpoint).await
    }

    /// Add a static peer with an explicit IPv4 UDP underlay endpoint.
    ///
    /// This keeps the peer's overlay address (`MeshNode::mesh_ip`) separate
    /// from the address and port used to carry encrypted WireGuard datagrams.
    /// The endpoint is not an identity or authorization signal; the peer's
    /// WireGuard public key still authenticates tunnel traffic.
    pub async fn add_peer_with_endpoint(
        &self,
        peer_node: MeshNode,
        endpoint: SocketAddr,
    ) -> Result<()> {
        validate_peer_node(&peer_node)?;
        validate_peer_endpoint(endpoint)?;
        if self.inner.read().await.peers.contains_key(&peer_node.id) {
            return Err(MeshError::PeerAlreadyExists(peer_node.id.clone()));
        }
        let transport = self.select_transport(&peer_node)?;
        let quic_link = match transport {
            MeshTransport::WireGuard => {
                ensure_wireguard_link(transport, &peer_node.id)?;
                None
            }
            MeshTransport::Quic => {
                let IpAddr::V4(address) = endpoint.ip() else {
                    return Err(MeshError::InvalidIp(format!(
                        "QUIC peer endpoint {endpoint} must be IPv4"
                    )));
                };
                Some(self.connect_quic(&peer_node, Some(address)).await?)
            }
        };
        let mut guard = self.inner.write().await;

        if guard.peers.contains_key(&peer_node.id) {
            return Err(MeshError::PeerAlreadyExists(peer_node.id.clone()));
        }
        self.reject_other_owner(&guard, &peer_node)?;

        let tunnel = match transport {
            MeshTransport::WireGuard => Some(self.create_tunnel(&peer_node, &mut guard)?),
            MeshTransport::Quic => None,
        };
        self.transports.activate(&peer_node.id, transport)?;
        let quic_inbound = self.take_pending_quic_inbound(&peer_node.id);

        info!(
            peer_id    = %peer_node.id,
            peer_ip    = %peer_node.mesh_ip,
            peer_port  = peer_node.wg_port,
            peer_pubkey = %peer_node.wg_pubkey,
            transport = %transport,
            "MeshManager: static peer added"
        );

        if let Some(link) = quic_link.as_ref() {
            spawn_quic_link_receiver(
                Arc::clone(link),
                self.packet_tx.clone(),
                Arc::clone(&self.packet_drops),
            );
        }
        if let Some(link) = quic_inbound.as_ref() {
            spawn_quic_link_receiver(
                Arc::clone(link),
                self.packet_tx.clone(),
                Arc::clone(&self.packet_drops),
            );
        }

        guard.peers.insert(
            peer_node.id.clone(),
            PeerState {
                node: peer_node,
                endpoint,
                tunnel,
                quic_outbound: quic_link,
                quic_inbound,
                grace_tunnel: None,
                grace_expires: None,
                origin: PeerOrigin::Static,
                capabilities: Vec::new(),
            },
        );

        Ok(())
    }

    /// Add or update a peer learned through authorized mDNS discovery.
    ///
    /// The node fields are validated again here, so a caller cannot bypass
    /// discovery validation and install an unauthenticated key/IP. Static peers
    /// are authoritative: a discovered id that collides with one is a typed
    /// [`MeshError::DiscoveryConflict`] and the existing tunnel is untouched.
    /// Re-advertising an unchanged peer is a no-op; changing the mesh IP or
    /// WireGuard endpoint replaces the single tunnel for that id (never
    /// creates a duplicate).
    pub async fn add_discovered_peer(
        &self,
        peer_node: MeshNode,
        capabilities: Vec<String>,
    ) -> Result<PeerChange> {
        self.add_discovered_peer_with_endpoint(peer_node, capabilities, None)
            .await
    }

    /// Like [`MeshManager::add_discovered_peer`], with the observed underlay
    /// address used as the WireGuard UDP endpoint.
    pub async fn add_discovered_peer_with_endpoint(
        &self,
        peer_node: MeshNode,
        capabilities: Vec<String>,
        underlay_ip: Option<Ipv4Addr>,
    ) -> Result<PeerChange> {
        self.add_discovered_peer_inner(peer_node, capabilities, underlay_ip, &[])
            .await
    }

    /// Update a discovered peer whose WireGuard public key rotated.
    ///
    /// `previous_public_keys` comes from the peer's mDNS `prev_pubkey` grace
    /// field. The key change is accepted only when the currently registered key
    /// is one of those previous keys; otherwise it remains a typed conflict.
    pub async fn add_discovered_peer_rotated(
        &self,
        peer_node: MeshNode,
        capabilities: Vec<String>,
        underlay_ip: Option<Ipv4Addr>,
        previous_public_keys: Vec<String>,
    ) -> Result<PeerChange> {
        self.add_discovered_peer_inner(peer_node, capabilities, underlay_ip, &previous_public_keys)
            .await
    }

    async fn add_discovered_peer_inner(
        &self,
        peer_node: MeshNode,
        capabilities: Vec<String>,
        underlay_ip: Option<Ipv4Addr>,
        allowed_previous_keys: &[String],
    ) -> Result<PeerChange> {
        validate_peer_node(&peer_node)?;
        let capabilities = normalize_capabilities(&capabilities)?;
        let endpoint = peer_endpoint(&peer_node, underlay_ip)?;
        let mut guard = self.inner.write().await;

        if let Some(existing) = guard.peers.get(&peer_node.id) {
            if existing.origin == PeerOrigin::Static {
                return Err(MeshError::DiscoveryConflict(format!(
                    "discovered peer {} conflicts with a static --mesh-peer entry; \
                     static configuration is authoritative",
                    peer_node.id
                )));
            }
            if existing.node.wg_pubkey != peer_node.wg_pubkey {
                let authorized_previous = allowed_previous_keys
                    .iter()
                    .any(|key| key == &existing.node.wg_pubkey.0);
                if !authorized_previous {
                    return Err(MeshError::DiscoveryConflict(format!(
                        "discovered peer {} changed WireGuard public key while registered",
                        peer_node.id
                    )));
                }
            }
            if existing.node == peer_node
                && existing.capabilities == capabilities
                && existing.endpoint == endpoint
            {
                return Ok(PeerChange::Unchanged);
            }
        }
        if guard.peers.contains_key(&peer_node.id) {
            self.reject_other_owner(&guard, &peer_node)?;
            let previous = guard
                .peers
                .get(&peer_node.id)
                .expect("peer was present")
                .node
                .clone();
            let transport = self.select_transport(&peer_node)?;
            if let Some(active) = self.transports.active(&peer_node.id) {
                if active != transport {
                    return Err(MeshError::TransportConflict(format!(
                        "peer {} already has an active {active} link; drain it before activating {transport}",
                        peer_node.id
                    )));
                }
            }
            let quic_link = match transport {
                MeshTransport::WireGuard => {
                    ensure_wireguard_link(transport, &peer_node.id)?;
                    None
                }
                MeshTransport::Quic => Some(self.connect_quic(&peer_node, underlay_ip).await?),
            };
            let tunnel = match transport {
                MeshTransport::WireGuard => Some(self.create_tunnel(&peer_node, &mut guard)?),
                MeshTransport::Quic => None,
            };
            self.transports.activate(&peer_node.id, transport)?;
            let quic_inbound = self.take_pending_quic_inbound(&peer_node.id);
            if previous.wg_pubkey == peer_node.wg_pubkey {
                info!(
                    peer_id = %peer_node.id,
                    old_ip = %previous.mesh_ip,
                    new_ip = %peer_node.mesh_ip,
                    %endpoint,
                    "MeshManager: discovered peer endpoint updated"
                );
            } else {
                info!(
                    peer_id = %peer_node.id,
                    old_fingerprint = %crate::rotation::fingerprint(&previous.wg_pubkey),
                    new_fingerprint = %crate::rotation::fingerprint(&peer_node.wg_pubkey),
                    "MeshManager: discovered peer public key rotated"
                );
            }
            if let Some(link) = quic_link.as_ref() {
                spawn_quic_link_receiver(
                    Arc::clone(link),
                    self.packet_tx.clone(),
                    Arc::clone(&self.packet_drops),
                );
            }
            if let Some(link) = quic_inbound.as_ref() {
                spawn_quic_link_receiver(
                    Arc::clone(link),
                    self.packet_tx.clone(),
                    Arc::clone(&self.packet_drops),
                );
            }
            let previous_state = guard.peers.insert(
                peer_node.id.clone(),
                PeerState {
                    node: peer_node,
                    endpoint,
                    tunnel,
                    quic_outbound: quic_link,
                    quic_inbound,
                    grace_tunnel: None,
                    grace_expires: None,
                    origin: PeerOrigin::Discovered,
                    capabilities,
                },
            );
            if let Some(previous_state) = previous_state {
                close_peer_links(previous_state).await;
            }
            return Ok(PeerChange::Updated { previous });
        }

        self.reject_other_owner(&guard, &peer_node)?;
        let transport = self.select_transport(&peer_node)?;
        let quic_link = match transport {
            MeshTransport::WireGuard => {
                ensure_wireguard_link(transport, &peer_node.id)?;
                None
            }
            MeshTransport::Quic => Some(self.connect_quic(&peer_node, underlay_ip).await?),
        };
        let tunnel = match transport {
            MeshTransport::WireGuard => Some(self.create_tunnel(&peer_node, &mut guard)?),
            MeshTransport::Quic => None,
        };
        self.transports.activate(&peer_node.id, transport)?;
        let quic_inbound = self.take_pending_quic_inbound(&peer_node.id);
        info!(
            peer_id = %peer_node.id,
            peer_ip = %peer_node.mesh_ip,
            peer_port = peer_node.wg_port,
            %endpoint,
            transport = %transport,
            "MeshManager: discovered peer added"
        );
        if let Some(link) = quic_link.as_ref() {
            spawn_quic_link_receiver(
                Arc::clone(link),
                self.packet_tx.clone(),
                Arc::clone(&self.packet_drops),
            );
        }
        if let Some(link) = quic_inbound.as_ref() {
            spawn_quic_link_receiver(
                Arc::clone(link),
                self.packet_tx.clone(),
                Arc::clone(&self.packet_drops),
            );
        }
        guard.peers.insert(
            peer_node.id.clone(),
            PeerState {
                node: peer_node,
                endpoint,
                tunnel,
                quic_outbound: quic_link,
                quic_inbound,
                grace_tunnel: None,
                grace_expires: None,
                origin: PeerOrigin::Discovered,
                capabilities,
            },
        );
        Ok(PeerChange::Added)
    }

    /// Remove a discovered peer and its tunnel.
    ///
    /// `Ok(None)` means the peer was already absent (idempotent expiry).
    /// Static peers are never removed by discovery and return a typed conflict.
    pub async fn remove_discovered_peer(&self, peer_id: &str) -> Result<Option<MeshNode>> {
        let mut guard = self.inner.write().await;
        let Some(peer) = guard.peers.get(peer_id) else {
            return Ok(None);
        };
        if peer.origin == PeerOrigin::Static {
            return Err(MeshError::DiscoveryConflict(format!(
                "static peer {peer_id} cannot be removed by discovery"
            )));
        }
        let removed = guard.peers.remove(peer_id).expect("peer was present");
        self.transports.deactivate(peer_id);
        #[cfg(feature = "quic")]
        if let Some(runtime) = self.quic.as_ref() {
            runtime.listener.untrust_peer(peer_id);
        }
        let removed_node = removed.node.clone();
        let pending = self.take_pending_quic_inbound(peer_id);
        drop(guard);
        close_peer_links(removed).await;
        if let Some(pending) = pending {
            let _ = pending.close().await;
        }
        info!(peer_id = %peer_id, "MeshManager: discovered peer removed");
        Ok(Some(removed_node))
    }

    /// Create a boringtun tunnel for `peer_node` with a fresh local index.
    fn create_tunnel(
        &self,
        peer_node: &MeshNode,
        guard: &mut Inner,
    ) -> Result<Box<dyn PeerTunnel>> {
        let index = guard.next_peer_index;
        guard.next_peer_index = guard.next_peer_index.wrapping_add(1);
        let local_key = self
            .rotation
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .current_private()
            .clone();
        self.factory.create(&local_key, peer_node, index)
    }

    /// Reject a peer reusing another peer's mesh IP or public key.
    fn reject_other_owner(&self, guard: &Inner, candidate: &MeshNode) -> Result<()> {
        let identity = self.node();
        if candidate.mesh_ip == identity.mesh_ip {
            return Err(MeshError::DiscoveryConflict(format!(
                "advertised mesh IP {} is this node's own address",
                candidate.mesh_ip
            )));
        }
        if candidate.wg_pubkey == identity.wg_pubkey {
            return Err(MeshError::DiscoveryConflict(
                "advertised public key is this node's own key".to_owned(),
            ));
        }
        for (id, peer) in &guard.peers {
            if id == &candidate.id {
                continue;
            }
            if peer.node.mesh_ip == candidate.mesh_ip {
                return Err(MeshError::DiscoveryConflict(format!(
                    "advertised mesh IP {} is already owned by peer {id}",
                    candidate.mesh_ip
                )));
            }
            if peer.node.wg_pubkey == candidate.wg_pubkey {
                return Err(MeshError::DiscoveryConflict(format!(
                    "advertised public key is already owned by peer {id}"
                )));
            }
        }
        Ok(())
    }

    /// Remove a peer and tear down its WireGuard tunnel.
    ///
    /// Returns [`MeshError::PeerNotFound`] if no such peer exists.
    pub async fn remove_peer(&self, peer_id: &str) -> Result<()> {
        let mut guard = self.inner.write().await;
        let Some(peer) = guard.peers.remove(peer_id) else {
            return Err(MeshError::PeerNotFound(peer_id.to_owned()));
        };
        self.transports.deactivate(peer_id);
        #[cfg(feature = "quic")]
        if let Some(runtime) = self.quic.as_ref() {
            runtime.listener.untrust_peer(peer_id);
        }
        drop(guard);
        close_peer_links(peer).await;
        if let Some(pending) = self.take_pending_quic_inbound(peer_id) {
            let _ = pending.close().await;
        }
        info!(peer_id = %peer_id, "MeshManager: peer removed");
        Ok(())
    }

    /// Return a snapshot of all currently registered peers.
    pub async fn list_peers(&self) -> Vec<MeshNode> {
        let guard = self.inner.read().await;
        guard.peers.values().map(|p| p.node.clone()).collect()
    }

    /// Return a snapshot of each peer with boringtun's tunnel statistics.
    ///
    /// `established` reflects a completed WireGuard handshake only. A peer that
    /// was added but has not completed a handshake is reported as not
    /// established, never as a fabricated connected tunnel.
    pub async fn peer_statuses(&self) -> Vec<PeerStatus> {
        let guard = self.inner.read().await;
        let timeout = self.handshake_timeout;
        guard
            .peers
            .values()
            .map(|peer| {
                if let Some(stats) = peer.quic_stats() {
                    return PeerStatus {
                        node: peer.node.clone(),
                        origin: peer.origin,
                        capabilities: peer.capabilities.clone(),
                        endpoint: peer.endpoint.to_string(),
                        established: stats.established,
                        last_handshake_age_secs: None,
                        tx_bytes: usize::try_from(stats.tx_bytes).unwrap_or(usize::MAX),
                        rx_bytes: usize::try_from(stats.rx_bytes).unwrap_or(usize::MAX),
                        loss: stats.loss,
                        rtt_ms: stats.rtt_ms,
                    };
                }
                let (age, tx_bytes, rx_bytes, loss, rtt_ms) = peer
                    .tunnel
                    .as_ref()
                    .map(|tunnel| tunnel.stats())
                    .unwrap_or((None, 0, 0, 0.0, None));
                PeerStatus {
                    node: peer.node.clone(),
                    origin: peer.origin,
                    capabilities: peer.capabilities.clone(),
                    endpoint: peer.endpoint.to_string(),
                    // A stale handshake beyond WireGuard's reject time must not
                    // be reported as established, even if boringtun has not been
                    // polled yet.
                    established: age.is_some_and(|age| age <= timeout),
                    last_handshake_age_secs: age.map(|duration| duration.as_secs()),
                    tx_bytes,
                    rx_bytes,
                    loss,
                    rtt_ms,
                }
            })
            .collect()
    }

    // ── Packet API (used by the optional TUN packet pump) ─────────────────────

    /// Take the bounded channel of decapsulated IPv4 packets.
    ///
    /// The channel is created with the manager and can be taken once, normally
    /// by [`crate::pump::ManagerPacketIo`]. Until it is taken, decapsulated
    /// packets are counted in [`MeshManager::dropped_packets`] instead of being
    /// silently reported as delivered.
    pub fn take_packet_receiver(&self) -> Option<mpsc::Receiver<Vec<u8>>> {
        self.packet_rx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }

    /// Number of decapsulated packets dropped because no pump was subscribed or
    /// the bounded packet queue was full.
    pub fn dropped_packets(&self) -> u64 {
        self.packet_drops.load(Ordering::Relaxed)
    }

    /// Encapsulate an IPv4 packet and send it to the peer owning its destination
    /// address.
    ///
    /// This is the outbound half of the minimal packet API used by the TUN pump;
    /// it never invents a peer. A malformed packet or an unknown destination is
    /// a typed error.
    pub async fn send_ipv4(&self, packet: &[u8]) -> Result<usize> {
        let destination = ipv4_destination(packet).ok_or_else(|| {
            MeshError::InvalidIp("packet is not a well-formed IPv4 packet".to_owned())
        })?;
        let peer_id = {
            let guard = self.inner.read().await;
            guard
                .peers
                .iter()
                .find(|(_, peer)| {
                    peer.node
                        .mesh_ip
                        .parse::<Ipv4Addr>()
                        .map(|ip| ip == destination)
                        .unwrap_or(false)
                })
                .map(|(id, _)| id.clone())
        }
        .ok_or_else(|| {
            MeshError::NoRoute(format!("no mesh peer owns IPv4 destination {destination}"))
        })?;
        self.send_to_peer(&peer_id, packet).await
    }

    // ── Packet I/O ────────────────────────────────────────────────────────────

    /// Initiate a WireGuard handshake with `peer_id`.
    ///
    /// Generates a handshake-initiation packet via boringtun and sends it to
    /// the peer's UDP endpoint.  The background receive loop (started by
    /// [`start`]) will process the response automatically.
    ///
    /// [`start`]: MeshManager::start
    pub async fn initiate_handshake(&self, peer_id: &str) -> Result<()> {
        // QUIC links complete their TLS handshake when they are created; this
        // is a health confirmation, not a new WireGuard handshake. Only the
        // active transport may be used, so a standby inbound QUIC link cannot
        // silently take over a WireGuard-selected peer.
        if self.transports.active(peer_id) == Some(MeshTransport::Quic) {
            let guard = self.inner.read().await;
            let peer = guard
                .peers
                .get(peer_id)
                .ok_or_else(|| MeshError::PeerNotFound(peer_id.to_owned()))?;
            if let Some(link) = peer.quic_link() {
                let link = Arc::clone(link);
                drop(guard);
                return link.establish().await;
            }
        }

        // Resolve the peer's UDP endpoint.
        let peer_addr = {
            let guard = self.inner.read().await;
            let peer = guard
                .peers
                .get(peer_id)
                .ok_or_else(|| MeshError::PeerNotFound(peer_id.to_owned()))?;
            peer.endpoint
        };

        // Generate the handshake initiation packet (148 bytes).
        let mut out = vec![0u8; 148];
        let result = {
            let mut guard = self.inner.write().await;
            let peer = guard
                .peers
                .get_mut(peer_id)
                .ok_or_else(|| MeshError::PeerNotFound(peer_id.to_owned()))?;
            peer.tunnel
                .as_mut()
                .ok_or_else(|| {
                    MeshError::TransportUnavailable(format!(
                        "peer {peer_id} has no WireGuard tunnel"
                    ))
                })?
                .format_handshake_initiation(&mut out, false)
        };

        match result {
            TunnResult::WriteToNetwork(data) => {
                let async_sock = TokioUdpSocket::from_std(
                    self.socket
                        .try_clone()
                        .map_err(|e| MeshError::TunnelError(format!("socket clone: {e}")))?,
                )
                .map_err(|e| MeshError::TunnelError(format!("from_std: {e}")))?;
                async_sock.send_to(data, peer_addr).await.map_err(|e| {
                    MeshError::TunnelError(format!("send handshake to {peer_addr}: {e}"))
                })?;
                debug!(peer_id = %peer_id, endpoint = %peer_addr,
                       "WireGuard: handshake initiation sent");
            }
            TunnResult::Err(e) => {
                return Err(MeshError::TunnelError(format!(
                    "format_handshake_initiation for {peer_id}: {e:?}"
                )));
            }
            _ => {}
        }

        Ok(())
    }

    /// Encapsulate a plaintext payload and send it to `peer_id` over WireGuard.
    ///
    /// Returns the number of bytes written to the wire.
    pub async fn send_to_peer(&self, peer_id: &str, plaintext: &[u8]) -> Result<usize> {
        let active = self.transports.active(peer_id);
        let (peer_addr, link) = {
            let guard = self.inner.read().await;
            let peer = guard
                .peers
                .get(peer_id)
                .ok_or_else(|| MeshError::PeerNotFound(peer_id.to_owned()))?;
            let link = if active == Some(MeshTransport::Quic) {
                peer.quic_link().map(Arc::clone)
            } else {
                None
            };
            (peer.endpoint, link)
        };
        if let Some(link) = link {
            return link.send_packet(plaintext).await;
        }

        // WireGuard overhead is at most 148 bytes (header + auth tag).
        let mut buf = vec![0u8; wireguard_buffer_len(plaintext.len())?];
        let result = {
            let mut guard = self.inner.write().await;
            let peer = guard
                .peers
                .get_mut(peer_id)
                .ok_or_else(|| MeshError::PeerNotFound(peer_id.to_owned()))?;
            peer.tunnel
                .as_mut()
                .ok_or_else(|| {
                    MeshError::TransportUnavailable(format!(
                        "peer {peer_id} has no established mesh link"
                    ))
                })?
                .encapsulate(plaintext, &mut buf)
        };

        match result {
            TunnResult::WriteToNetwork(packet) => {
                let async_sock = TokioUdpSocket::from_std(
                    self.socket
                        .try_clone()
                        .map_err(|e| MeshError::TunnelError(format!("socket clone: {e}")))?,
                )
                .map_err(|e| MeshError::TunnelError(format!("from_std: {e}")))?;
                let sent =
                    async_sock
                        .send_to(packet, peer_addr)
                        .await
                        .map_err(|error| match error.kind() {
                            std::io::ErrorKind::NetworkDown
                            | std::io::ErrorKind::NetworkUnreachable
                            | std::io::ErrorKind::HostUnreachable => MeshError::NoRoute(format!(
                                "WireGuard endpoint {peer_addr}: {error}"
                            )),
                            _ => MeshError::Io(error),
                        })?;
                debug!(peer_id = %peer_id, bytes = sent, "WireGuard: packet sent");
                Ok(sent)
            }
            TunnResult::Err(e) => Err(MeshError::TunnelError(format!("{e:?}"))),
            other => {
                warn!(peer_id = %peer_id, result = ?other, "WireGuard: unexpected encapsulate result");
                Ok(0)
            }
        }
    }
}

/// Refresh a signed advertisement when its signature is nearing expiry.
fn refresh_advertisement(mdns: &Arc<StdMutex<Option<MeshAdvertiser>>>) {
    let mut guard = mdns.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(advertiser) = guard.as_mut() {
        if let Err(error) = advertiser.refresh(Instant::now()) {
            warn!(%error, "MeshManager: signed mDNS advertisement refresh failed");
        }
    }
}

/// Drop grace tunnels and stop advertising the old public key once the window
/// elapsed. Safe to call on every timer tick.
async fn expire_grace(
    inner: &Arc<RwLock<Inner>>,
    rotation: &Arc<StdMutex<KeyRotation>>,
    identity: &Arc<StdMutex<MeshNode>>,
    mdns: &Arc<StdMutex<Option<MeshAdvertiser>>>,
    capabilities: &Arc<Vec<String>>,
    signer: &Option<Arc<ClusterSigningKey>>,
    port: u16,
) {
    let expired = rotation
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .expire(Instant::now());
    if !expired {
        return;
    }
    {
        let mut guard = inner.write().await;
        for peer in guard.peers.values_mut() {
            peer.grace_tunnel = None;
            peer.grace_expires = None;
        }
    }
    let node = identity
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let advertised = mdns
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .is_some();
    if !advertised {
        return;
    }
    // Drop the old responder before binding a replacement.
    mdns.lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    match MeshAdvertiser::new_with_previous_and_signer(
        &node,
        &[],
        port,
        capabilities,
        signer.clone(),
    ) {
        Ok(advertiser) => {
            *mdns.lock().unwrap_or_else(|error| error.into_inner()) = Some(advertiser);
        }
        Err(error) => {
            warn!(%error, "MeshManager: could not re-advertise after grace expiry");
            if let Ok(restored) = MeshAdvertiser::new_with_previous_and_signer(
                &node,
                &[],
                port,
                capabilities,
                signer.clone(),
            ) {
                *mdns.lock().unwrap_or_else(|error| error.into_inner()) = Some(restored);
            }
        }
    }
    info!("MeshManager: rotation grace window elapsed; previous key removed");
}

async fn close_peer_links(peer: PeerState) {
    if let Some(link) = peer.quic_outbound {
        let _ = link.close().await;
    }
    if let Some(link) = peer.quic_inbound {
        let _ = link.close().await;
    }
}

fn spawn_quic_link_receiver(
    link: Arc<dyn MeshLink>,
    packet_tx: mpsc::Sender<Vec<u8>>,
    packet_drops: Arc<AtomicU64>,
) {
    let peer_id = link.peer().id.clone();
    let peer_ip = link.peer().mesh_ip.parse::<Ipv4Addr>().ok();
    tokio::spawn(async move {
        loop {
            match link.recv_packet().await {
                Ok(packet)
                    if packet.first().is_some_and(|version| version >> 4 == 4)
                        && packet.get(12..16).is_some_and(|source| {
                            peer_ip.is_some_and(|peer| source == peer.octets())
                        }) =>
                {
                    match packet_tx.try_send(packet) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            packet_drops.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
                Ok(_) => {
                    packet_drops.fetch_add(1, Ordering::Relaxed);
                }
                Err(MeshError::TunnelPacketTooLarge { size, limit }) => {
                    warn!(peer_id = %peer_id, size, limit,
                          "QUIC mesh dropped an oversized inbound packet");
                }
                Err(error) => {
                    debug!(peer_id = %peer_id, %error, "QUIC mesh link receiver ended");
                    break;
                }
            }
        }
    });
}

/// Drive boringtun timers for every peer and send any resulting handshake or
/// keepalive packet to that peer's UDP endpoint.
/// `update_timers` returning `ConnectionExpired` is expected when a peer is
/// gone: boringtun clears the session, so `stats()` stops reporting a handshake
/// and the peer is no longer `established`. It must not stop the receive loop.
async fn drive_timers(inner: &Arc<RwLock<Inner>>, socket: &TokioUdpSocket, out: &mut [u8]) {
    let mut pending = Vec::new();
    {
        let mut guard = inner.write().await;
        for peer in guard.peers.values_mut() {
            let endpoint = peer.endpoint;
            let Some(tunnel) = peer.tunnel.as_mut() else {
                continue;
            };
            match tunnel.update_timers(out) {
                TunnResult::WriteToNetwork(packet) => {
                    pending.push((peer.node.id.clone(), endpoint, packet.to_vec()));
                }
                TunnResult::Err(error) => {
                    // Expiry is a normal peer-down transition, not a transport
                    // failure for the local manager.
                    debug!(
                        peer_id = %peer.node.id,
                        error = ?error,
                        "WireGuard: peer timers expired the session"
                    );
                }
                _ => {}
            }
        }
    }

    for (peer_id, endpoint, packet) in pending {
        if let Err(error) = socket.send_to(&packet, endpoint).await {
            warn!(
                peer_id = %peer_id,
                endpoint = %endpoint,
                %error,
                "WireGuard: failed to send timer-driven packet"
            );
        }
    }
}

/// Resolve the WireGuard UDP endpoint for a peer.
///
/// Static peers use their mesh IP (existing behavior). Discovered peers use
/// the observed underlay address when the mDNS advertisement provided one,
/// keeping encrypted UDP off the overlay TUN.
fn peer_endpoint(node: &MeshNode, underlay_ip: Option<Ipv4Addr>) -> Result<SocketAddr> {
    let address = match underlay_ip {
        Some(address) => address,
        None => node
            .mesh_ip
            .parse::<Ipv4Addr>()
            .map_err(|_| MeshError::InvalidIp(node.mesh_ip.clone()))?,
    };
    let endpoint = SocketAddr::new(IpAddr::V4(address), node.wg_port);
    validate_peer_endpoint(endpoint)?;
    Ok(endpoint)
}

fn validate_peer_endpoint(endpoint: SocketAddr) -> Result<()> {
    if !endpoint.is_ipv4() || endpoint.port() == 0 {
        return Err(MeshError::InvalidIp(format!(
            "WireGuard underlay endpoint {endpoint} must be IPv4 with a non-zero port"
        )));
    }
    Ok(())
}

/// Sanitize a node id into a DNS-SD instance label.
///
/// The TXT `id` field remains the authoritative identity; this only keeps the
/// SRV/PTR instance name a valid single DNS label.
fn mdns_instance_name(id: &str) -> String {
    let mut name: String = id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .take(63)
        .collect();
    if name.is_empty() {
        name.push_str("mesh-node");
    }
    name
}

/// Join capabilities into one bounded TXT value.
fn mdns_capability_text(capabilities: &[String]) -> String {
    let mut seen = std::collections::BTreeSet::new();
    for capability in capabilities {
        for entry in capability.split(',') {
            let entry = entry.trim();
            if !entry.is_empty() && !entry.chars().any(char::is_control) {
                seen.insert(entry.to_owned());
            }
        }
    }
    seen.into_iter()
        .collect::<Vec<_>>()
        .join(",")
        .chars()
        .take(240)
        .collect()
}

/// Validate the IPv4 header enough to trust the destination address.
fn ipv4_destination(packet: &[u8]) -> Option<Ipv4Addr> {
    if packet.len() < 20 || packet[0] >> 4 != 4 {
        return None;
    }
    let header_len = usize::from(packet[0] & 0x0f) * 4;
    if header_len < 20 || packet.len() < header_len {
        return None;
    }
    let total_len = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
    if total_len < header_len || total_len > packet.len() {
        return None;
    }
    Some(Ipv4Addr::new(
        packet[16], packet[17], packet[18], packet[19],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    use boringtun::noise::errors::WireGuardError;

    use crate::node::WgPublicKey;

    #[test]
    fn wireguard_buffer_size_rejects_usize_overflow() {
        assert_eq!(
            wireguard_buffer_len(32).unwrap(),
            32 + WIREGUARD_OVERHEAD_BYTES
        );
        let error = wireguard_buffer_len(usize::MAX).unwrap_err();
        assert!(error.to_string().contains("overflows usize"));
    }

    struct FakeState {
        update_calls: AtomicU64,
        age_secs: StdMutex<Option<u64>>,
        expire_on_update: AtomicBool,
        emit_packet: AtomicBool,
    }

    struct FakeTunnel {
        state: Arc<FakeState>,
    }

    impl FakeTunnel {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Arc::new(FakeState {
                    update_calls: AtomicU64::new(0),
                    age_secs: StdMutex::new(None),
                    expire_on_update: AtomicBool::new(false),
                    emit_packet: AtomicBool::new(false),
                }),
            })
        }

        fn set_age(&self, age: Option<u64>) {
            *self
                .state
                .age_secs
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = age;
        }

        fn expire_on_update(&self) {
            self.state.expire_on_update.store(true, Ordering::SeqCst);
        }

        fn emit_packet(&self) {
            self.state.emit_packet.store(true, Ordering::SeqCst);
        }

        fn update_calls(&self) -> u64 {
            self.state.update_calls.load(Ordering::SeqCst)
        }
    }

    impl PeerTunnel for FakeTunnel {
        fn decapsulate<'a>(
            &mut self,
            _src_addr: Option<IpAddr>,
            _datagram: &[u8],
            _dst: &'a mut [u8],
        ) -> TunnResult<'a> {
            TunnResult::Done
        }

        fn encapsulate<'a>(&mut self, _src: &[u8], _dst: &'a mut [u8]) -> TunnResult<'a> {
            TunnResult::Done
        }

        fn update_timers<'a>(&mut self, dst: &'a mut [u8]) -> TunnResult<'a> {
            self.state.update_calls.fetch_add(1, Ordering::SeqCst);
            if self.state.expire_on_update.load(Ordering::SeqCst) {
                self.set_age(None);
                return TunnResult::Err(WireGuardError::ConnectionExpired);
            }
            if self.state.emit_packet.load(Ordering::SeqCst) {
                let packet = b"timer";
                dst[..packet.len()].copy_from_slice(packet);
                return TunnResult::WriteToNetwork(&mut dst[..packet.len()]);
            }
            TunnResult::Done
        }

        fn format_handshake_initiation<'a>(
            &mut self,
            _dst: &'a mut [u8],
            _force_resend: bool,
        ) -> TunnResult<'a> {
            TunnResult::Done
        }

        fn stats(&self) -> (Option<Duration>, usize, usize, f32, Option<u32>) {
            let age = *self
                .state
                .age_secs
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            (age.map(Duration::from_secs), 0, 0, 0.0, None)
        }
    }

    fn test_manager() -> MeshManager {
        test_manager_with_factory(Arc::new(BoringtunTunnelFactory))
    }

    fn test_manager_with_factory(factory: Arc<dyn TunnelFactory>) -> MeshManager {
        let (node, private_key) = MeshNode::generate("self", "10.200.9.1", 0);
        let socket = UdpSocket::bind("127.0.0.1:0").expect("bind test manager socket");
        socket
            .set_nonblocking(true)
            .expect("test manager socket nonblocking");
        let (packet_tx, packet_rx) = mpsc::channel(8);
        MeshManager {
            identity: Arc::new(StdMutex::new(node)),
            inner: Arc::new(RwLock::new(Inner {
                peers: HashMap::new(),
                next_peer_index: 0,
            })),
            socket: Arc::new(socket),
            _mdns: Arc::new(StdMutex::new(None)),
            capabilities: Arc::new(Vec::new()),
            signer: None,
            rotation: Arc::new(StdMutex::new(KeyRotation::new(private_key))),
            rotation_op: Arc::new(tokio::sync::Mutex::new(())),
            failover_op: Arc::new(tokio::sync::Mutex::new(())),
            factory,
            started: Arc::new(AtomicBool::new(false)),
            stop_notify: Arc::new(Notify::new()),
            packet_tx,
            packet_rx: StdMutex::new(Some(packet_rx)),
            packet_drops: Arc::new(AtomicU64::new(0)),
            timer_poll_interval: Duration::from_millis(10),
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            transport_preference: MeshTransportPreference::Auto,
            local_transports: compiled_transports(),
            #[cfg(feature = "quic")]
            quic: None,
            transports: Arc::new(MeshTransportGuard::default()),
        }
    }

    async fn insert_fake_peer(manager: &MeshManager, peer: MeshNode, tunnel: &Arc<FakeTunnel>) {
        let endpoint = peer_endpoint(&peer, None).expect("test peer endpoint");
        manager.inner.write().await.peers.insert(
            peer.id.clone(),
            PeerState {
                node: peer,
                endpoint,
                tunnel: Some(Box::new(FakeTunnel {
                    state: Arc::clone(&tunnel.state),
                })),
                quic_outbound: None,
                quic_inbound: None,
                grace_tunnel: None,
                grace_expires: None,
                origin: PeerOrigin::Static,
                capabilities: Vec::new(),
            },
        );
    }

    #[tokio::test]
    async fn timer_poll_drives_tunnels_and_sends_their_packets() {
        let manager = test_manager();
        let receiver = UdpSocket::bind("127.0.0.1:0").expect("timer receiver");
        receiver
            .set_nonblocking(true)
            .expect("timer receiver nonblocking");
        let peer_port = receiver.local_addr().unwrap().port();
        let peer = MeshNode {
            id: "peer".to_owned(),
            wg_pubkey: MeshNode::generate("other", "10.200.9.2", 0).0.wg_pubkey,
            mesh_ip: "127.0.0.1".to_owned(),
            wg_port: peer_port,
            mesh_transports: compiled_transports(),
            mesh_quic_port: 0,
            mesh_quic_fingerprint: None,
            mesh_quic_relay_endpoint: None,
        };
        let fake = FakeTunnel::new();
        fake.emit_packet();
        insert_fake_peer(&manager, peer, &fake).await;

        let socket = UdpSocket::bind("127.0.0.1:0").expect("timer sender");
        socket
            .set_nonblocking(true)
            .expect("timer sender nonblocking");
        let async_socket = TokioUdpSocket::from_std(socket).expect("async timer sender");
        let mut out = vec![0u8; 2048];
        drive_timers(&manager.inner, &async_socket, &mut out).await;
        drive_timers(&manager.inner, &async_socket, &mut out).await;

        assert_eq!(fake.update_calls(), 2, "timers run on every poll");
        let mut received = [0u8; 32];
        let (length, _) = receiver.recv_from(&mut received).expect("timer packet");
        assert_eq!(&received[..length], b"timer");
        let (length, _) = receiver.recv_from(&mut received).expect("timer packet");
        assert_eq!(&received[..length], b"timer");
    }

    #[tokio::test]
    async fn handshake_age_comes_from_the_tunnel_and_expires_after_timeout() {
        let manager = test_manager();
        let (peer, _) = MeshNode::generate("peer", "10.200.9.2", 51820);
        let fake = FakeTunnel::new();
        insert_fake_peer(&manager, peer, &fake).await;

        fake.set_age(Some(7));
        let status = &manager.peer_statuses().await[0];
        assert!(status.established, "a fresh handshake is established");
        assert_eq!(
            status.last_handshake_age_secs,
            Some(7),
            "the age is the real tunnel handshake age, not time since construction"
        );

        fake.set_age(Some(DEFAULT_HANDSHAKE_TIMEOUT.as_secs() + 1));
        let status = &manager.peer_statuses().await[0];
        assert!(
            !status.established,
            "a handshake past REJECT_AFTER_TIME must not report established"
        );
        assert_eq!(
            status.last_handshake_age_secs,
            Some(DEFAULT_HANDSHAKE_TIMEOUT.as_secs() + 1),
            "status still reports the real (stale) age"
        );

        fake.set_age(None);
        let status = &manager.peer_statuses().await[0];
        assert!(!status.established);
        assert_eq!(status.last_handshake_age_secs, None);
    }

    #[tokio::test]
    async fn timer_expiry_clears_established_after_the_peer_stops() {
        let manager = test_manager();
        let (peer, _) = MeshNode::generate("peer", "10.200.9.2", 51820);
        let fake = FakeTunnel::new();
        fake.set_age(Some(5));
        fake.expire_on_update();
        insert_fake_peer(&manager, peer, &fake).await;

        assert!(manager.peer_statuses().await[0].established);
        let socket = UdpSocket::bind("127.0.0.1:0").expect("expiry sender");
        socket
            .set_nonblocking(true)
            .expect("expiry sender nonblocking");
        let async_socket = TokioUdpSocket::from_std(socket).expect("async expiry sender");
        let mut out = vec![0u8; 2048];
        drive_timers(&manager.inner, &async_socket, &mut out).await;

        let status = &manager.peer_statuses().await[0];
        assert!(!status.established, "timer expiry must clear established");
        assert_eq!(status.last_handshake_age_secs, None);
        assert_eq!(
            manager.list_peers().await.len(),
            1,
            "the configured peer remains available for a future handshake"
        );
    }

    #[tokio::test]
    async fn send_ipv4_without_a_peer_is_a_no_route_drop() {
        let manager = test_manager();
        let mut packet = vec![0u8; 28];
        packet[0] = 0x45;
        packet[2..4].copy_from_slice(&(28u16).to_be_bytes());
        packet[16..20].copy_from_slice(&[10, 200, 9, 99]);

        let error = manager.send_ipv4(&packet).await.unwrap_err();
        assert!(
            matches!(error, MeshError::NoRoute(_)),
            "no peer must be a routable drop, not a malformed-packet error: {error:?}"
        );
    }

    #[tokio::test]
    async fn packet_mtu_comes_from_active_peer_transports() {
        let manager = test_manager();
        assert!(manager.packet_mtu().await.is_err());

        let mut peer = MeshNode::generate("mtu-peer", "10.200.9.2", 51_820).0;
        peer.mesh_transports = vec![MeshTransport::WireGuard];
        manager.add_peer(peer).await.unwrap();
        assert_eq!(manager.packet_mtu().await.unwrap(), WG_INNER_MTU);
    }

    #[tokio::test]
    async fn discovered_peer_requires_a_valid_wireguard_key() {
        let manager = test_manager();
        let mut peer = MeshNode::generate("discovered", "10.200.9.2", 51_820).0;
        peer.wg_pubkey = WgPublicKey("not-base64".to_owned());

        let error = manager
            .add_discovered_peer(peer, vec!["video".to_owned()])
            .await
            .unwrap_err();
        assert!(
            matches!(error, MeshError::KeyError(_) | MeshError::Base64(_)),
            "an invalid advertised key must be a typed validation error: {error:?}"
        );
        assert!(
            manager.list_peers().await.is_empty(),
            "no peer/tunnel may be installed before key validation"
        );
    }

    #[tokio::test]
    async fn legacy_wg_only_peer_activates_wireguard() {
        let manager = test_manager();
        let mut peer = MeshNode::generate("legacy", "10.200.9.2", 51_820).0;
        peer.mesh_transports = vec![MeshTransport::WireGuard];

        manager
            .add_discovered_peer(peer.clone(), Vec::new())
            .await
            .expect("legacy peer is reachable over WireGuard");
        assert_eq!(
            manager.active_transport(&peer.id),
            Some(MeshTransport::WireGuard)
        );
        assert_eq!(
            manager.select_transport(&peer).unwrap(),
            MeshTransport::WireGuard
        );
    }

    #[tokio::test]
    async fn switching_to_quic_requires_draining_the_active_wireguard_link() {
        let manager = test_manager();
        let mut peer = MeshNode::generate("peer", "10.200.9.2", 51_820).0;
        manager
            .add_discovered_peer(peer.clone(), Vec::new())
            .await
            .expect("initial WireGuard peer");
        assert_eq!(
            manager.active_transport(&peer.id),
            Some(MeshTransport::WireGuard)
        );

        peer.mesh_transports = vec![MeshTransport::Quic];
        let error = manager
            .add_discovered_peer(peer.clone(), Vec::new())
            .await
            .unwrap_err();
        assert!(
            matches!(error, MeshError::TransportConflict(_)),
            "a transport switch must drain the old link first: {error:?}"
        );
        assert_eq!(
            manager.active_transport(&peer.id),
            Some(MeshTransport::WireGuard)
        );
    }

    #[tokio::test]
    async fn quic_only_peer_never_falls_back_to_wireguard() {
        let manager = test_manager();
        let mut peer = MeshNode::generate("quic-only", "10.200.9.2", 51_820).0;
        peer.mesh_transports = vec![MeshTransport::Quic];

        let error = manager
            .add_discovered_peer(peer.clone(), Vec::new())
            .await
            .unwrap_err();
        assert!(
            matches!(error, MeshError::TransportUnavailable(_)),
            "a QUIC-only peer needs a QUIC listener and must not silently use WG: {error:?}"
        );
        assert!(manager.list_peers().await.is_empty());
        assert_eq!(manager.active_transport(&peer.id), None);
        assert_eq!(
            manager.select_transport(&peer).unwrap(),
            MeshTransport::Quic
        );
    }

    #[tokio::test]
    async fn discovered_peer_updates_endpoint_without_a_duplicate_tunnel() {
        let manager = test_manager();
        let peer = MeshNode::generate("peer", "10.200.9.2", 51_820).0;
        assert_eq!(
            manager
                .add_discovered_peer(peer.clone(), vec!["video".to_owned()])
                .await
                .unwrap(),
            PeerChange::Added
        );
        assert_eq!(
            manager
                .add_discovered_peer(peer.clone(), vec!["video".to_owned()])
                .await
                .unwrap(),
            PeerChange::Unchanged
        );

        let mut moved = peer.clone();
        moved.mesh_ip = "10.200.9.3".to_owned();
        let change = manager
            .add_discovered_peer(moved.clone(), vec!["video".to_owned()])
            .await
            .unwrap();
        assert_eq!(change, PeerChange::Updated { previous: peer });
        let peers = manager.list_peers().await;
        assert_eq!(peers.len(), 1, "one id must own exactly one tunnel");
        assert_eq!(peers[0].mesh_ip, "10.200.9.3");
        let statuses = manager.peer_statuses().await;
        assert_eq!(statuses[0].origin, PeerOrigin::Discovered);
        assert_eq!(statuses[0].capabilities, vec!["video"]);
    }

    #[tokio::test]
    async fn static_peer_is_never_overwritten_or_removed_by_discovery() {
        let manager = test_manager();
        let static_peer = MeshNode::generate("static", "10.200.9.2", 51_820).0;
        manager.add_peer(static_peer.clone()).await.unwrap();

        let mut conflict = static_peer.clone();
        conflict.mesh_ip = "10.200.9.99".to_owned();
        let error = manager
            .add_discovered_peer(conflict, Vec::new())
            .await
            .unwrap_err();
        assert!(
            matches!(error, MeshError::DiscoveryConflict(_)),
            "a static peer must win the conflict: {error:?}"
        );
        assert_eq!(manager.list_peers().await, vec![static_peer.clone()]);

        let error = manager.remove_discovered_peer("static").await.unwrap_err();
        assert!(matches!(error, MeshError::DiscoveryConflict(_)));
        assert_eq!(manager.list_peers().await, vec![static_peer]);
    }

    #[tokio::test]
    async fn discovered_mesh_ip_cannot_collide_with_another_peer() {
        let manager = test_manager();
        let first = MeshNode::generate("first", "10.200.9.2", 51_820).0;
        let second = MeshNode::generate("second", "10.200.9.2", 51_821).0;
        manager
            .add_discovered_peer(first, Vec::new())
            .await
            .unwrap();
        let error = manager
            .add_discovered_peer(second, Vec::new())
            .await
            .unwrap_err();
        assert!(
            matches!(error, MeshError::DiscoveryConflict(_)),
            "two peer ids must not share one mesh IP: {error:?}"
        );

        let own_ip = MeshNode::generate("intruder", "10.200.9.1", 51_822).0;
        let error = manager
            .add_discovered_peer(own_ip, Vec::new())
            .await
            .unwrap_err();
        assert!(
            matches!(error, MeshError::DiscoveryConflict(_)),
            "a discovered peer must not take this node's own mesh IP: {error:?}"
        );
    }

    /// Factory that can fail one peer on demand and records key generations.
    struct RotatingTestFactory {
        fail_peer: StdMutex<Option<String>>,
        created: StdMutex<Vec<String>>,
        keys: StdMutex<Vec<String>>,
    }

    impl RotatingTestFactory {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                fail_peer: StdMutex::new(None),
                created: StdMutex::new(Vec::new()),
                keys: StdMutex::new(Vec::new()),
            })
        }

        fn fail_for(&self, peer_id: &str) {
            *self
                .fail_peer
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(peer_id.to_owned());
        }
    }

    impl TunnelFactory for RotatingTestFactory {
        fn create(
            &self,
            local_key: &WgPrivateKey,
            peer: &MeshNode,
            _index: u32,
        ) -> Result<Box<dyn PeerTunnel>> {
            if self
                .fail_peer
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_deref()
                == Some(peer.id.as_str())
            {
                return Err(MeshError::TunnelError(format!(
                    "injected failure for {}",
                    peer.id
                )));
            }
            self.created
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(peer.id.clone());
            self.keys
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(local_key.public_key().0);
            let fake = FakeTunnel::new();
            Ok(Box::new(FakeTunnel {
                state: fake.state.clone(),
            }))
        }
    }

    #[tokio::test]
    async fn rotation_updates_every_peer_and_reports_a_secret_free_status() {
        let factory = RotatingTestFactory::new();
        let manager = test_manager_with_factory(factory.clone());
        let peer_a = MeshNode::generate("peer-a", "10.200.9.2", 51_820).0;
        let peer_b = MeshNode::generate("peer-b", "10.200.9.3", 51_821).0;
        insert_fake_peer(&manager, peer_a, &FakeTunnel::new()).await;
        insert_fake_peer(&manager, peer_b, &FakeTunnel::new()).await;

        let old_public = manager.public_key();
        let status = manager
            .rotate_keys(Duration::from_secs(30))
            .await
            .expect("rotation succeeds");

        assert_eq!(status.key_id, 2);
        assert_ne!(status.public_key, old_public.0);
        assert_eq!(manager.public_key().0, status.public_key);
        assert_eq!(status.grace_secs, 30);
        assert!(status.grace_remaining_secs.is_some());
        assert_eq!(
            status.previous_fingerprint,
            Some(crate::rotation::fingerprint(&old_public))
        );
        assert_eq!(
            factory
                .created
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .len(),
            2,
            "every peer tunnel must be rebuilt with the new key"
        );
        let serialized = serde_json::to_string(&status).unwrap();
        assert!(!serialized.contains("private"));
        assert!(!serialized.contains("secret"));

        {
            let guard = manager.inner.read().await;
            for peer in guard.peers.values() {
                assert!(peer.grace_tunnel.is_some(), "old tunnel kept for grace");
                assert!(peer.grace_expires.is_some());
            }
        }
    }

    #[tokio::test]
    async fn rotation_failure_rolls_back_the_key_and_every_peer() {
        let factory = RotatingTestFactory::new();
        factory.fail_for("peer-b");
        let manager = test_manager_with_factory(factory);
        let peer_a = MeshNode::generate("peer-a", "10.200.9.2", 51_820).0;
        let peer_b = MeshNode::generate("peer-b", "10.200.9.3", 51_821).0;
        insert_fake_peer(&manager, peer_a, &FakeTunnel::new()).await;
        insert_fake_peer(&manager, peer_b, &FakeTunnel::new()).await;
        let before = manager.rotation_status();

        let error = manager
            .rotate_keys(Duration::from_secs(30))
            .await
            .expect_err("a peer that cannot be rebuilt must reject rotation");
        assert!(
            matches!(error, MeshError::RotationFailed(_)),
            "typed rotation failure, got {error:?}"
        );

        let after = manager.rotation_status();
        assert_eq!(after, before, "status/key must be unchanged after rollback");
        let guard = manager.inner.read().await;
        for peer in guard.peers.values() {
            assert!(
                peer.grace_tunnel.is_none(),
                "no peer may keep a half-applied grace tunnel"
            );
        }
    }

    #[tokio::test]
    async fn grace_expiry_removes_the_old_tunnels_and_previous_key() {
        let manager = test_manager();
        let peer = MeshNode::generate("peer", "10.200.9.2", 51_820).0;
        insert_fake_peer(&manager, peer, &FakeTunnel::new()).await;
        let status = manager.rotate_keys(Duration::from_secs(30)).await.unwrap();
        assert!(status.grace_remaining_secs.is_some());

        let future = Instant::now() + Duration::from_secs(31);
        assert!(
            manager.sweep_grace_at(future).await,
            "expiry must clear the grace window"
        );
        let after = manager.rotation_status();
        assert_eq!(after.grace_remaining_secs, None);
        assert_eq!(after.previous_fingerprint, None);
        let guard = manager.inner.read().await;
        for peer in guard.peers.values() {
            assert!(peer.grace_tunnel.is_none());
            assert!(peer.grace_expires.is_none());
        }
    }

    #[tokio::test]
    async fn rotation_accepts_only_an_authorized_previous_peer_key() {
        let manager = test_manager();
        let old = MeshNode::generate("peer", "10.200.9.2", 51_820).0;
        manager
            .add_discovered_peer(old.clone(), Vec::new())
            .await
            .unwrap();
        let mut rotated = old.clone();
        rotated.wg_pubkey = WgPrivateKey::generate().public_key();

        let error = manager
            .add_discovered_peer(rotated.clone(), Vec::new())
            .await
            .unwrap_err();
        assert!(
            matches!(error, MeshError::DiscoveryConflict(_)),
            "an unrelated key change remains a conflict: {error:?}"
        );

        let change = manager
            .add_discovered_peer_rotated(
                rotated.clone(),
                Vec::new(),
                None,
                vec![old.wg_pubkey.0.clone()],
            )
            .await
            .unwrap();
        assert_eq!(
            change,
            PeerChange::Updated {
                previous: old.clone()
            }
        );
        assert_eq!(manager.list_peers().await, vec![rotated]);
    }

    #[test]
    fn signed_advertisement_txt_is_bounded_and_secret_free() {
        let signer = Arc::new(crate::discovery_auth::ClusterSigningKey::from_seed(
            [42u8; 32],
        ));
        let (node, _) = MeshNode::generate("node-a", "10.200.9.1", 51_820);
        let previous = vec![WgPrivateKey::generate().public_key().0];
        let capabilities = vec!["video".to_owned(), "audio".to_owned(), "hid".to_owned()];
        let properties = advertisement_properties(
            &node,
            &previous,
            51_820,
            &capabilities,
            Some(&signer),
            SystemTime::now(),
        )
        .expect("signed properties");

        for property in &properties {
            assert!(
                property.len() <= 255,
                "TXT property exceeds one DNS character-string: {} bytes",
                property.len()
            );
        }
        let joined = properties.join("\u{1f}");
        assert!(joined.contains("key_id="));
        assert!(joined.contains("ts="));
        assert!(joined.contains("nonce="));
        assert!(joined.contains("sig="));
        assert!(joined.contains("prev_pubkey="));
        let private = B64.encode([42u8; 32]);
        assert!(
            !joined.contains(&private),
            "private cluster seed must never appear in TXT"
        );
        assert!(properties.len() < 32);
        assert!(joined.len() < 1_024);
    }

    #[test]
    fn unsigned_advertisement_keeps_the_existing_txt_shape() {
        let (node, _) = MeshNode::generate("node-b", "10.200.9.2", 51_820);
        let properties = advertisement_properties(
            &node,
            &[],
            51_820,
            &["video".to_owned()],
            None,
            SystemTime::now(),
        )
        .unwrap();
        let joined = properties.join("\u{1f}");
        assert!(joined.contains("id=node-b"));
        assert!(joined.contains("cap=video"));
        assert!(joined.contains("mesh_transports=wg,quic"));
        assert!(!joined.contains("sig="));
        assert!(!joined.contains("nonce="));
    }

    #[test]
    fn advertisement_carries_the_quic_port_and_certificate_pin() {
        let (mut node, _) = MeshNode::generate("node-c", "10.200.9.3", 51_820);
        node.mesh_quic_port = 51_821;
        node.mesh_quic_fingerprint = Some("AB".repeat(32));
        let properties =
            advertisement_properties(&node, &[], 51_820, &[], None, SystemTime::now()).unwrap();
        let joined = properties.join("\u{1f}");
        assert!(joined.contains("mesh_quic_port=51821"));
        assert!(joined.contains(&format!("mesh_quic_fingerprint={}", "AB".repeat(32))));

        node.mesh_quic_port = 0;
        node.mesh_quic_fingerprint = None;
        let properties =
            advertisement_properties(&node, &[], 51_820, &[], None, SystemTime::now()).unwrap();
        let joined = properties.join("\u{1f}");
        assert!(!joined.contains("mesh_quic_port="));
        assert!(!joined.contains("mesh_quic_fingerprint="));
    }
}
