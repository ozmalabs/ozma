//! Mesh transport model and the link abstraction shared by WireGuard and the
//! QUIC tunnel.
//!
//! The overlay is transport-independent: both links carry complete inner IP
//! packets for the same `10.200.0.0/16` addresses, routes, DNS and policy. A
//! peer has exactly one active transport at a time; [`MeshTransportGuard`]
//! enforces that locally and [`MeshTransportPreference`] implements the
//! `OZMA_MESH_TRANSPORT=auto|wg|quic` selection rule.
//!
//! WireGuard remains the default where both peers support it. QUIC is chosen
//! when either side cannot run WireGuard. Switching must drain the old link
//! first; this module never opens two links to one peer.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::error::{MeshError, Result};
use crate::node::MeshNode;
use crate::tunnel::WgTunnel;

/// Environment variable controlling mesh tunnel selection.
pub const MESH_TRANSPORT_ENV: &str = "OZMA_MESH_TRANSPORT";

/// Inner IP MTU used by the existing WireGuard dataplane.
pub const WG_INNER_MTU: usize = 1420;

/// Default requested inner MTU for a QUIC mesh tunnel.
///
/// 1280 is the IPv6 minimum path MTU. The QUIC tunnel negotiates the actual
/// inner MTU down to the connection's datagram budget, so the effective value
/// can be lower (see [`crate::quic_tunnel::QuicMeshLink::mtu`]).
pub const DEFAULT_QUIC_TUNNEL_MTU: u16 = 1280;

/// Largest inner MTU a QUIC mesh tunnel may request.
pub const MAX_QUIC_TUNNEL_MTU: u16 = 1280;

/// Smallest inner MTU accepted for a QUIC mesh tunnel.
pub const MIN_QUIC_TUNNEL_MTU: u16 = 576;

/// ALPN used by the compact IP-over-QUIC datagram tunnel.
pub const DEFAULT_MESH_ALPN: &str = "ozma-mesh/1";

/// WireGuard handshake age after which a peer is no longer reported as
/// established (WireGuard's `REJECT_AFTER_TIME`).
const WG_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(180);

/// How a mesh link is carried.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeshTransport {
    /// Userspace or kernel WireGuard over UDP.
    #[default]
    WireGuard,
    /// IP-over-QUIC datagrams with mutual certificate pinning.
    Quic,
}

impl MeshTransport {
    /// All transports, in preference order for `auto`.
    pub const ALL: [Self; 2] = [Self::WireGuard, Self::Quic];

    /// Canonical wire/serde name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WireGuard => "wireguard",
            Self::Quic => "quic",
        }
    }

    /// Controller/Connect advertisement name (`mesh.transports=wg,quic`).
    pub const fn advertisement_name(self) -> &'static str {
        match self {
            Self::WireGuard => "wg",
            Self::Quic => "quic",
        }
    }
}

impl fmt::Display for MeshTransport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for MeshTransport {
    type Err = MeshError;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "wg" | "wireguard" => Ok(Self::WireGuard),
            "quic" => Ok(Self::Quic),
            other => Err(MeshError::TransportInvalid(format!(
                "unknown mesh transport {other:?}; expected wg or quic"
            ))),
        }
    }
}

/// Parse a comma-separated transport advertisement (`wg,quic`).
pub fn parse_transport_list(value: &str) -> Result<Vec<MeshTransport>> {
    let mut transports = Vec::new();
    for entry in value.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let transport = MeshTransport::from_str(entry)?;
        if !transports.contains(&transport) {
            transports.push(transport);
        }
    }
    Ok(transports)
}

/// Format a transport advertisement (`wg,quic`).
pub fn format_transport_list(transports: &[MeshTransport]) -> String {
    transports
        .iter()
        .map(|transport| transport.advertisement_name())
        .collect::<Vec<_>>()
        .join(",")
}

/// Transports this build can activate.
pub fn compiled_transports() -> Vec<MeshTransport> {
    #[cfg(feature = "quic")]
    {
        vec![MeshTransport::WireGuard, MeshTransport::Quic]
    }
    #[cfg(not(feature = "quic"))]
    {
        vec![MeshTransport::WireGuard]
    }
}

/// `OZMA_MESH_TRANSPORT` preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MeshTransportPreference {
    /// WireGuard when both peers support it, otherwise QUIC.
    #[default]
    Auto,
    /// Require WireGuard.
    WireGuard,
    /// Require the QUIC tunnel.
    Quic,
}

impl MeshTransportPreference {
    /// Read `OZMA_MESH_TRANSPORT`, defaulting to `auto` when unset or empty.
    pub fn from_env() -> Result<Self> {
        match std::env::var(MESH_TRANSPORT_ENV) {
            Ok(value) => Self::from_str(&value),
            Err(std::env::VarError::NotPresent) => Ok(Self::Auto),
            Err(std::env::VarError::NotUnicode(_)) => Err(MeshError::TransportInvalid(format!(
                "{MESH_TRANSPORT_ENV} is not valid UTF-8"
            ))),
        }
    }

    /// Select one transport for a peer.
    ///
    /// `local` and `peer` are the transports each side supports. `auto` picks
    /// WireGuard only when both sides list it; otherwise QUIC when both list
    /// it. An explicit preference fails with a typed error instead of silently
    /// falling back.
    pub fn select(self, local: &[MeshTransport], peer: &[MeshTransport]) -> Result<MeshTransport> {
        match self {
            Self::Auto => {
                if local.contains(&MeshTransport::WireGuard)
                    && peer.contains(&MeshTransport::WireGuard)
                {
                    return Ok(MeshTransport::WireGuard);
                }
                if local.contains(&MeshTransport::Quic) && peer.contains(&MeshTransport::Quic) {
                    return Ok(MeshTransport::Quic);
                }
                if !local.contains(&MeshTransport::WireGuard)
                    && !local.contains(&MeshTransport::Quic)
                {
                    return Err(MeshError::TransportUnavailable(
                        "this build has no mesh transport".to_owned(),
                    ));
                }
                if peer.is_empty() {
                    return Err(MeshError::TransportUnsupported(
                        "peer advertised no mesh transports".to_owned(),
                    ));
                }
                Err(MeshError::TransportUnavailable(format!(
                    "no common mesh transport: local [{}], peer [{}]",
                    format_transport_list(local),
                    format_transport_list(peer)
                )))
            }
            Self::WireGuard => {
                require_supported(MeshTransport::WireGuard, local, peer)?;
                Ok(MeshTransport::WireGuard)
            }
            Self::Quic => {
                require_supported(MeshTransport::Quic, local, peer)?;
                Ok(MeshTransport::Quic)
            }
        }
    }
}

fn require_supported(
    transport: MeshTransport,
    local: &[MeshTransport],
    peer: &[MeshTransport],
) -> Result<()> {
    if !local.contains(&transport) {
        return Err(MeshError::TransportUnavailable(format!(
            "{transport} is not compiled or enabled on this node"
        )));
    }
    if !peer.contains(&transport) {
        return Err(MeshError::TransportUnsupported(format!(
            "peer does not advertise {transport}"
        )));
    }
    Ok(())
}

impl FromStr for MeshTransportPreference {
    type Err = MeshError;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "wg" | "wireguard" => Ok(Self::WireGuard),
            "quic" => Ok(Self::Quic),
            other => Err(MeshError::TransportInvalid(format!(
                "invalid {MESH_TRANSPORT_ENV}={other:?}; expected auto, wg or quic"
            ))),
        }
    }
}

/// Local single-active-transport guard.
///
/// The guard is deliberately not an async lock: selection and activation are
/// atomic with respect to other local selection calls, while the caller drains
/// the old link before calling [`MeshTransportGuard::deactivate`].
#[derive(Debug, Default)]
pub struct MeshTransportGuard {
    active: Mutex<HashMap<String, MeshTransport>>,
}

impl MeshTransportGuard {
    /// Select a transport and mark it active for `peer_id`.
    ///
    /// Returns [`MeshError::TransportConflict`] if another transport is
    /// already active for the peer. Re-activating the same transport is
    /// idempotent.
    pub fn select_and_activate(
        &self,
        preference: MeshTransportPreference,
        local: &[MeshTransport],
        peer: &[MeshTransport],
        peer_id: &str,
    ) -> Result<MeshTransport> {
        let transport = preference.select(local, peer)?;
        self.activate(peer_id, transport)?;
        Ok(transport)
    }

    /// Mark `transport` active for `peer_id`.
    pub fn activate(&self, peer_id: &str, transport: MeshTransport) -> Result<()> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match active.get(peer_id) {
            Some(current) if *current == transport => Ok(()),
            Some(current) => Err(MeshError::TransportConflict(format!(
                "peer {peer_id} already has an active {current} link; drain it before activating {transport}"
            ))),
            None => {
                active.insert(peer_id.to_owned(), transport);
                Ok(())
            }
        }
    }

    /// Atomically replace the active transport for a peer.
    ///
    /// Used by failover after the old link was drained and the replacement is
    /// established. A mismatch is a typed [`MeshError::TransportConflict`], so
    /// two concurrent failovers can never leave two transports marked active.
    pub fn switch(&self, peer_id: &str, from: MeshTransport, to: MeshTransport) -> Result<()> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match active.get(peer_id).copied() {
            Some(current) if current == from => {
                active.insert(peer_id.to_owned(), to);
                Ok(())
            }
            Some(current) => Err(MeshError::TransportConflict(format!(
                "peer {peer_id} has an active {current} link; cannot switch from {from} to {to}"
            ))),
            None => Err(MeshError::TransportConflict(format!(
                "peer {peer_id} has no active link to switch from {from}"
            ))),
        }
    }

    /// Remove the active transport for a peer after its link was drained.
    pub fn deactivate(&self, peer_id: &str) -> Option<MeshTransport> {
        self.active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(peer_id)
    }

    /// Current transport for a peer, if a link is active.
    pub fn active(&self, peer_id: &str) -> Option<MeshTransport> {
        self.active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(peer_id)
            .copied()
    }
}

/// One way to reach a mesh peer's tunnel endpoint.
///
/// Mirrors `ozma.v1.TunnelDescriptor` in the SDK proto. QUIC descriptors must
/// carry a certificate fingerprint; an unauthenticated QUIC peer is never
/// accepted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelDescriptor {
    /// WireGuard or QUIC.
    pub transport: MeshTransport,
    /// `IP:PORT` for this slice (hostnames are resolved by the caller).
    pub endpoint: String,
    /// Lowercase hex SHA-256 of the peer certificate (QUIC only, required).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_fingerprint: Option<String>,
    /// ALPN override; defaults to `ozma-mesh/1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alpn: Option<String>,
    /// Requested inner MTU. `0` means the transport default.
    #[serde(default)]
    pub mtu: u16,
}

impl TunnelDescriptor {
    /// A WireGuard tunnel descriptor.
    pub fn wireguard(endpoint: impl Into<String>) -> Self {
        Self {
            transport: MeshTransport::WireGuard,
            endpoint: endpoint.into(),
            certificate_fingerprint: None,
            alpn: None,
            mtu: WG_INNER_MTU as u16,
        }
    }

    /// A QUIC tunnel descriptor with a pinned peer certificate.
    pub fn quic(
        endpoint: impl Into<String>,
        certificate_fingerprint: impl Into<String>,
        alpn: Option<String>,
        mtu: u16,
    ) -> Self {
        Self {
            transport: MeshTransport::Quic,
            endpoint: endpoint.into(),
            certificate_fingerprint: Some(certificate_fingerprint.into()),
            alpn,
            mtu,
        }
    }

    /// Requested inner MTU, substituting the transport default for `0`.
    pub fn effective_mtu(&self) -> u16 {
        if self.mtu == 0 {
            match self.transport {
                MeshTransport::WireGuard => WG_INNER_MTU as u16,
                MeshTransport::Quic => DEFAULT_QUIC_TUNNEL_MTU,
            }
        } else {
            self.mtu
        }
    }

    /// Validate transport-specific fields.
    pub fn validate(&self) -> Result<()> {
        if self.endpoint.trim().is_empty() {
            return Err(MeshError::TransportInvalid(
                "tunnel endpoint must not be empty".to_owned(),
            ));
        }
        if let Some(alpn) = &self.alpn {
            if alpn.is_empty() || alpn.len() > 255 {
                return Err(MeshError::TransportInvalid(
                    "tunnel ALPN must be 1-255 bytes".to_owned(),
                ));
            }
        }
        match self.transport {
            MeshTransport::WireGuard => Ok(()),
            MeshTransport::Quic => {
                let fingerprint = self.certificate_fingerprint.as_deref().ok_or_else(|| {
                    MeshError::TunnelUnauthenticated(
                        "QUIC tunnel descriptor has no certificate fingerprint".to_owned(),
                    )
                })?;
                parse_certificate_fingerprint(fingerprint)?;
                let mtu = self.effective_mtu();
                if !(MIN_QUIC_TUNNEL_MTU..=MAX_QUIC_TUNNEL_MTU).contains(&mtu) {
                    return Err(MeshError::TunnelMtu(format!(
                        "QUIC inner MTU {mtu} must be in {MIN_QUIC_TUNNEL_MTU}..={MAX_QUIC_TUNNEL_MTU}"
                    )));
                }
                Ok(())
            }
        }
    }
}

/// Parse a certificate SHA-256 fingerprint.
///
/// Accepts plain lowercase/uppercase hex, colon-separated hex, and an optional
/// `sha256:` prefix. Returns the 32 raw digest bytes.
pub fn parse_certificate_fingerprint(value: &str) -> Result<[u8; 32]> {
    let value = value.trim();
    let value = value
        .strip_prefix("sha256:")
        .or_else(|| value.strip_prefix("SHA256:"))
        .unwrap_or(value);
    let hex: String = value
        .chars()
        .filter(|character| *character != ':' && !character.is_ascii_whitespace())
        .collect();
    if hex.len() != 64 {
        return Err(MeshError::TransportInvalid(format!(
            "certificate fingerprint must be 64 hex characters, got {}",
            hex.len()
        )));
    }
    let mut bytes = [0u8; 32];
    for (index, chunk) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let text = std::str::from_utf8(chunk)
            .map_err(|_| MeshError::TransportInvalid("fingerprint is not ASCII".to_owned()))?;
        bytes[index] = u8::from_str_radix(text, 16)
            .map_err(|_| MeshError::TransportInvalid("fingerprint is not valid hex".to_owned()))?;
    }
    Ok(bytes)
}

/// Format raw certificate digest bytes as lowercase hex.
pub fn format_certificate_fingerprint(bytes: &[u8; 32]) -> String {
    let mut output = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

/// Common link counters and health snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeshLinkStats {
    pub transport: MeshTransport,
    pub established: bool,
    pub mtu: u16,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub tx_packets: u64,
    pub rx_packets: u64,
    pub rtt_ms: Option<u32>,
    /// Transport loss estimate in `0.0..=1.0` (0 when unavailable).
    pub loss: f32,
}

/// One established (or establishing) link to a mesh peer.
///
/// Both transports carry complete inner IP packets. `send_packet` and
/// `recv_packet` never include transport headers and never expose key
/// material. Implementations support one concurrent sender and receiver; the
/// owner is expected to keep exactly one link per peer (see
/// [`MeshTransportGuard`]).
#[async_trait]
pub trait MeshLink: Send + Sync {
    /// Which transport backs this link.
    fn transport(&self) -> MeshTransport;

    /// Remote peer identity.
    fn peer(&self) -> &MeshNode;

    /// Effective inner IP MTU.
    fn mtu(&self) -> usize;

    /// Whether the tunnel is usable now.
    fn is_established(&self) -> bool;

    /// Initiate or confirm the tunnel handshake.
    async fn establish(&self) -> Result<()>;

    /// Close the link. Idempotent.
    async fn close(&self) -> Result<()>;

    /// Send one complete inner IP packet; returns its length.
    async fn send_packet(&self, packet: &[u8]) -> Result<usize>;

    /// Receive one complete inner IP packet.
    async fn recv_packet(&self) -> Result<Vec<u8>>;

    /// Counters and path health.
    fn stats(&self) -> MeshLinkStats;
}

/// [`MeshLink`] backed by the existing userspace WireGuard tunnel.
///
/// This adapter deliberately wraps [`WgTunnel`] rather than changing the
/// manager/dataplane path; existing WireGuard behaviour is unchanged. The
/// tunnel state sits behind a Tokio mutex while the socket read happens
/// outside it, so send and receive can run concurrently.
pub struct WgMeshLink {
    tunnel: tokio::sync::Mutex<WgTunnel>,
    socket: std::sync::Arc<tokio::net::UdpSocket>,
    peer_addr: std::net::SocketAddr,
    peer: MeshNode,
    metrics: Mutex<MeshLinkStats>,
    tx_packets: AtomicU64,
    rx_packets: AtomicU64,
    closed: std::sync::atomic::AtomicBool,
}

impl WgMeshLink {
    /// Build a WireGuard link to `peer` at `peer_addr` on `socket`.
    pub fn new(
        keypair: &crate::keys::WgKeypair,
        peer: MeshNode,
        peer_addr: std::net::SocketAddr,
        socket: std::sync::Arc<tokio::net::UdpSocket>,
    ) -> Result<Self> {
        let tunnel = WgTunnel::new(keypair, peer.clone(), peer_addr, socket)?;
        let socket = tunnel.socket();
        Ok(Self {
            tunnel: tokio::sync::Mutex::new(tunnel),
            socket,
            peer_addr,
            peer,
            metrics: Mutex::new(MeshLinkStats {
                transport: MeshTransport::WireGuard,
                established: false,
                mtu: WG_INNER_MTU as u16,
                tx_bytes: 0,
                rx_bytes: 0,
                tx_packets: 0,
                rx_packets: 0,
                rtt_ms: None,
                loss: 0.0,
            }),
            tx_packets: AtomicU64::new(0),
            rx_packets: AtomicU64::new(0),
            closed: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn snapshot(&self, tunnel: &WgTunnel) -> MeshLinkStats {
        let (age, tx_bytes, rx_bytes, loss, rtt_ms) = tunnel.stats();
        MeshLinkStats {
            transport: MeshTransport::WireGuard,
            established: !self.closed.load(Ordering::Relaxed)
                && age.is_some_and(|last| last <= WG_HANDSHAKE_TIMEOUT),
            mtu: WG_INNER_MTU as u16,
            tx_bytes: tx_bytes as u64,
            rx_bytes: rx_bytes as u64,
            tx_packets: self.tx_packets.load(Ordering::Relaxed),
            rx_packets: self.rx_packets.load(Ordering::Relaxed),
            rtt_ms,
            loss,
        }
    }

    fn store(&self, stats: MeshLinkStats) {
        *self
            .metrics
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = stats;
    }
}

#[async_trait]
impl MeshLink for WgMeshLink {
    fn transport(&self) -> MeshTransport {
        MeshTransport::WireGuard
    }

    fn peer(&self) -> &MeshNode {
        &self.peer
    }

    fn mtu(&self) -> usize {
        WG_INNER_MTU
    }

    fn is_established(&self) -> bool {
        self.metrics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .established
    }

    async fn establish(&self) -> Result<()> {
        if self.closed.load(Ordering::Relaxed) {
            return Err(MeshError::TransportUnavailable(
                "WireGuard link is closed".to_owned(),
            ));
        }
        let mut tunnel = self.tunnel.lock().await;
        tunnel.initiate_handshake().await?;
        let stats = self.snapshot(&tunnel);
        self.store(stats);
        Ok(())
    }

    async fn close(&self) -> Result<()> {
        self.closed.store(true, Ordering::Relaxed);
        Ok(())
    }

    async fn send_packet(&self, packet: &[u8]) -> Result<usize> {
        if self.closed.load(Ordering::Relaxed) {
            return Err(MeshError::TransportUnavailable(
                "WireGuard link is closed".to_owned(),
            ));
        }
        if packet.len() > WG_INNER_MTU {
            return Err(MeshError::TunnelPacketTooLarge {
                size: packet.len(),
                limit: WG_INNER_MTU,
            });
        }
        let mut tunnel = self.tunnel.lock().await;
        tunnel.send_plaintext(packet).await?;
        self.tx_packets.fetch_add(1, Ordering::Relaxed);
        let stats = self.snapshot(&tunnel);
        self.store(stats);
        Ok(packet.len())
    }

    async fn recv_packet(&self) -> Result<Vec<u8>> {
        let mut buffer = vec![0u8; 65_535];
        loop {
            if self.closed.load(Ordering::Relaxed) {
                return Err(MeshError::TransportUnavailable(
                    "WireGuard link is closed".to_owned(),
                ));
            }
            let (length, source) = self.socket.recv_from(&mut buffer).await?;
            if source != self.peer_addr {
                debug!(peer = %self.peer.id, %source,
                       "WireGuard link ignored a datagram from an unexpected source");
                continue;
            }
            let mut tunnel = self.tunnel.lock().await;
            let packet = tunnel.receive_packet(&buffer[..length]).await?;
            let stats = self.snapshot(&tunnel);
            self.store(stats);
            if let Some(packet) = packet {
                if packet.len() > WG_INNER_MTU {
                    return Err(MeshError::TunnelPacketTooLarge {
                        size: packet.len(),
                        limit: WG_INNER_MTU,
                    });
                }
                self.rx_packets.fetch_add(1, Ordering::Relaxed);
                let stats = self.snapshot(&tunnel);
                self.store(stats);
                return Ok(packet);
            }
        }
    }

    fn stats(&self) -> MeshLinkStats {
        self.metrics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_string_forms_are_stable() {
        assert_eq!(MeshTransport::WireGuard.as_str(), "wireguard");
        assert_eq!(MeshTransport::Quic.as_str(), "quic");
        assert_eq!(MeshTransport::WireGuard.advertisement_name(), "wg");
        assert_eq!(
            "wg".parse::<MeshTransport>().unwrap(),
            MeshTransport::WireGuard
        );
        assert_eq!(
            "wireguard".parse::<MeshTransport>().unwrap(),
            MeshTransport::WireGuard
        );
        assert_eq!(
            "QUIC".parse::<MeshTransport>().unwrap(),
            MeshTransport::Quic
        );
        assert!("tcp".parse::<MeshTransport>().is_err());
        assert_eq!(
            serde_json::to_string(&MeshTransport::WireGuard).unwrap(),
            "\"wireguard\""
        );
        assert_eq!(
            serde_json::to_string(&MeshTransport::Quic).unwrap(),
            "\"quic\""
        );
    }

    #[test]
    fn transport_list_round_trips() {
        let parsed = parse_transport_list(" wg, QUIC,wg ").unwrap();
        assert_eq!(parsed, vec![MeshTransport::WireGuard, MeshTransport::Quic]);
        assert_eq!(format_transport_list(&parsed), "wg,quic");
    }

    #[test]
    fn preference_parses_auto_and_explicit_values() {
        assert_eq!(
            "auto".parse::<MeshTransportPreference>().unwrap(),
            MeshTransportPreference::Auto
        );
        assert_eq!(
            "".parse::<MeshTransportPreference>().unwrap(),
            MeshTransportPreference::Auto
        );
        assert_eq!(
            "wg".parse::<MeshTransportPreference>().unwrap(),
            MeshTransportPreference::WireGuard
        );
        assert_eq!(
            "wireguard".parse::<MeshTransportPreference>().unwrap(),
            MeshTransportPreference::WireGuard
        );
        assert_eq!(
            "quic".parse::<MeshTransportPreference>().unwrap(),
            MeshTransportPreference::Quic
        );
        assert!("udp".parse::<MeshTransportPreference>().is_err());
    }

    #[test]
    fn auto_prefers_wireguard_when_both_support_it() {
        let transport = MeshTransportPreference::Auto
            .select(&MeshTransport::ALL, &MeshTransport::ALL)
            .unwrap();
        assert_eq!(transport, MeshTransport::WireGuard);
    }

    #[test]
    fn auto_uses_wireguard_for_a_legacy_wg_only_peer() {
        let transport = MeshTransportPreference::Auto
            .select(&MeshTransport::ALL, &[MeshTransport::WireGuard])
            .unwrap();
        assert_eq!(transport, MeshTransport::WireGuard);
    }

    #[test]
    fn auto_uses_quic_when_both_sides_are_quic_only() {
        let transport = MeshTransportPreference::Auto
            .select(&[MeshTransport::Quic], &[MeshTransport::Quic])
            .unwrap();
        assert_eq!(transport, MeshTransport::Quic);
    }

    #[test]
    fn auto_uses_quic_when_the_peer_lacks_wireguard() {
        let transport = MeshTransportPreference::Auto
            .select(&MeshTransport::ALL, &[MeshTransport::Quic])
            .unwrap();
        assert_eq!(transport, MeshTransport::Quic);
    }

    #[test]
    fn auto_uses_quic_when_the_local_build_lacks_wireguard() {
        let transport = MeshTransportPreference::Auto
            .select(&[MeshTransport::Quic], &MeshTransport::ALL)
            .unwrap();
        assert_eq!(transport, MeshTransport::Quic);
    }

    #[test]
    fn auto_fails_when_no_transport_is_shared() {
        let error = MeshTransportPreference::Auto
            .select(&[MeshTransport::Quic], &[MeshTransport::WireGuard])
            .unwrap_err();
        assert!(matches!(error, MeshError::TransportUnavailable(_)));
    }

    #[test]
    fn explicit_preferences_do_not_silently_fall_back() {
        let error = MeshTransportPreference::Quic
            .select(&MeshTransport::ALL, &[MeshTransport::WireGuard])
            .unwrap_err();
        assert!(matches!(error, MeshError::TransportUnsupported(_)));
        let error = MeshTransportPreference::WireGuard
            .select(&[MeshTransport::Quic], &MeshTransport::ALL)
            .unwrap_err();
        assert!(matches!(error, MeshError::TransportUnavailable(_)));
        assert_eq!(
            MeshTransportPreference::Quic
                .select(&MeshTransport::ALL, &[MeshTransport::Quic])
                .unwrap(),
            MeshTransport::Quic
        );
    }

    #[test]
    fn guard_never_allows_two_transports_for_one_peer() {
        let guard = MeshTransportGuard::default();
        guard
            .select_and_activate(
                MeshTransportPreference::Auto,
                &MeshTransport::ALL,
                &MeshTransport::ALL,
                "peer-a",
            )
            .unwrap();
        assert_eq!(guard.active("peer-a"), Some(MeshTransport::WireGuard));

        let error = guard.activate("peer-a", MeshTransport::Quic).unwrap_err();
        assert!(matches!(error, MeshError::TransportConflict(_)));

        // Re-activating the same transport is idempotent.
        guard.activate("peer-a", MeshTransport::WireGuard).unwrap();
        assert_eq!(guard.deactivate("peer-a"), Some(MeshTransport::WireGuard));
        guard.activate("peer-a", MeshTransport::Quic).unwrap();
        assert_eq!(guard.active("peer-a"), Some(MeshTransport::Quic));
    }

    #[test]
    fn guard_switch_is_atomic_and_refuses_a_stale_source() {
        let guard = MeshTransportGuard::default();
        guard.activate("peer-a", MeshTransport::WireGuard).unwrap();
        guard
            .switch("peer-a", MeshTransport::WireGuard, MeshTransport::Quic)
            .unwrap();
        assert_eq!(guard.active("peer-a"), Some(MeshTransport::Quic));

        let error = guard
            .switch("peer-a", MeshTransport::WireGuard, MeshTransport::Quic)
            .unwrap_err();
        assert!(matches!(error, MeshError::TransportConflict(_)));
        assert_eq!(guard.active("peer-a"), Some(MeshTransport::Quic));

        let error = guard
            .switch("missing", MeshTransport::WireGuard, MeshTransport::Quic)
            .unwrap_err();
        assert!(matches!(error, MeshError::TransportConflict(_)));
    }

    #[test]
    fn quic_descriptor_requires_a_pinned_fingerprint() {
        let mut descriptor = TunnelDescriptor::quic("127.0.0.1:4433", "00".repeat(32), None, 1200);
        descriptor.validate().unwrap();
        assert_eq!(descriptor.effective_mtu(), 1200);

        descriptor.certificate_fingerprint = None;
        let error = descriptor.validate().unwrap_err();
        assert!(matches!(error, MeshError::TunnelUnauthenticated(_)));
    }

    #[test]
    fn quic_mtu_is_bounded() {
        let descriptor = TunnelDescriptor::quic("127.0.0.1:4433", "ab".repeat(32), None, 1281);
        let error = descriptor.validate().unwrap_err();
        assert!(matches!(error, MeshError::TunnelMtu(_)));
        let descriptor = TunnelDescriptor::quic("127.0.0.1:4433", "ab".repeat(32), None, 0);
        assert_eq!(descriptor.effective_mtu(), DEFAULT_QUIC_TUNNEL_MTU);
        descriptor.validate().unwrap();
    }

    #[tokio::test]
    async fn wireguard_link_uses_the_same_contract_and_rejects_oversized_packets() {
        let (peer, _) = MeshNode::generate("peer", "10.200.2.1", 0);
        let keypair = crate::keys::WgKeypair::generate();
        let socket = std::sync::Arc::new(
            tokio::net::UdpSocket::bind("127.0.0.1:0")
                .await
                .expect("bind loopback"),
        );
        let link = WgMeshLink::new(
            &keypair,
            peer,
            "127.0.0.1:9".parse().expect("peer address"),
            socket,
        )
        .expect("create WireGuard link");
        assert_eq!(link.transport(), MeshTransport::WireGuard);
        assert_eq!(link.mtu(), WG_INNER_MTU);
        assert!(!link.is_established());
        assert_eq!(link.stats().transport, MeshTransport::WireGuard);

        let oversized = vec![0u8; WG_INNER_MTU + 1];
        let error = link.send_packet(&oversized).await.unwrap_err();
        match error {
            MeshError::TunnelPacketTooLarge { size, limit } => {
                assert_eq!(size, WG_INNER_MTU + 1);
                assert_eq!(limit, WG_INNER_MTU);
            }
            other => panic!("expected TunnelPacketTooLarge, got {other:?}"),
        }
    }

    #[test]
    fn fingerprint_forms_parse_to_the_same_bytes() {
        let hex = "ab".repeat(32);
        let expected = parse_certificate_fingerprint(&hex).unwrap();
        assert_eq!(
            parse_certificate_fingerprint(&format!("sha256:{hex}")).unwrap(),
            expected
        );
        assert_eq!(
            parse_certificate_fingerprint(&hex.to_uppercase()).unwrap(),
            expected
        );
        let colonised = expected
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(":");
        assert_eq!(parse_certificate_fingerprint(&colonised).unwrap(), expected);
        assert_eq!(format_certificate_fingerprint(&expected), hex);
        assert!(parse_certificate_fingerprint("deadbeef").is_err());
    }
}
