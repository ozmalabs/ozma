//! IP-over-QUIC mesh tunnel.
//!
//! # Dataplane
//!
//! Each QUIC connection carries complete inner IP packets in RFC 9221
//! DATAGRAM frames. The current frame is intentionally minimal:
//!
//! ```text
//! [version: u8 = 1][IP packet]
//! ```
//!
//! A version byte is the only header because the QUIC datagram boundary
//! already carries the length. This is the documented compact fallback for
//! **MASQUE CONNECT-IP (RFC 9484)**. No vetted CONNECT-IP client crate is
//! currently in the workspace (`wtransport` is WebTransport, not CONNECT-IP),
//! so the fallback is used. A vetted MASQUE/HTTP-3 implementation can replace
//! the framing behind [`crate::transport::MeshLink`] without changing the
//! overlay addresses, routes, DNS or policy.
//!
//! TODO(masque): adopt CONNECT-IP over HTTP/3 where the peer supports it and
//! CONNECT-UDP (RFC 9298) for UDP flows that must not be tunnelled as IP. The
//! `version` byte is reserved to distinguish the compact fallback from a
//! future session frame.
//!
//! # Authentication
//!
//! TLS 1.3 only, with mutual certificate pinning. The client pins the server
//! certificate SHA-256 from the peer's mesh record; the server requires a
//! client certificate whose SHA-256 is in its trusted-peer set. There is no
//! unauthenticated mode. The longer-term mesh CA integration is not present in
//! this repository yet, so fingerprints are the authentication root for this
//! slice; see [`MeshTlsIdentity`].
//!
//! # MTU / PMTU
//!
//! QUIC requires a 1200-byte minimum path MTU. The requested inner MTU is
//! 1280 or lower. At handshake time the link lowers the effective inner MTU to
//! `connection.max_datagram_size() - 1`, so a path with less headroom never
//! black-holes large packets: the sender gets a typed
//! [`crate::error::MeshError::TunnelPacketTooLarge`] instead. The TUN/dataplane
//! MTU should be set from [`crate::transport::MeshLink::mtu`] after the link is
//! established. MSS clamping remains the dataplane's responsibility; inner
//! packets larger than the effective MTU are rejected before they reach QUIC.

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{
    AsyncUdpSocket, Connection, Endpoint, EndpointConfig, IdleTimeout, ServerConfig, TokioRuntime,
    TransportConfig,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};
use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use crate::error::{MeshError, Result};
use crate::node::MeshNode;
use crate::relay::{MeshRelayConfig, TurnRelaySocket, TURN_RELAY_QUIC_MTU};
use crate::transport::{
    format_certificate_fingerprint, parse_certificate_fingerprint, MeshLink, MeshLinkStats,
    MeshTransport, TunnelDescriptor, DEFAULT_MESH_ALPN, MAX_QUIC_TUNNEL_MTU, MIN_QUIC_TUNNEL_MTU,
};

/// Compact tunnel frame version.
pub const QUIC_TUNNEL_VERSION: u8 = 1;
/// Compact tunnel header length (the version byte).
pub const QUIC_TUNNEL_HEADER_LEN: usize = 1;

/// QUIC path MTU used when the connection starts. QUIC's guaranteed minimum
/// is 1200; 1280 matches the IPv6 minimum path MTU and leaves room for the
/// 1-byte tunnel header.
const INITIAL_QUIC_MTU: u16 = 1280;

/// Certificate file written by [`MeshTlsIdentity::load_or_create`].
pub const MESH_QUIC_CERT_FILE: &str = "quic-identity.cert.der";
/// Private-key file written by [`MeshTlsIdentity::load_or_create`].
pub const MESH_QUIC_KEY_FILE: &str = "quic-identity.key.der";

/// Environment variable selecting the mesh QUIC listener port.
pub const MESH_QUIC_PORT_ENV: &str = "OZMA_MESH_QUIC_PORT";
/// Environment variable selecting the address/interface the mesh QUIC
/// listener binds (`IP` or `IP:PORT`).
pub const MESH_BIND_ENV: &str = "OZMA_MESH_BIND";
/// Default mesh QUIC listener port (WireGuard uses 51820).
pub const DEFAULT_MESH_QUIC_PORT: u16 = 51821;

/// A mesh TLS identity (self-signed certificate + PKCS#8 private key).
///
/// Certificates are provisioned outside this crate. Until the mesh CA lands,
/// the SHA-256 of the DER certificate is the pinned peer identity. The private
/// key is redacted from `Debug` and never serialized.
pub struct MeshTlsIdentity {
    certificate: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    fingerprint: [u8; 32],
}

impl Clone for MeshTlsIdentity {
    fn clone(&self) -> Self {
        Self {
            certificate: self.certificate.clone(),
            key: self.key.clone_key(),
            fingerprint: self.fingerprint,
        }
    }
}

impl fmt::Debug for MeshTlsIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeshTlsIdentity")
            .field("certificate_len", &self.certificate.as_ref().len())
            .field("fingerprint", &self.fingerprint_hex())
            .field("key", &"<redacted>")
            .finish()
    }
}

impl MeshTlsIdentity {
    /// Build an identity from DER certificate bytes and a PKCS#8 private key.
    pub fn from_pkcs8(certificate_der: Vec<u8>, private_key_der: Vec<u8>) -> Result<Self> {
        if certificate_der.is_empty() || private_key_der.is_empty() {
            return Err(MeshError::TransportInvalid(
                "mesh TLS certificate and key must not be empty".to_owned(),
            ));
        }
        let certificate = CertificateDer::from(certificate_der);
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(private_key_der));
        Ok(Self {
            fingerprint: fingerprint_bytes(&certificate),
            certificate,
            key,
        })
    }

    /// Generate a self-signed certificate whose CN/SAN is the Ozma node id.
    ///
    /// There is no mesh CA yet: the certificate SHA-256 fingerprint is the
    /// pinned peer identity and the current root of trust. Regenerating an
    /// identity changes the fingerprint and therefore breaks every existing
    /// pin, so provisioned identities must be persisted and reused.
    pub fn generate(node_id: &str) -> Result<Self> {
        let node_id = node_id.trim();
        if node_id.is_empty() || node_id.len() > 255 {
            return Err(MeshError::TransportInvalid(
                "mesh QUIC certificate node id must be 1-255 bytes".to_owned(),
            ));
        }
        let key = rcgen::KeyPair::generate().map_err(|error| {
            MeshError::TransportInvalid(format!("generate mesh QUIC key: {error}"))
        })?;
        let mut params =
            rcgen::CertificateParams::new(vec![node_id.to_owned()]).map_err(|error| {
                MeshError::TransportInvalid(format!("mesh QUIC certificate parameters: {error}"))
            })?;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, node_id);
        params.is_ca = rcgen::IsCa::NoCa;
        let certificate = params.self_signed(&key).map_err(|error| {
            MeshError::TransportInvalid(format!("sign mesh QUIC certificate: {error}"))
        })?;
        Self::from_pkcs8(certificate.der().to_vec(), key.serialize_der())
    }

    /// Load the persistent identity from `directory`, generating it on first
    /// use.
    ///
    /// The certificate and PKCS#8 key are written with `0600` permissions. A
    /// half-present pair is a typed error rather than a silent regeneration:
    /// replacing either half would change the advertised fingerprint.
    pub fn load_or_create(directory: &Path, node_id: &str) -> Result<Self> {
        let certificate_path = directory.join(MESH_QUIC_CERT_FILE);
        let key_path = directory.join(MESH_QUIC_KEY_FILE);
        std::fs::create_dir_all(directory).map_err(|error| {
            MeshError::TransportUnavailable(format!(
                "create mesh QUIC identity directory {}: {error}",
                directory.display()
            ))
        })?;
        restrict_directory(directory)?;

        match (certificate_path.is_file(), key_path.is_file()) {
            (true, true) => {
                restrict_file(&certificate_path)?;
                restrict_file(&key_path)?;
                let certificate = std::fs::read(&certificate_path)?;
                let key = std::fs::read(&key_path)?;
                Self::from_pkcs8(certificate, key)
            }
            (false, false) => {
                let identity = Self::generate(node_id)?;
                write_private_file(&certificate_path, identity.certificate_der())?;
                write_private_file(&key_path, identity.key.secret_der())?;
                Ok(identity)
            }
            _ => Err(MeshError::TransportInvalid(format!(
                "mesh QUIC identity in {} is incomplete; expected both {} and {}",
                directory.display(),
                MESH_QUIC_CERT_FILE,
                MESH_QUIC_KEY_FILE
            ))),
        }
    }

    /// DER certificate bytes.
    pub fn certificate_der(&self) -> &[u8] {
        self.certificate.as_ref()
    }

    /// Lowercase hex SHA-256 of the DER certificate.
    pub fn fingerprint(&self) -> String {
        self.fingerprint_hex()
    }

    /// Raw SHA-256 of the DER certificate.
    pub fn fingerprint_bytes(&self) -> [u8; 32] {
        self.fingerprint
    }

    fn fingerprint_hex(&self) -> String {
        format_certificate_fingerprint(&self.fingerprint)
    }

    fn key(&self) -> PrivateKeyDer<'static> {
        self.key.clone_key()
    }
}

/// A peer the QUIC listener will accept, identified by its certificate pin.
#[derive(Clone, Debug)]
pub struct TrustedMeshPeer {
    /// Mesh identity associated with the certificate.
    pub node: MeshNode,
    /// Lowercase hex SHA-256 advertised in the peer's mesh record.
    pub certificate_fingerprint: String,
    digest: [u8; 32],
}

impl TrustedMeshPeer {
    /// Build a trust entry, validating the fingerprint format.
    pub fn new(node: MeshNode, certificate_fingerprint: impl Into<String>) -> Result<Self> {
        let certificate_fingerprint = certificate_fingerprint.into();
        let digest = parse_certificate_fingerprint(&certificate_fingerprint)?;
        Ok(Self {
            node,
            certificate_fingerprint,
            digest,
        })
    }
}

/// QUIC tunnel configuration.
#[derive(Clone, Debug)]
pub struct QuicTunnelConfig {
    /// ALPN offered/accepted. Defaults to `ozma-mesh/1`.
    pub alpn: String,
    /// Requested inner MTU; lowered to the connection datagram budget.
    pub mtu: u16,
    /// TLS handshake timeout.
    pub handshake_timeout: Duration,
    /// QUIC idle timeout.
    pub idle_timeout: Duration,
    /// Keep-alive interval.
    pub keep_alive_interval: Option<Duration>,
    /// TLS server name sent by the client. Certificate identity is the pinned
    /// fingerprint, not this name.
    pub server_name: String,
}

impl Default for QuicTunnelConfig {
    fn default() -> Self {
        Self {
            alpn: DEFAULT_MESH_ALPN.to_owned(),
            mtu: MAX_QUIC_TUNNEL_MTU,
            handshake_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(30),
            keep_alive_interval: Some(Duration::from_secs(10)),
            server_name: "ozma-mesh".to_owned(),
        }
    }
}

impl QuicTunnelConfig {
    fn validate(&self) -> Result<()> {
        if self.alpn.is_empty() || self.alpn.len() > 255 {
            return Err(MeshError::TransportInvalid(
                "QUIC tunnel ALPN must be 1-255 bytes".to_owned(),
            ));
        }
        if !(MIN_QUIC_TUNNEL_MTU..=MAX_QUIC_TUNNEL_MTU).contains(&self.mtu) {
            return Err(MeshError::TunnelMtu(format!(
                "QUIC inner MTU {} must be in {}..={}",
                self.mtu, MIN_QUIC_TUNNEL_MTU, MAX_QUIC_TUNNEL_MTU
            )));
        }
        if self.server_name.is_empty() {
            return Err(MeshError::TransportInvalid(
                "QUIC tunnel server name must not be empty".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Everything the node needs to run the QUIC mesh listener and connector.
#[derive(Clone, Debug)]
pub struct MeshQuicConfig {
    /// Persistent node identity (self-signed certificate pin).
    pub identity: MeshTlsIdentity,
    /// Listener bind address. Port `0` asks the OS for an ephemeral port.
    pub bind_addr: SocketAddr,
    /// Tunnel parameters shared by the listener and connector.
    pub tunnel: QuicTunnelConfig,
    /// Optional TURN relay. The node advertises a relay candidate only after
    /// the listener allocation succeeds.
    pub relay: Option<MeshRelayConfig>,
}

impl MeshQuicConfig {
    /// Provision from the node state directory and the process environment.
    ///
    /// The identity is persistent; `OZMA_MESH_QUIC_PORT` (default 51821) and
    /// `OZMA_MESH_BIND` select the listener address. `OZMA_MESH_RELAY` plus
    /// `OZMA_MESH_RELAY_USERNAME`/`PASSWORD` select an optional TURN relay; a
    /// controller can replace the returned `relay` with scoped credentials.
    pub fn provision(node_id: &str, state_directory: &Path) -> Result<Self> {
        Ok(Self {
            identity: MeshTlsIdentity::load_or_create(state_directory, node_id)?,
            bind_addr: mesh_quic_bind_addr_from_env()?,
            tunnel: QuicTunnelConfig::default(),
            relay: MeshRelayConfig::from_env()?,
        })
    }
}

/// Resolve the mesh QUIC listener address from `OZMA_MESH_QUIC_PORT` and
/// `OZMA_MESH_BIND`.
///
/// `OZMA_MESH_BIND` may be an interface address (`10.200.1.1`) or a complete
/// `IP:PORT`; a complete socket address wins over the port variable so tests
/// and operators can pin an ephemeral/alternate port explicitly.
pub fn mesh_quic_bind_addr_from_env() -> Result<SocketAddr> {
    let port = match std::env::var(MESH_QUIC_PORT_ENV) {
        Ok(value) => value.trim().parse::<u16>().map_err(|_| {
            MeshError::TransportInvalid(format!(
                "{MESH_QUIC_PORT_ENV} must be a UDP port, got {value:?}"
            ))
        })?,
        Err(std::env::VarError::NotPresent) => DEFAULT_MESH_QUIC_PORT,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(MeshError::TransportInvalid(format!(
                "{MESH_QUIC_PORT_ENV} is not valid UTF-8"
            )))
        }
    };
    let bind = match std::env::var(MESH_BIND_ENV) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(MeshError::TransportInvalid(format!(
                "{MESH_BIND_ENV} is not valid UTF-8"
            )))
        }
    };
    parse_mesh_quic_bind(bind.as_deref(), port)
}

/// Parse an optional `OZMA_MESH_BIND` value into a listener socket address.
pub fn parse_mesh_quic_bind(bind: Option<&str>, port: u16) -> Result<SocketAddr> {
    let Some(bind) = bind.map(str::trim).filter(|bind| !bind.is_empty()) else {
        return Ok(SocketAddr::new(IpAddr::from([0, 0, 0, 0]), port));
    };
    if let Ok(address) = bind.parse::<SocketAddr>() {
        return Ok(address);
    }
    let address = bind.parse::<IpAddr>().map_err(|_| {
        MeshError::TransportInvalid(format!(
            "{MESH_BIND_ENV} must be an IP address or IP:PORT, got {bind:?}"
        ))
    })?;
    Ok(SocketAddr::new(address, port))
}

/// Server side of the QUIC mesh tunnel.
pub struct QuicTunnelListener {
    endpoint: Endpoint,
    config: QuicTunnelConfig,
    trusted: Arc<Mutex<HashMap<[u8; 32], MeshNode>>>,
    closed: AtomicBool,
    relay: Option<Arc<TurnRelaySocket>>,
}

impl fmt::Debug for QuicTunnelListener {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QuicTunnelListener")
            .field("local_addr", &self.local_addr().ok())
            .field("relay_endpoint", &self.relay_endpoint())
            .field("trusted_peers", &self.trusted_peers())
            .finish()
    }
}

impl QuicTunnelListener {
    /// Bind a listener with a fixed trusted set. `trusted_peers` must be
    /// non-empty; there is no unauthenticated listener mode.
    pub fn bind(
        bind_addr: SocketAddr,
        identity: MeshTlsIdentity,
        trusted_peers: Vec<TrustedMeshPeer>,
        config: QuicTunnelConfig,
    ) -> Result<Self> {
        let listener = Self::bind_dynamic(bind_addr, identity, config)?;
        for peer in trusted_peers {
            listener.trust_peer(peer)?;
            }
        if listener.trusted_peers() == 0 {
            return Err(MeshError::TunnelUnauthenticated(
                "QUIC mesh listener requires at least one trusted peer certificate".to_owned(),
                ));
            }
        Ok(listener)
        }

    /// Bind a listener whose trusted peer set starts empty and can be updated
    /// as peers are registered. The TLS client verifier consults the shared
    /// set for every handshake, so a peer added later is accepted without
    /// rebuilding the endpoint.
    pub fn bind_dynamic(
        bind_addr: SocketAddr,
        identity: MeshTlsIdentity,
        config: QuicTunnelConfig,
    ) -> Result<Self> {
        config.validate()?;
        let trusted = Arc::new(Mutex::new(HashMap::new()));
        let server = build_server_config(&identity, Arc::clone(&trusted), &config, false)?;
        let endpoint = Endpoint::server(server, bind_addr).map_err(|error| {
            MeshError::TransportUnavailable(format!("bind QUIC mesh listener {bind_addr}: {error}"))
        })?;
        Ok(Self {
            endpoint,
            config,
            trusted,
            closed: AtomicBool::new(false),
            relay: None,
        })
    }

    /// Bind a listener whose underlay is a TURN allocation.
    ///
    /// The allocation is made immediately. Callers must only advertise
    /// [`QuicTunnelListener::relay_endpoint`] after this returns `Ok`. Before
    /// a peer's QUIC Initial can arrive, authorize its source IP with
    /// [`QuicTunnelListener::authorize_relay_peer`].
    pub async fn bind_relayed_dynamic(
        identity: MeshTlsIdentity,
        config: QuicTunnelConfig,
        relay: &MeshRelayConfig,
    ) -> Result<Self> {
        config.validate()?;
        let socket = TurnRelaySocket::allocate(relay, None).await?;
        let trusted = Arc::new(Mutex::new(HashMap::new()));
        let server = build_server_config(&identity, Arc::clone(&trusted), &config, true)?;
        let endpoint = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(),
            Some(server),
            socket.clone() as Arc<dyn AsyncUdpSocket>,
            Arc::new(TokioRuntime),
        )
        .map_err(|error| {
            MeshError::TransportUnavailable(format!(
                "bind QUIC mesh listener over TURN relay: {error}"
            ))
        })?;
        debug!(
            relay_endpoint = %socket.relay_addr(),
            "bound QUIC mesh listener over a TURN allocation"
        );
        Ok(Self {
            endpoint,
            config,
            trusted,
            closed: AtomicBool::new(false),
            relay: Some(socket),
        })
    }

    /// Relayed listener address, present only when the allocation succeeded.
    pub fn relay_endpoint(&self) -> Option<SocketAddr> {
        self.relay.as_ref().map(|socket| socket.relay_addr())
    }

    /// Allow relayed datagrams from `peer` (TURN permissions are per-IP).
    pub async fn authorize_relay_peer(&self, peer: SocketAddr) -> Result<()> {
        let Some(socket) = &self.relay else {
            return Err(MeshError::TransportUnavailable(
                "QUIC mesh listener is not relayed".to_owned(),
            ));
        };
        socket.authorize_peer(peer).await
    }

    /// Trust one peer certificate. Re-registering the same node/fingerprint is
    /// idempotent; a second certificate for the same node is a typed error.
    pub fn trust_peer(&self, peer: TrustedMeshPeer) -> Result<()> {
        let mut trusted = self
            .trusted
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(existing) = trusted.get(&peer.digest) {
            if existing.id == peer.node.id {
                return Ok(());
            }
            return Err(MeshError::TransportInvalid(format!(
                "QUIC certificate for peer {} is already pinned to peer {}",
                peer.node.id, existing.id
            )));
        }
        if trusted.values().any(|node| node.id == peer.node.id) {
            return Err(MeshError::TransportInvalid(format!(
                "peer {} already has a different trusted QUIC certificate",
                peer.node.id
            )));
        }
        trusted.insert(peer.digest, peer.node);
        Ok(())
    }

    /// Stop trusting a peer certificate (for example when the peer is
    /// removed). Returns the removed identity, if any.
    pub fn untrust_peer(&self, node_id: &str) -> Option<MeshNode> {
        let mut trusted = self
            .trusted
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let digest = trusted
            .iter()
            .find(|(_, node)| node.id == node_id)
            .map(|(digest, _)| *digest)?;
        trusted.remove(&digest)
    }

    /// Number of currently trusted peer certificates.
    pub fn trusted_peers(&self) -> usize {
        self.trusted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }

    /// Bound UDP address (useful when binding port 0).
    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.endpoint.local_addr().map_err(MeshError::Io)
    }

    /// Close the endpoint, ending any outstanding [`QuicTunnelListener::accept`]
    /// call with a typed transport-unavailable error.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.endpoint.close(0u32.into(), b"mesh listener closed");
    }

    /// Whether [`QuicTunnelListener::close`] was called.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Accept one authenticated peer and return an established link.
    pub async fn accept(&self) -> Result<QuicMeshLink> {
        if self.is_closed() {
            return Err(MeshError::TransportUnavailable(
                "QUIC mesh listener is closed".to_owned(),
            ));
        }
        let endpoint = self.endpoint.clone();
        let handshake_timeout = self.config.handshake_timeout;
        let connection = tokio::time::timeout(handshake_timeout, async {
            let incoming = endpoint.accept().await.ok_or_else(|| {
                MeshError::TransportUnavailable("QUIC mesh listener is closed".to_owned())
            })?;
            incoming.await.map_err(|error| {
                MeshError::TunnelUnauthenticated(format!(
                    "QUIC mesh handshake rejected by TLS: {error}"
                ))
            })
        })
        .await
        .map_err(|_| {
            MeshError::TransportUnavailable(format!(
                "timed out accepting a QUIC mesh handshake after {} ms",
                handshake_timeout.as_millis()
            ))
        })??;

        let certificates = connection
            .peer_identity()
            .and_then(|identity| identity.downcast::<Vec<CertificateDer<'static>>>().ok())
            .ok_or_else(|| {
                MeshError::TunnelUnauthenticated(
                    "QUIC mesh peer did not present a certificate".to_owned(),
                )
            })?;
        let certificate = certificates.first().ok_or_else(|| {
            MeshError::TunnelUnauthenticated(
                "QUIC mesh peer presented an empty certificate chain".to_owned(),
            )
        })?;
        let fingerprint = fingerprint_bytes(certificate);
        let peer = self
            .trusted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&fingerprint)
            .cloned()
            .ok_or_else(|| {
            MeshError::TunnelUnauthenticated(
                "QUIC mesh peer certificate is not in the trusted set".to_owned(),
            )
        })?;

        let mtu = effective_mtu(&connection, self.config.mtu)?;
        debug!(
            peer_id = %peer.id,
            remote = %connection.remote_address(),
            mtu,
            "accepted QUIC mesh tunnel"
        );
        Ok(QuicMeshLink::new(
            connection,
            peer,
            mtu,
            Some(self.endpoint.clone()),
        ))
    }
}

/// Client side of the QUIC mesh tunnel.
pub struct QuicTunnelConnector {
    identity: MeshTlsIdentity,
    config: QuicTunnelConfig,
}

impl fmt::Debug for QuicTunnelConnector {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QuicTunnelConnector")
            .field("identity", &self.identity)
            .field("config", &self.config)
            .finish()
    }
}

impl QuicTunnelConnector {
    /// Create a connector with the local mesh identity.
    pub fn new(identity: MeshTlsIdentity, config: QuicTunnelConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self { identity, config })
    }

    /// Connect to one peer described by a pinned QUIC tunnel descriptor.
    pub async fn connect(
        &self,
        peer: MeshNode,
        descriptor: &TunnelDescriptor,
    ) -> Result<QuicMeshLink> {
        descriptor.validate()?;
        if descriptor.transport != MeshTransport::Quic {
            return Err(MeshError::TransportUnsupported(format!(
                "descriptor transport is {}, not quic",
                descriptor.transport
            )));
        }
        let remote: SocketAddr = descriptor.endpoint.parse().map_err(|error| {
            MeshError::TransportInvalid(format!(
                "QUIC tunnel endpoint {:?} must be IP:PORT: {error}",
                descriptor.endpoint
            ))
        })?;
        let fingerprint = parse_certificate_fingerprint(
            descriptor
                .certificate_fingerprint
                .as_deref()
                .ok_or_else(|| {
                    MeshError::TunnelUnauthenticated(
                        "QUIC tunnel descriptor has no certificate fingerprint".to_owned(),
                    )
                })?,
        )?;
        let alpn = descriptor
            .alpn
            .clone()
            .unwrap_or_else(|| self.config.alpn.clone());
        if alpn.is_empty() || alpn.len() > 255 {
            return Err(MeshError::TransportInvalid(
                "QUIC tunnel ALPN must be 1-255 bytes".to_owned(),
            ));
        }

        let client_config =
            build_client_config(&self.identity, fingerprint, &alpn, &self.config, false)?;
        let bind_addr = if remote.is_ipv6() {
            SocketAddr::from(([0u16; 8], 0))
        } else {
            SocketAddr::from(([0u8; 4], 0))
        };
        let mut endpoint = Endpoint::client(bind_addr).map_err(|error| {
            MeshError::TransportUnavailable(format!(
                "create QUIC mesh client endpoint on {bind_addr}: {error}"
            ))
        })?;
        endpoint.set_default_client_config(client_config);

        let connecting = endpoint
            .connect(remote, &self.config.server_name)
            .map_err(|error| {
                MeshError::TransportUnavailable(format!(
                    "start QUIC mesh connect to {remote}: {error}"
                ))
            })?;
        let connection = tokio::time::timeout(self.config.handshake_timeout, connecting)
            .await
            .map_err(|_| {
                MeshError::TransportUnavailable(format!(
                    "timed out QUIC mesh handshake with {remote} after {} ms",
                    self.config.handshake_timeout.as_millis()
                ))
            })?
            .map_err(|error| {
                MeshError::TunnelUnauthenticated(format!(
                    "QUIC mesh handshake with {remote} rejected: {error}"
                ))
            })?;

        let requested_mtu = descriptor.effective_mtu().min(self.config.mtu);
        let mtu = effective_mtu(&connection, requested_mtu)?;
        debug!(
            peer_id = %peer.id,
            %remote,
            mtu,
            "connected QUIC mesh tunnel"
        );
        Ok(QuicMeshLink::new(connection, peer, mtu, Some(endpoint)))
    }

    /// Connect through a TURN allocation to `descriptor.endpoint`.
    ///
    /// The allocation's relayed address is the QUIC local address, the peer is
    /// channel-bound, and the peer certificate pin is enforced exactly as on a
    /// direct path. There is no WireGuard fallback.
    pub async fn connect_via_relay(
        &self,
        peer: MeshNode,
        descriptor: &TunnelDescriptor,
        relay: &MeshRelayConfig,
    ) -> Result<QuicMeshLink> {
        descriptor.validate()?;
        if descriptor.transport != MeshTransport::Quic {
            return Err(MeshError::TransportUnsupported(format!(
                "descriptor transport is {}, not quic",
                descriptor.transport
            )));
        }
        let remote: SocketAddr = descriptor.endpoint.parse().map_err(|error| {
            MeshError::TransportInvalid(format!(
                "QUIC tunnel endpoint {:?} must be IP:PORT: {error}",
                descriptor.endpoint
            ))
        })?;
        let fingerprint = parse_certificate_fingerprint(
            descriptor
                .certificate_fingerprint
                .as_deref()
                .ok_or_else(|| {
                    MeshError::TunnelUnauthenticated(
                        "QUIC tunnel descriptor has no certificate fingerprint".to_owned(),
                    )
                })?,
        )?;
        let alpn = descriptor
            .alpn
            .clone()
            .unwrap_or_else(|| self.config.alpn.clone());
        if alpn.is_empty() || alpn.len() > 255 {
            return Err(MeshError::TransportInvalid(
                "QUIC tunnel ALPN must be 1-255 bytes".to_owned(),
            ));
        }

        let client_config =
            build_client_config(&self.identity, fingerprint, &alpn, &self.config, true)?;
        let socket = TurnRelaySocket::allocate(relay, Some(remote)).await?;
        let relay_addr = socket.relay_addr();
        let mut endpoint = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(),
            None,
            socket as Arc<dyn AsyncUdpSocket>,
            Arc::new(TokioRuntime),
        )
        .map_err(|error| {
            MeshError::TransportUnavailable(format!(
                "create QUIC mesh client endpoint over TURN relay: {error}"
            ))
        })?;
        endpoint.set_default_client_config(client_config);

        let connecting = endpoint
            .connect(remote, &self.config.server_name)
            .map_err(|error| {
                MeshError::TransportUnavailable(format!(
                    "start relayed QUIC mesh connect to {remote}: {error}"
                ))
            })?;
        let connection = tokio::time::timeout(self.config.handshake_timeout, connecting)
            .await
            .map_err(|_| {
                MeshError::TransportUnavailable(format!(
                    "timed out relayed QUIC mesh handshake with {remote} after {} ms",
                    self.config.handshake_timeout.as_millis()
                ))
            })?
            .map_err(|error| {
                MeshError::TunnelUnauthenticated(format!(
                    "relayed QUIC mesh handshake with {remote} rejected: {error}"
                ))
            })?;

        let requested_mtu = descriptor
            .effective_mtu()
            .min(self.config.mtu)
            .min(TURN_RELAY_QUIC_MTU);
        let mtu = effective_mtu(&connection, requested_mtu)?;
        debug!(
            peer_id = %peer.id,
            %remote,
            %relay_addr,
            mtu,
            "connected relayed QUIC mesh tunnel"
        );
        Ok(QuicMeshLink::new(connection, peer, mtu, Some(endpoint)))
    }
}

/// An established QUIC mesh link.
pub struct QuicMeshLink {
    connection: Connection,
    peer: MeshNode,
    mtu: u16,
    tx_bytes: AtomicU64,
    rx_bytes: AtomicU64,
    tx_packets: AtomicU64,
    rx_packets: AtomicU64,
    closed: AtomicBool,
    /// Keeps the client/listener endpoint driver alive for the connection.
    _endpoint: Option<Endpoint>,
}

impl fmt::Debug for QuicMeshLink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QuicMeshLink")
            .field("peer_id", &self.peer.id)
            .field("remote", &self.connection.remote_address())
            .field("mtu", &self.mtu)
            .field("closed", &self.closed.load(Ordering::Relaxed))
            .finish()
    }
}

impl QuicMeshLink {
    fn new(connection: Connection, peer: MeshNode, mtu: u16, endpoint: Option<Endpoint>) -> Self {
        Self {
            connection,
            peer,
            mtu,
            tx_bytes: AtomicU64::new(0),
            rx_bytes: AtomicU64::new(0),
            tx_packets: AtomicU64::new(0),
            rx_packets: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            _endpoint: endpoint,
        }
    }

    /// Effective inner MTU negotiated for this connection.
    pub fn negotiated_mtu(&self) -> usize {
        usize::from(self.mtu)
    }

    fn usable(&self) -> bool {
        !self.closed.load(Ordering::Relaxed) && self.connection.close_reason().is_none()
    }

    fn encode(packet: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(QUIC_TUNNEL_HEADER_LEN + packet.len());
        frame.push(QUIC_TUNNEL_VERSION);
        frame.extend_from_slice(packet);
        frame
    }

    fn decode(frame: &[u8], limit: usize) -> Result<Vec<u8>> {
        if frame.len() < QUIC_TUNNEL_HEADER_LEN + 1 {
            return Err(MeshError::TunnelError(
                "QUIC mesh datagram is too short for the tunnel header".to_owned(),
            ));
        }
        let version = frame[0];
        if version != QUIC_TUNNEL_VERSION {
            return Err(MeshError::TunnelError(format!(
                "unsupported QUIC mesh tunnel datagram version {version}"
            )));
        }
        let packet = &frame[QUIC_TUNNEL_HEADER_LEN..];
        if packet.len() > limit {
            return Err(MeshError::TunnelPacketTooLarge {
                size: packet.len(),
                limit,
            });
        }
        let version = packet[0] >> 4;
        if version != 4 && version != 6 {
            return Err(MeshError::TunnelError(format!(
                "QUIC mesh datagram carries IP version {version}, expected 4 or 6"
            )));
        }
        Ok(packet.to_vec())
    }
}

#[async_trait]
impl MeshLink for QuicMeshLink {
    fn transport(&self) -> MeshTransport {
        MeshTransport::Quic
    }

    fn peer(&self) -> &MeshNode {
        &self.peer
    }

    fn mtu(&self) -> usize {
        usize::from(self.mtu)
    }

    fn is_established(&self) -> bool {
        self.usable()
    }

    async fn establish(&self) -> Result<()> {
        if !self.usable() {
            return Err(MeshError::TransportUnavailable(
                "QUIC mesh link is closed".to_owned(),
            ));
        }
        Ok(())
    }

    async fn close(&self) -> Result<()> {
        if self.closed.swap(true, Ordering::Relaxed) {
            return Ok(());
        }
        self.connection.close(0u32.into(), b"mesh tunnel closed");
        Ok(())
    }

    async fn send_packet(&self, packet: &[u8]) -> Result<usize> {
        if !self.usable() {
            return Err(MeshError::TransportUnavailable(
                "QUIC mesh link is closed".to_owned(),
            ));
        }
        if packet.len() > self.mtu() {
            return Err(MeshError::TunnelPacketTooLarge {
                size: packet.len(),
                limit: self.mtu(),
            });
        }
        let ip_version = packet.first().map(|byte| byte >> 4).unwrap_or(0);
        if ip_version != 4 && ip_version != 6 {
            return Err(MeshError::TunnelError(format!(
                "cannot send IP version {ip_version} over the QUIC mesh tunnel"
            )));
        }

        let max_datagram = self.connection.max_datagram_size().ok_or_else(|| {
            MeshError::TransportUnavailable(
                "QUIC mesh peer does not accept DATAGRAM frames".to_owned(),
            )
        })?;
        let needed = QUIC_TUNNEL_HEADER_LEN + packet.len();
        if needed > max_datagram {
            return Err(MeshError::TunnelPacketTooLarge {
                size: packet.len(),
                limit: max_datagram.saturating_sub(QUIC_TUNNEL_HEADER_LEN),
            });
        }

        self.connection
            .send_datagram(bytes::Bytes::from(Self::encode(packet)))
            .map_err(|error| match error {
                quinn::SendDatagramError::TooLarge => MeshError::TunnelPacketTooLarge {
                    size: packet.len(),
                    limit: max_datagram.saturating_sub(QUIC_TUNNEL_HEADER_LEN),
                },
                quinn::SendDatagramError::UnsupportedByPeer
                | quinn::SendDatagramError::Disabled => MeshError::TransportUnavailable(
                    "QUIC mesh datagrams are not enabled".to_owned(),
                ),
                quinn::SendDatagramError::ConnectionLost(error) => {
                    MeshError::TunnelError(format!("QUIC mesh send failed: {error}"))
                }
            })?;
        self.tx_bytes
            .fetch_add(packet.len() as u64, Ordering::Relaxed);
        self.tx_packets.fetch_add(1, Ordering::Relaxed);
        Ok(packet.len())
    }

    async fn recv_packet(&self) -> Result<Vec<u8>> {
        if !self.usable() {
            return Err(MeshError::TransportUnavailable(
                "QUIC mesh link is closed".to_owned(),
            ));
        }
        let frame = self.connection.read_datagram().await.map_err(|error| {
            MeshError::TunnelError(format!("QUIC mesh receive failed: {error}"))
        })?;
        let packet = Self::decode(&frame, self.mtu())?;
        self.rx_bytes
            .fetch_add(packet.len() as u64, Ordering::Relaxed);
        self.rx_packets.fetch_add(1, Ordering::Relaxed);
        Ok(packet)
    }

    fn stats(&self) -> MeshLinkStats {
        let stats = self.connection.stats();
        let path = stats.path;
        let loss = if path.sent_packets > 0 {
            (path.lost_packets as f32 / path.sent_packets as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        MeshLinkStats {
            transport: MeshTransport::Quic,
            established: self.usable(),
            mtu: self.mtu,
            tx_bytes: self.tx_bytes.load(Ordering::Relaxed),
            rx_bytes: self.rx_bytes.load(Ordering::Relaxed),
            tx_packets: self.tx_packets.load(Ordering::Relaxed),
            rx_packets: self.rx_packets.load(Ordering::Relaxed),
            rtt_ms: u32::try_from(path.rtt.as_millis()).ok(),
            loss,
        }
    }
}

fn fingerprint_bytes(certificate: &CertificateDer<'_>) -> [u8; 32] {
    let digest = Sha256::digest(certificate.as_ref());
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&digest);
    bytes
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;

    let temporary = path.with_file_name(format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("mesh-quic-identity")
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary).map_err(|error| {
        MeshError::TransportUnavailable(format!(
            "create mesh QUIC identity file {}: {error}",
            temporary.display()
        ))
    })?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary, path)?;
    restrict_file(path)
}

fn restrict_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn restrict_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn effective_mtu(connection: &Connection, requested: u16) -> Result<u16> {
    let max_datagram = connection.max_datagram_size().ok_or_else(|| {
        MeshError::TransportUnavailable("QUIC mesh peer does not accept DATAGRAM frames".to_owned())
    })?;
    let available = max_datagram.saturating_sub(QUIC_TUNNEL_HEADER_LEN);
    let mtu = requested.min(u16::try_from(available).unwrap_or(requested));
    if mtu < MIN_QUIC_TUNNEL_MTU {
        return Err(MeshError::TunnelMtu(format!(
            "QUIC path supports only {available} inner bytes; minimum is {MIN_QUIC_TUNNEL_MTU}"
        )));
    }
    if mtu < requested {
        debug!(
            requested,
            effective = mtu,
            max_datagram,
            "lowered QUIC mesh inner MTU to the path datagram budget"
        );
    }
    Ok(mtu)
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn build_server_config(
    identity: &MeshTlsIdentity,
    trusted: Arc<Mutex<HashMap<[u8; 32], MeshNode>>>,
    config: &QuicTunnelConfig,
    relayed: bool,
) -> Result<ServerConfig> {
    let provider = provider();
    let verifier = Arc::new(PinnedClientVerifier {
        trusted,
        provider: Arc::clone(&provider),
    });
    let mut crypto = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| MeshError::TransportInvalid(format!("TLS 1.3 setup failed: {error}")))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.certificate.clone()], identity.key())
        .map_err(|error| {
            MeshError::TransportInvalid(format!("invalid QUIC mesh server certificate: {error}"))
        })?;
    crypto.alpn_protocols = vec![config.alpn.as_bytes().to_vec()];
    let crypto = QuicServerConfig::try_from(crypto).map_err(|error| {
        MeshError::TransportInvalid(format!("invalid QUIC mesh TLS config: {error}"))
    })?;
    let mut server = ServerConfig::with_crypto(Arc::new(crypto));
    server.transport_config(Arc::new(transport_config(config, relayed)?));
    Ok(server)
}

fn build_client_config(
    identity: &MeshTlsIdentity,
    server_fingerprint: [u8; 32],
    alpn: &str,
    config: &QuicTunnelConfig,
    relayed: bool,
) -> Result<quinn::ClientConfig> {
    let provider = provider();
    let verifier = Arc::new(PinnedServerVerifier {
        expected: server_fingerprint,
        provider: Arc::clone(&provider),
    });
    let mut crypto = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| MeshError::TransportInvalid(format!("TLS 1.3 setup failed: {error}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![identity.certificate.clone()], identity.key())
        .map_err(|error| {
            MeshError::TransportInvalid(format!("invalid QUIC mesh client certificate: {error}"))
        })?;
    crypto.alpn_protocols = vec![alpn.as_bytes().to_vec()];
    let crypto = QuicClientConfig::try_from(crypto).map_err(|error| {
        MeshError::TransportInvalid(format!("invalid QUIC mesh TLS config: {error}"))
    })?;
    let mut client = quinn::ClientConfig::new(Arc::new(crypto));
    client.transport_config(Arc::new(transport_config(config, relayed)?));
    Ok(client)
}

fn transport_config(config: &QuicTunnelConfig, relayed: bool) -> Result<TransportConfig> {
    let mut transport = TransportConfig::default();
    let idle = IdleTimeout::try_from(config.idle_timeout).map_err(|_| {
        MeshError::TransportInvalid("QUIC mesh idle timeout is too large".to_owned())
    })?;
    transport.max_idle_timeout(Some(idle));
    transport.keep_alive_interval(config.keep_alive_interval);
    if relayed {
        // TURN ChannelData adds four bytes and the relay-to-peer path may be
        // smaller than the direct path; stay at the QUIC minimum and do not
        // probe upward through the relay.
        transport.initial_mtu(TURN_RELAY_QUIC_MTU);
        transport.min_mtu(TURN_RELAY_QUIC_MTU);
        transport.mtu_discovery_config(None);
    } else {
        transport.initial_mtu(INITIAL_QUIC_MTU);
        transport.min_mtu(1200);
    }
    transport.datagram_receive_buffer_size(Some(1024 * 1024));
    transport.datagram_send_buffer_size(1024 * 1024);
    Ok(transport)
}

/// Verify the pinned server certificate and the TLS 1.3 handshake signature.
///
/// The fingerprint is the identity; the DNS `server_name` is deliberately not
/// matched here (mesh peers are not DNS-named and the record carries the pin).
/// CA-chain, name and certificate-time checks are replaced by the pin; the
/// handshake signature is still verified with the provider's standard
/// algorithms, so this is pinning policy, not custom cryptography.
#[derive(Debug)]
struct PinnedServerVerifier {
    expected: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if fingerprint_bytes(end_entity) != self.expected {
            warn!("QUIC mesh server certificate fingerprint does not match the pin");
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Verify the client certificate pin. Client authentication is mandatory.
#[derive(Debug)]
struct PinnedClientVerifier {
    trusted: Arc<Mutex<HashMap<[u8; 32], MeshNode>>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ClientCertVerifier for PinnedClientVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        // Pinning has no CA subject hints; an empty list tells clients to send
        // their configured certificate.
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        if !self
            .trusted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(&fingerprint_bytes(end_entity))
        {
            warn!("QUIC mesh client certificate is not in the trusted set");
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
