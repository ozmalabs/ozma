// SPDX-License-Identifier: AGPL-3.0-only
//! Native QUIC adapter.
//!
//! One QUIC connection carries a session:
//! - a reliable, ordered bidirectional stream for `control`, `input`,
//!   `telemetry`, and `bulk` channels;
//! - RFC 9221 unreliable datagrams for `video`, `audio`, and `mic` channels.
//!
//! Stream frames are `[channel: u8][length: u32 BE][payload]`. Datagrams are
//! `[channel: u8][payload]`; the channel must be marked unreliable by the
//! negotiated [`ChannelMap`]. TLS 1.3 with ALPN `ozma/1` is mandatory.
//!
//! This is an adapter, not a WebTransport server: it uses raw QUIC through a
//! pluggable backend (`quinn` by default, or Linux kernel QUIC behind
//! `kernel-quic`), so a browser gateway (h3/WebTransport) can be layered on
//! later without changing the channel contract.

use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use ozma_crypto::tls::hybrid_v1_provider as session_tls_provider;
use ozma_protocol::{codes, ApiError, ChannelKind, Result, TransportMode};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{IdleTimeout, ServerConfig, TransportConfig};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::channel::{ChannelId, ChannelMap};
use crate::error::{channel_unknown, payload_too_large, protocol_error, transport_unavailable};
use crate::event::{CloseReason, TransportEvent};
use crate::metrics::{Metrics, TransportMetrics};
use crate::transport::SessionTransport;
#[cfg(feature = "turn")]
use ozma_turn::{RelaySocketConfig, TurnRelayConfig, TurnRelaySocket, TURN_RELAY_QUIC_MTU};

pub mod backend;
#[cfg(all(feature = "kernel-quic", target_os = "linux"))]
#[allow(unsafe_code)]
pub(crate) mod kernel;
#[cfg(all(feature = "kernel-quic", not(target_os = "linux")))]
pub use backend::KernelQuicBackend;
pub use backend::{
    backend_status, kernel_backend_ready, select_backend, select_backend_with,
    select_connect_backend_with, selected_backend, BackendSelection, KernelQuicProbe,
    KernelQuicProbeResult, QuicBackend, QuicBackendError, QuicBackendKind, QuicBackendStatus,
    QuicConnection, QuicConnectionError, QuicListener, QuicReadError, QuicRecvStream,
    QuicSendDatagramError, QuicSendStream, UserspaceQuicBackend, KERNEL_QUIC_IPPROTO,
    QUIC_BACKEND_ENV,
};
#[cfg(feature = "turn")]
use backend::{bind_over_socket, connect_over_socket};
#[cfg(all(feature = "kernel-quic", target_os = "linux"))]
pub use kernel::KernelQuicBackend;

/// ALPN for native Ozma QUIC sessions.
pub const ALPN: &str = "ozma/1";

/// Maximum reliable-stream frame accepted from a peer. Larger frames are a
/// protocol error so a malicious peer cannot make us allocate unbounded memory.
const MAX_FRAME_LEN: usize = 8 * 1024 * 1024;

/// QUIC configuration shared by server and client.
#[derive(Clone, Debug)]
pub struct QuicConfig {
    /// ALPN protocols to offer/accept. Defaults to [`ALPN`].
    pub alpn: Vec<Vec<u8>>,
    /// DNS names placed in the generated self-signed certificate.
    pub certificate_names: Vec<String>,
    /// Timeout for the handshake and for opening the control stream.
    pub handshake_timeout: Duration,
    /// QUIC idle timeout.
    pub idle_timeout: Duration,
    /// Optional keep-alive interval.
    pub keep_alive_interval: Option<Duration>,
    /// Bounded receive queue between the reader tasks and `recv`.
    pub event_queue: usize,
}

impl Default for QuicConfig {
    fn default() -> Self {
        Self {
            alpn: vec![ALPN.as_bytes().to_vec()],
            certificate_names: vec!["localhost".to_string()],
            handshake_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(30),
            keep_alive_interval: None,
            event_queue: 64,
        }
    }
}

impl QuicConfig {
    /// A configuration using a specific ALPN.
    pub fn with_alpn(mut self, alpn: impl Into<Vec<u8>>) -> Self {
        self.alpn = vec![alpn.into()];
        self
    }

    /// Set the handshake timeout.
    pub fn with_handshake_timeout(mut self, duration: Duration) -> Self {
        self.handshake_timeout = duration;
        self
    }

    /// Set the idle timeout.
    pub fn with_idle_timeout(mut self, duration: Duration) -> Self {
        self.idle_timeout = duration;
        self
    }
}

/// A generated self-signed certificate and key, for tests and local bring-up.
pub struct SelfSignedCertificate {
    certificate: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

impl Clone for SelfSignedCertificate {
    fn clone(&self) -> Self {
        Self {
            certificate: self.certificate.clone(),
            key: self.key.clone_key(),
        }
    }
}

impl fmt::Debug for SelfSignedCertificate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SelfSignedCertificate")
            .field("certificate_len", &self.certificate.as_ref().len())
            .field("key", &"<redacted>")
            .finish()
    }
}

impl SelfSignedCertificate {
    /// Generate a certificate for the supplied DNS names (default:
    /// `localhost`).
    pub fn generate(server_names: &[String]) -> Result<Self> {
        let names = if server_names.is_empty() {
            vec!["localhost".to_string()]
        } else {
            server_names.to_vec()
        };
        let generated = rcgen::generate_simple_self_signed(names).map_err(|error| {
            ApiError::internal(format!("failed to generate QUIC test certificate: {error}"))
        })?;
        Ok(Self {
            certificate: generated.cert.der().clone(),
            key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(generated.key_pair.serialize_der())),
        })
    }

    /// The DER-encoded certificate, suitable for a client trust store or a
    /// fingerprint pin.
    pub fn certificate_der(&self) -> &[u8] {
        self.certificate.as_ref()
    }

    fn key(&self) -> PrivateKeyDer<'static> {
        self.key.clone_key()
    }
}

enum Role {
    Server,
    Client,
}

struct QuicInner {
    conn: Arc<dyn QuicConnection>,
    send: Mutex<Box<dyn QuicSendStream>>,
    closed: AtomicBool,
    metrics: Arc<Metrics>,
}

/// A live QUIC session transport.
///
/// Use [`QuicServer::accept`] on the node side or [`QuicClient::connect`] on the
/// client side. The transport implements [`SessionTransport`], so callers do
/// not need to know whether bytes came from a stream or a datagram.
pub struct QuicTransport {
    inner: Arc<QuicInner>,
    rx: mpsc::Receiver<TransportEvent>,
    map: ChannelMap,
    endpoint: Option<Arc<dyn QuicListener>>,
    owns_endpoint: bool,
    recv_closed: Option<CloseReason>,
    control_reader: JoinHandle<()>,
    datagram_reader: JoinHandle<()>,
}

impl fmt::Debug for QuicTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicTransport")
            .field("remote_address", &self.inner.conn.remote_address())
            .field("channels", &self.map.len())
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl QuicTransport {
    /// The connected peer address.
    pub fn remote_address(&self) -> SocketAddr {
        self.inner.conn.remote_address()
    }

    /// Transfer one bounded resource over a dedicated stream so a stalled
    /// resource does not block the reliable control stream.
    pub async fn send_resource(&self, payload: Bytes) -> Result<()> {
        self.map.check_payload(ChannelId::BULK, payload.len())?;
        let mut stream = self
            .inner
            .conn
            .open_uni()
            .await
            .map_err(resource_stream_error)?;
        stream
            .write_all(&payload)
            .await
            .map_err(resource_stream_error)?;
        stream.finish().map_err(resource_stream_error)?;
        self.inner.metrics.record_sent(payload.len(), false);
        Ok(())
    }

    /// Receive one resource. Call this only after negotiating the scene
    /// profile. Callers can receive resources and control messages concurrently.
    pub async fn recv_resource(&self) -> Result<Bytes> {
        let limit = self.map.require(ChannelId::BULK)?.max_payload as usize;
        read_resource(&self.inner, limit).await
    }

    /// Start a bounded resource reader after negotiating the scene profile.
    /// The task owns each stream through completion, independently of polls
    /// of the control and media event queue.
    pub fn resource_reader(&self) -> Result<mpsc::Receiver<Result<Bytes>>> {
        let limit = self.map.require(ChannelId::BULK)?.max_payload as usize;
        let inner = self.inner.clone();
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tx.closed() => break,
                    payload = read_resource(&inner, limit) => {
                        let failed = payload.is_err();
                        if tx.send(payload).await.is_err() || failed {
                            break;
                        }
                    }
                }
            }
        });
        Ok(rx)
    }

    /// A cloneable, send-only handle to this connection.
    ///
    /// Capture producers and other background tasks use this instead of
    /// borrowing the [`SessionTransport`], so they can send media concurrently
    /// with the session loop without holding `&mut self` for `recv`.
    pub fn sender(&self) -> QuicSender {
        QuicSender {
            inner: Arc::clone(&self.inner),
            map: self.map.clone(),
        }
    }

    async fn start(
        conn: Box<dyn QuicConnection>,
        map: ChannelMap,
        config: &QuicConfig,
        endpoint: Option<Arc<dyn QuicListener>>,
        owns_endpoint: bool,
        role: Role,
    ) -> Result<Self> {
        let conn: Arc<dyn QuicConnection> = Arc::from(conn);
        let opened = match role {
            Role::Server => timeout(config.handshake_timeout, conn.accept_bi()).await,
            Role::Client => timeout(config.handshake_timeout, conn.open_bi()).await,
        };
        let (send, recv) = match opened {
            Ok(Ok(streams)) => streams,
            Ok(Err(error)) => {
                let api = transport_unavailable(format!("QUIC control stream failed: {error}"));
                conn.close(1, b"control stream failed");
                return Err(api);
            }
            Err(_) => {
                conn.close(1, b"control stream timeout");
                return Err(timeout_error(
                    "opening the QUIC control stream",
                    config.handshake_timeout,
                ));
            }
        };

        let metrics = Arc::new(Metrics::default());
        let closed_once = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel(config.event_queue.max(1));

        let control_reader = tokio::spawn(read_control_stream(
            recv,
            tx.clone(),
            map.clone(),
            metrics.clone(),
            closed_once.clone(),
        ));
        let datagram_reader = tokio::spawn(read_datagrams(
            conn.clone(),
            tx,
            map.clone(),
            metrics.clone(),
            closed_once,
        ));

        Ok(Self {
            inner: Arc::new(QuicInner {
                conn,
                send: Mutex::new(send),
                closed: AtomicBool::new(false),
                metrics,
            }),
            rx,
            map,
            endpoint,
            owns_endpoint,
            recv_closed: None,
            control_reader,
            datagram_reader,
        })
    }
}

#[async_trait]
impl SessionTransport for QuicTransport {
    fn mode(&self) -> TransportMode {
        TransportMode::Quic
    }

    fn channel_map(&self) -> &ChannelMap {
        &self.map
    }

    async fn send(&self, channel: ChannelId, payload: Bytes) -> Result<()> {
        send_payload(&self.inner, &self.map, channel, payload).await
    }

    async fn recv(&mut self) -> TransportEvent {
        if let Some(reason) = self.recv_closed {
            return TransportEvent::Closed { reason };
        }
        match self.rx.recv().await {
            Some(event) => {
                if let TransportEvent::Closed { reason } = event {
                    self.recv_closed = Some(reason);
                    self.inner.metrics.mark_closed();
                }
                event
            }
            None => {
                let reason = CloseReason::TransportError;
                self.recv_closed = Some(reason);
                self.inner.metrics.mark_closed();
                TransportEvent::Closed { reason }
            }
        }
    }

    async fn send_resource(&self, payload: Bytes) -> Result<()> {
        QuicTransport::send_resource(self, payload).await
    }

    async fn close_with_reason(&self, reason: CloseReason) -> Result<()> {
        if self.inner.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        self.inner.metrics.mark_closed();
        self.inner.conn.close(0, reason.as_str().as_bytes());
        if self.owns_endpoint {
            self.inner.conn.close_endpoint(0, b"session closed");
            if let Some(endpoint) = &self.endpoint {
                endpoint.close(0, b"session closed");
            }
        }
        Ok(())
    }

    fn metrics(&self) -> TransportMetrics {
        let mut snapshot = self.inner.metrics.snapshot(TransportMode::Quic);
        snapshot.closed |= self.recv_closed.is_some();
        snapshot
    }
}

impl Drop for QuicTransport {
    fn drop(&mut self) {
        self.control_reader.abort();
        self.datagram_reader.abort();
        if !self.inner.closed.swap(true, Ordering::SeqCst) {
            self.inner.metrics.mark_closed();
            self.inner.conn.close(0, b"transport dropped");
        }
    }
}

/// A cloneable, send-only handle to a live QUIC session.
///
/// Every clone shares the same connection, reliable-stream writer, and metrics.
/// Reliable frames are written while holding the shared send mutex, so two
/// senders can never interleave bytes from different frames. Unreliable
/// channels go out as one datagram per payload.
#[derive(Clone)]
pub struct QuicSender {
    inner: Arc<QuicInner>,
    map: ChannelMap,
}

impl fmt::Debug for QuicSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicSender")
            .field("remote_address", &self.inner.conn.remote_address())
            .field("channels", &self.map.len())
            .finish()
    }
}

impl QuicSender {
    /// Send one payload on `channel`.
    ///
    /// The channel must be part of the negotiated map. Reliable payloads are
    /// framed on the shared control stream; unreliable payloads are sent as
    /// datagrams, matching [`SessionTransport::send`].
    pub async fn send(&self, channel: ChannelId, payload: Bytes) -> Result<()> {
        send_payload(&self.inner, &self.map, channel, payload).await
    }

    /// The first negotiated channel of `kind`, if this session carries it.
    pub fn channel_for_kind(&self, kind: ChannelKind) -> Option<ChannelId> {
        self.map.channel_for_kind(kind)
    }

    /// The peer's maximum QUIC datagram size, or `None` when datagrams are not
    /// available on this connection.
    pub fn max_datagram_size(&self) -> Option<usize> {
        self.inner.conn.max_datagram_size()
    }

    /// The negotiated channel map this sender enforces.
    pub fn channel_map(&self) -> &ChannelMap {
        &self.map
    }
}

/// The single implementation of channel framing shared by
/// [`SessionTransport::send`] and [`QuicSender::send`].
///
/// Keeping this in one place is what guarantees that a cloneable sender cannot
/// drift from the transport's typed errors, payload limits, or metrics.
async fn send_payload(
    inner: &QuicInner,
    map: &ChannelMap,
    channel: ChannelId,
    payload: Bytes,
) -> Result<()> {
    if inner.closed.load(Ordering::SeqCst) {
        inner.metrics.record_send_error();
        return Err(crate::error::channel_closed(
            Some(channel),
            CloseReason::LocalShutdown,
        ));
    }
    let descriptor = map.require(channel)?;
    map.check_payload(channel, payload.len())?;

    if descriptor.reliable {
        let mut frame = Vec::with_capacity(5 + payload.len());
        frame.push(channel.raw());
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload);
        let mut send = inner.send.lock().await;
        if let Err(error) = send.write_all(&frame).await {
            inner.metrics.record_send_error();
            inner.metrics.mark_closed();
            return Err(transport_unavailable(format!(
                "QUIC stream send failed: {error}"
            )));
        }
        inner.metrics.record_sent(payload.len(), false);
        return Ok(());
    }

    let max = inner.conn.max_datagram_size().ok_or_else(|| {
        ApiError::new(codes::UNSUPPORTED, "peer does not support QUIC datagrams")
            .with_remediation("Advertise RFC 9221 datagram support or use a reliable transport.")
    })?;
    let capacity = max.saturating_sub(1);
    if payload.len() > capacity {
        inner.metrics.record_send_error();
        return Err(payload_too_large(channel, payload.len(), capacity));
    }
    let mut datagram = Vec::with_capacity(1 + payload.len());
    datagram.push(channel.raw());
    datagram.extend_from_slice(&payload);
    match inner.conn.send_datagram(Bytes::from(datagram)) {
        Ok(()) => {
            inner.metrics.record_sent(payload.len(), true);
            Ok(())
        }
        Err(QuicSendDatagramError::TooLarge) => {
            inner.metrics.record_send_error();
            Err(payload_too_large(channel, payload.len(), capacity))
        }
        Err(QuicSendDatagramError::Unsupported | QuicSendDatagramError::Disabled) => {
            inner.metrics.record_send_error();
            Err(ApiError::new(
                codes::UNSUPPORTED,
                "QUIC datagrams are not available on this connection",
            ))
        }
        Err(QuicSendDatagramError::WouldBlock) => {
            inner.metrics.record_send_error();
            Err(transport_unavailable(
                "QUIC datagram send would block; retry after the socket drains",
            ))
        }
        Err(QuicSendDatagramError::Other(message)) => {
            inner.metrics.record_send_error();
            Err(transport_unavailable(format!(
                "QUIC datagram send failed: {message}"
            )))
        }
        Err(QuicSendDatagramError::ConnectionLost(reason)) => {
            inner.metrics.record_send_error();
            inner.metrics.mark_closed();
            Err(transport_unavailable(format!(
                "QUIC datagram send failed: connection lost ({reason:?})"
            )))
        }
    }
}

/// A QUIC listener that accepts one session connection at a time.
pub struct QuicServer {
    listener: Arc<dyn QuicListener>,
    backend: QuicBackendKind,
    config: QuicConfig,
    channels: ChannelMap,
    #[cfg(feature = "turn")]
    relay: Option<Arc<TurnRelaySocket>>,
}

impl fmt::Debug for QuicServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicServer")
            .field("local_addr", &self.local_addr().ok())
            .field("backend", &self.backend)
            .field("channels", &self.channels.len())
            .field("relay", &{
                #[cfg(feature = "turn")]
                {
                    self.relay.as_ref().map(|socket| socket.relay_addr())
                }
                #[cfg(not(feature = "turn"))]
                {
                    None::<SocketAddr>
                }
            })
            .finish()
    }
}

impl QuicServer {
    /// Bind on `addr`, generating a self-signed `localhost` certificate and
    /// using the default session channel map.
    ///
    /// The backend comes from [`QUIC_BACKEND_ENV`]. Must be called from within
    /// a Tokio runtime. Use port 0 in tests.
    pub fn bind(addr: SocketAddr) -> Result<Self> {
        Self::bind_with_config(addr, QuicConfig::default(), ChannelMap::default_session())
    }

    /// Bind with explicit configuration and channels.
    pub fn bind_with_config(
        addr: SocketAddr,
        config: QuicConfig,
        channels: ChannelMap,
    ) -> Result<Self> {
        let backend = session_backend()?;
        Self::bind_with_backend(addr, config, channels, backend.as_ref())
    }

    /// Bind with an explicitly chosen backend.
    ///
    /// This is the entry point for tests and for a caller that already resolved
    /// policy; the environment is still authoritative for
    /// [`QuicServer::bind`].
    pub fn bind_with_backend(
        addr: SocketAddr,
        config: QuicConfig,
        channels: ChannelMap,
        backend: &dyn QuicBackend,
    ) -> Result<Self> {
        Self::bind_with_identity_and_backend(addr, config, channels, backend, None)
    }

    /// Bind with a certificate shared with another listener (for example the
    /// TURN-relayed listener), so both paths present the same pin.
    pub fn bind_with_certificate(
        addr: SocketAddr,
        config: QuicConfig,
        channels: ChannelMap,
        certificate: SelfSignedCertificate,
    ) -> Result<Self> {
        let backend = session_backend()?;
        Self::bind_with_certificate_and_backend(
            addr,
            config,
            channels,
            certificate,
            backend.as_ref(),
        )
    }

    /// Bind with a certificate and an explicit backend.
    ///
    /// Used when a direct and relayed listener must share one identity and the
    /// selected backend cannot bind over a TURN socket.
    pub fn bind_with_certificate_and_backend(
        addr: SocketAddr,
        config: QuicConfig,
        channels: ChannelMap,
        certificate: SelfSignedCertificate,
        backend: &dyn QuicBackend,
    ) -> Result<Self> {
        Self::bind_with_identity_and_backend(addr, config, channels, backend, Some(certificate))
    }

    fn bind_with_identity_and_backend(
        addr: SocketAddr,
        config: QuicConfig,
        channels: ChannelMap,
        backend: &dyn QuicBackend,
        certificate: Option<SelfSignedCertificate>,
    ) -> Result<Self> {
        let kind = backend.kind();
        let listener: Arc<dyn QuicListener> = backend
            .bind_with_identity(addr, &config, certificate)?
            .into();
        tracing::debug!(%addr, backend = kind.as_str(), "bound QUIC session listener");
        Ok(Self {
            listener,
            backend: kind,
            config,
            channels,
            #[cfg(feature = "turn")]
            relay: None,
        })
    }

    #[cfg(target_os = "linux")]
    pub fn bind_mesh(
        addr: SocketAddr,
        interface: &str,
        certificate: SelfSignedCertificate,
    ) -> Result<Self> {
        let config = QuicConfig::default();
        Ok(Self {
            listener: backend::bind_mesh(addr, interface, &config, certificate)?,
            backend: QuicBackendKind::Userspace,
            config,
            channels: ChannelMap::default_session(),
            #[cfg(feature = "turn")]
            relay: None,
        })
    }

    /// Bind a QUIC listener on a TURN allocation.
    ///
    /// The allocation must succeed before this returns; callers must not
    /// advertise a relay candidate on failure. The listener uses the same
    /// certificate, ALPN and channel map as the direct listener, so clients pin
    /// one identity on either path. Permissions are created for the TURN
    /// server's own addresses: a client relaying through the same server
    /// presents that server as its source address.
    #[cfg(feature = "turn")]
    pub async fn bind_relay(
        relay: &TurnRelayConfig,
        config: QuicConfig,
        channels: ChannelMap,
        certificate: SelfSignedCertificate,
    ) -> Result<Self> {
        session_backend()?;
        let socket = TurnRelaySocket::allocate(relay, None)
            .await
            .map_err(relay_api_error)?;
        let addresses = tokio::net::lookup_host((
            relay.relay_server().host.as_str(),
            relay.relay_server().port,
        ))
        .await
        .map_err(|error| {
            transport_unavailable(format!(
                "could not resolve TURN server {}: {error}",
                relay.server_authority()
            ))
        })?;
        let mut authorized = false;
        for address in addresses {
            socket
                .authorize_ip(address.ip())
                .await
                .map_err(relay_api_error)?;
            authorized = true;
        }
        if !authorized {
            return Err(transport_unavailable(format!(
                "TURN server {} resolved to no addresses",
                relay.server_authority()
            )));
        }
        // A peer may allocate on a different TURN server. Its relayed packets
        // arrive from that server's relay IP, which the controller signals in
        // `permission_ips`; TURN permissions are per-IP.
        for ip in &relay.permission_ips {
            socket.authorize_ip(*ip).await.map_err(relay_api_error)?;
        }
        let local = socket.relay_addr();
        let listener = bind_over_socket(
            socket.clone(),
            &config,
            Some(TURN_RELAY_QUIC_MTU),
            Some(certificate),
        )?;
        tracing::debug!(
            relay_addr = %local,
            server = %relay.server_authority(),
            "bound QUIC session listener over a TURN allocation"
        );
        Ok(Self {
            listener,
            backend: QuicBackendKind::Userspace,
            config,
            channels,
            relay: Some(socket),
        })
    }

    /// The relayed address when this listener is carried over TURN.
    #[cfg(feature = "turn")]
    pub fn relay_addr(&self) -> Option<SocketAddr> {
        self.relay.as_ref().map(|socket| socket.relay_addr())
    }

    /// Remaining TURN allocation lifetime, when relayed.
    #[cfg(feature = "turn")]
    pub fn relay_lifetime(&self) -> Option<Duration> {
        self.relay
            .as_ref()
            .map(|socket| socket.remaining_lifetime())
    }

    /// The bound address, including the actual port when port 0 was requested.
    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// DER certificate clients should trust or pin.
    pub fn certificate_der(&self) -> &[u8] {
        self.listener.certificate_der()
    }

    /// ALPN protocols this listener accepts.
    pub fn alpn(&self) -> &[Vec<u8>] {
        self.listener.alpn()
    }

    /// Which QUIC backend is serving this listener.
    pub fn backend(&self) -> QuicBackendKind {
        self.backend
    }

    /// The server's channel map (for diagnostics).
    pub fn channel_map(&self) -> &ChannelMap {
        &self.channels
    }

    /// Wait for and handshake one connection, then open the control stream.
    ///
    /// The returned transport must be kept alive for the lifetime of the
    /// session.
    pub async fn accept(&self) -> Result<QuicTransport> {
        let conn = self.listener.accept().await?;
        QuicTransport::start(
            conn,
            self.channels.clone(),
            &self.config,
            Some(self.listener.clone()),
            false,
            Role::Server,
        )
        .await
    }

    /// Stop accepting new connections.
    pub fn close(&self) {
        self.listener.close(0, b"server closed");
    }
}

/// Client entry points for native QUIC sessions.
#[derive(Clone, Copy, Debug, Default)]
pub struct QuicClient;

impl QuicClient {
    /// Connect to a server, trusting the supplied DER certificate.
    pub async fn connect(
        addr: SocketAddr,
        server_name: &str,
        certificate_der: impl AsRef<[u8]>,
        channels: ChannelMap,
    ) -> Result<QuicTransport> {
        Self::connect_with_config(
            addr,
            server_name,
            certificate_der,
            QuicConfig::default(),
            channels,
        )
        .await
    }

    /// Connect with an explicit configuration.
    pub async fn connect_with_config(
        addr: SocketAddr,
        server_name: &str,
        certificate_der: impl AsRef<[u8]>,
        config: QuicConfig,
        channels: ChannelMap,
    ) -> Result<QuicTransport> {
        let backend = session_backend()?;
        Self::connect_with_backend(
            addr,
            server_name,
            certificate_der,
            config,
            channels,
            backend.as_ref(),
        )
        .await
    }

    /// Connect with an explicitly chosen backend.
    pub async fn connect_with_backend(
        addr: SocketAddr,
        server_name: &str,
        certificate_der: impl AsRef<[u8]>,
        config: QuicConfig,
        channels: ChannelMap,
        backend: &dyn QuicBackend,
    ) -> Result<QuicTransport> {
        if backend.kind() == QuicBackendKind::Kernel && !certificate_der.as_ref().is_empty() {
            return Err(QuicBackendError::BackendUnavailable {
                backend: QuicBackendKind::Kernel,
                message: "kernel QUIC cannot enforce the supplied peer DER certificate pin; \
                         use the userspace backend"
                    .to_owned(),
            }
            .into());
        }
        let conn = backend
            .connect(addr, server_name, certificate_der.as_ref(), &config)
            .await?;
        tracing::debug!(%addr, backend = backend.kind().as_str(), "connected QUIC session");
        QuicTransport::start(conn, channels, &config, None, true, Role::Client).await
    }

    /// Connect through a TURN allocation to `target` (the node's relayed
    /// address).
    ///
    /// The allocation's relayed address is the QUIC local address and the peer
    /// is channel-bound. ALPN, channel framing and certificate pinning are the
    /// direct-path configuration, unchanged.
    #[cfg(feature = "turn")]
    pub async fn connect_via_relay(
        target: SocketAddr,
        relay: &TurnRelayConfig,
        server_name: &str,
        certificate_der: impl AsRef<[u8]>,
        config: QuicConfig,
        channels: ChannelMap,
    ) -> Result<QuicTransport> {
        session_backend()?;
        let socket = TurnRelaySocket::allocate(relay, Some(target))
            .await
            .map_err(relay_api_error)?;
        let relay_addr = socket.relay_addr();
        let conn = connect_over_socket(
            socket,
            target,
            server_name,
            certificate_der.as_ref(),
            &config,
            Some(TURN_RELAY_QUIC_MTU),
        )
        .await?;
        tracing::debug!(%target, %relay_addr, "connected QUIC session through TURN");
        QuicTransport::start(conn, channels, &config, None, true, Role::Client).await
    }
}

/// Build a TURN relay configuration from a session offer candidate.
///
/// The candidate's credential is session-scoped. It is moved into the relay
/// config and never logged; errors name only the server.
#[cfg(feature = "turn")]
pub fn relay_config_from_protocol(relay: &ozma_protocol::TurnRelay) -> Result<TurnRelayConfig> {
    let server_value = relay.server.trim();
    let url = if server_value.starts_with("turn:") || server_value.starts_with("turns:") {
        server_value.to_owned()
    } else {
        format!("turn://{server_value}")
    };
    let mut server = ozma_turn::TurnServer::parse(&url).map_err(|error| {
        transport_unavailable(format!(
            "invalid TURN relay server in the session offer: {error}"
        ))
    })?;
    server.transport = match relay.transport {
        TransportMode::TcpInterleaved => ozma_turn::TurnTransport::Tcp,
        _ => ozma_turn::TurnTransport::Udp,
    };
    let credentials =
        ozma_turn::TurnCredentials::new(relay.username.clone(), relay.credential.clone());
    credentials.validate().map_err(|error| {
        transport_unavailable(format!(
            "invalid TURN relay credentials in the session offer: {error}"
        ))
    })?;
    let lifetime = if relay.ttl_seconds == 0 {
        ozma_turn::DEFAULT_LIFETIME
    } else {
        Duration::from_secs(relay.ttl_seconds.min(3600))
    };
    let permission_ips = relay
        .permission_ips
        .iter()
        .map(|value| {
            value.parse().map_err(|error| {
                transport_unavailable(format!(
                    "invalid TURN permission IP '{value}' in the session offer: {error}"
                ))
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(TurnRelayConfig {
        server,
        credentials,
        turn: ozma_turn::TurnConfig::default().with_lifetime(lifetime),
        permission_ips,
    })
}

#[cfg(feature = "turn")]
fn relay_api_error(error: ozma_turn::RelaySocketError) -> ApiError {
    match error.turn() {
        Some(ozma_turn::TurnError::Expired) => {
            transport_unavailable("The TURN relay allocation expired")
        }
        _ => transport_unavailable(format!("TURN relay failed: {error}")),
    }
}

/// Start at most one local TLS warmup per process while independent setup
/// runs. A dial never waits on this task or consumes its output. A failed
/// warmup leaves the full, normally authenticated handshake in place.
pub fn prepare_session_tls_in_background() {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if std::thread::Builder::new()
        .name("ozma-tls-init".into())
        .spawn(|| {
            if prepare_session_tls().is_err() {
                tracing::debug!("optional local TLS preparation failed");
            }
        })
        .is_err()
    {
        tracing::debug!("optional TLS preparation worker unavailable");
    }
}

/// Exercise the native TLS group's first-use initialization locally. Call once
/// on a blocking worker during idle startup, never as a prerequisite to dial.
/// No endpoint, peer data, certificates or key material are retained.
pub fn prepare_session_tls() -> Result<()> {
    let provider = session_tls_provider();
    let group = provider
        .kx_groups
        .first()
        .ok_or_else(|| ApiError::internal("missing session TLS group"))?;
    let failed = |_| ApiError::internal("session TLS preparation failed");
    let local = group.start().map_err(failed)?;
    let peer = group.start_and_complete(local.pub_key()).map_err(failed)?;
    local.complete(&peer.pub_key).map_err(failed)?;
    Ok(())
}

fn session_backend() -> std::result::Result<Arc<dyn QuicBackend>, QuicBackendError> {
    session_backend_for(BackendSelection::from_env()?)
}

fn session_backend_for(
    selection: BackendSelection,
) -> std::result::Result<Arc<dyn QuicBackend>, QuicBackendError> {
    match selection {
        BackendSelection::Auto | BackendSelection::Userspace => Ok(Arc::new(UserspaceQuicBackend)),
        BackendSelection::Kernel => Err(QuicBackendError::BackendUnavailable {
            backend: QuicBackendKind::Kernel,
            message: "kernel QUIC cannot enforce the native session hybrid TLS profile".to_owned(),
        }),
    }
}

/// Report the backend used by native sessions, independently of the kernel
/// probe's low-level backend availability.
pub fn session_backend_status() -> QuicBackendStatus {
    let mut status = backend_status();
    if let Ok(requested) = BackendSelection::from_env() {
        match session_backend_for(requested) {
            Ok(backend) => {
                status.selected = Some(backend.kind());
                status.detail = "native session TLS 1.3 requires X25519MLKEM768".to_owned();
            }
            Err(error) => {
                status.selected = None;
                status.detail = error.to_string();
            }
        }
    }
    status
}

pub(super) fn build_server_config(
    config: &QuicConfig,
    certificate: &SelfSignedCertificate,
) -> Result<ServerConfig> {
    build_server_config_with_mtu(config, certificate, None)
}

pub(super) fn build_server_config_with_mtu(
    config: &QuicConfig,
    certificate: &SelfSignedCertificate,
    initial_mtu: Option<u16>,
) -> Result<ServerConfig> {
    let mut crypto = rustls::ServerConfig::builder_with_provider(session_tls_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| ApiError::internal(format!("invalid QUIC TLS versions: {error}")))?
        .with_no_client_auth()
        .with_single_cert(vec![certificate.certificate.clone()], certificate.key())
        .map_err(|error| ApiError::internal(format!("invalid QUIC server certificate: {error}")))?;
    crypto.alpn_protocols = config.alpn.clone();
    let crypto = QuicServerConfig::try_from(crypto)
        .map_err(|error| ApiError::internal(format!("invalid QUIC server TLS config: {error}")))?;
    let mut server_config = ServerConfig::with_crypto(Arc::new(crypto));
    server_config.transport_config(Arc::new(transport_config(config, initial_mtu)?));
    Ok(server_config)
}

pub(super) fn build_client_config(
    config: &QuicConfig,
    certificate_der: &[u8],
) -> Result<quinn::ClientConfig> {
    build_client_config_with_mtu(config, certificate_der, None)
}

pub(super) fn build_client_config_with_mtu(
    config: &QuicConfig,
    certificate_der: &[u8],
    initial_mtu: Option<u16>,
) -> Result<quinn::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(certificate_der.to_vec()))
        .map_err(|error| ApiError::internal(format!("invalid pinned QUIC certificate: {error}")))?;
    let mut crypto = rustls::ClientConfig::builder_with_provider(session_tls_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| ApiError::internal(format!("invalid QUIC TLS versions: {error}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    crypto.alpn_protocols = config.alpn.clone();
    let crypto = QuicClientConfig::try_from(crypto)
        .map_err(|error| ApiError::internal(format!("invalid QUIC client TLS config: {error}")))?;
    let mut client_config = quinn::ClientConfig::new(Arc::new(crypto));
    client_config.transport_config(Arc::new(transport_config(config, initial_mtu)?));
    Ok(client_config)
}

fn transport_config(config: &QuicConfig, initial_mtu: Option<u16>) -> Result<TransportConfig> {
    let mut transport = TransportConfig::default();
    let idle = IdleTimeout::try_from(config.idle_timeout)
        .map_err(|_| ApiError::invalid("QUIC idle timeout is too large for the varint encoding"))?;
    transport.max_idle_timeout(Some(idle));
    transport.keep_alive_interval(config.keep_alive_interval);
    if let Some(mtu) = initial_mtu {
        transport.initial_mtu(mtu);
    }
    // The control stream plus a little headroom for future channels.
    transport.max_concurrent_bidi_streams(8u8.into());
    transport.max_concurrent_uni_streams(4u8.into());
    Ok(transport)
}

async fn read_resource(inner: &QuicInner, limit: usize) -> Result<Bytes> {
    let mut stream = inner
        .conn
        .accept_uni()
        .await
        .map_err(resource_stream_error)?;
    let payload = stream
        .read_to_end(limit)
        .await
        .map_err(resource_stream_error)?;
    inner.metrics.record_received(payload.len(), false);
    Ok(Bytes::from(payload))
}

fn resource_stream_error(error: impl std::fmt::Display) -> ApiError {
    transport_unavailable(format!("QUIC resource stream failed: {error}"))
}

pub(super) fn timeout_error(what: &str, duration: Duration) -> ApiError {
    transport_unavailable(format!(
        "timed out {what} after {} ms",
        duration.as_millis()
    ))
}

async fn read_control_stream(
    mut recv: Box<dyn QuicRecvStream>,
    tx: mpsc::Sender<TransportEvent>,
    map: ChannelMap,
    metrics: Arc<Metrics>,
    closed_once: Arc<AtomicBool>,
) {
    loop {
        let mut header = [0u8; 5];
        match recv.read_exact(&mut header).await {
            Ok(()) => {}
            Err(error) => {
                let reason = reason_for_read_error(&error);
                if reason == CloseReason::ProtocolError {
                    emit_error(
                        &tx,
                        &metrics,
                        protocol_error(format!("malformed QUIC control frame: {error}")),
                    )
                    .await;
                }
                finish_closed(&tx, &closed_once, &metrics, reason).await;
                return;
            }
        }

        let channel = ChannelId::new(header[0]);
        let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
        if len > MAX_FRAME_LEN {
            emit_error(
                &tx,
                &metrics,
                protocol_error(format!("QUIC control frame of {len} bytes is too large")),
            )
            .await;
            finish_closed(&tx, &closed_once, &metrics, CloseReason::ProtocolError).await;
            return;
        }
        let mut payload = vec![0u8; len];
        if let Err(error) = recv.read_exact(&mut payload).await {
            let reason = reason_for_read_error(&error);
            if reason == CloseReason::ProtocolError {
                emit_error(
                    &tx,
                    &metrics,
                    protocol_error(format!("truncated QUIC control frame: {error}")),
                )
                .await;
            }
            finish_closed(&tx, &closed_once, &metrics, reason).await;
            return;
        }

        let Some(descriptor) = map.get(channel) else {
            emit_error(&tx, &metrics, channel_unknown(channel)).await;
            continue;
        };
        if !descriptor.reliable {
            emit_error(
                &tx,
                &metrics,
                protocol_error(format!(
                    "channel {channel} is unreliable but arrived on the control stream"
                )),
            )
            .await;
            continue;
        }
        if len > descriptor.max_payload as usize {
            emit_error(
                &tx,
                &metrics,
                payload_too_large(channel, len, descriptor.max_payload as usize),
            )
            .await;
            continue;
        }

        metrics.record_received(len, false);
        if tx
            .send(TransportEvent::Payload {
                channel,
                payload: Bytes::from(payload),
            })
            .await
            .is_err()
        {
            return;
        }
    }
}

async fn read_datagrams(
    conn: Arc<dyn QuicConnection>,
    tx: mpsc::Sender<TransportEvent>,
    map: ChannelMap,
    metrics: Arc<Metrics>,
    closed_once: Arc<AtomicBool>,
) {
    loop {
        match conn.recv_datagram().await {
            Ok(datagram) => {
                if datagram.is_empty() {
                    emit_error(&tx, &metrics, protocol_error("empty QUIC datagram")).await;
                    continue;
                }
                let channel = ChannelId::new(datagram[0]);
                let Some(descriptor) = map.get(channel) else {
                    emit_error(&tx, &metrics, channel_unknown(channel)).await;
                    continue;
                };
                if descriptor.reliable {
                    emit_error(
                        &tx,
                        &metrics,
                        protocol_error(format!(
                            "channel {channel} is reliable but arrived as a datagram"
                        )),
                    )
                    .await;
                    continue;
                }
                let payload = datagram.slice(1..);
                if payload.len() > descriptor.max_payload as usize {
                    emit_error(
                        &tx,
                        &metrics,
                        payload_too_large(channel, payload.len(), descriptor.max_payload as usize),
                    )
                    .await;
                    continue;
                }
                metrics.record_received(payload.len(), true);
                if tx
                    .send(TransportEvent::Datagram { channel, payload })
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Err(error) => {
                finish_closed(&tx, &closed_once, &metrics, error.reason).await;
                return;
            }
        }
    }
}

async fn emit_error(tx: &mpsc::Sender<TransportEvent>, metrics: &Metrics, error: ApiError) {
    metrics.record_receive_error();
    let _ = tx.send(TransportEvent::Error { error }).await;
}

async fn finish_closed(
    tx: &mpsc::Sender<TransportEvent>,
    closed_once: &AtomicBool,
    metrics: &Metrics,
    reason: CloseReason,
) {
    metrics.mark_closed();
    if !closed_once.swap(true, Ordering::SeqCst) {
        let _ = tx.send(TransportEvent::Closed { reason }).await;
    }
}

fn reason_for_read_error(error: &QuicReadError) -> CloseReason {
    match error {
        QuicReadError::FinishedEarly(0) => CloseReason::PeerClosed,
        QuicReadError::FinishedEarly(_) => CloseReason::ProtocolError,
        QuicReadError::ConnectionLost(reason) => *reason,
        QuicReadError::Reset => CloseReason::ProtocolError,
        QuicReadError::ClosedStream => CloseReason::PeerClosed,
        QuicReadError::TooLong | QuicReadError::Other(_) => CloseReason::TransportError,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_policy_requires_hybrid_userspace_quic() {
        prepare_session_tls().unwrap();
        let provider = session_tls_provider();
        assert_eq!(provider.kx_groups.len(), 1);
        assert_eq!(
            provider.kx_groups[0].name(),
            rustls::NamedGroup::X25519MLKEM768
        );
        for selection in [BackendSelection::Auto, BackendSelection::Userspace] {
            assert_eq!(
                session_backend_for(selection).unwrap().kind(),
                QuicBackendKind::Userspace
            );
        }
        assert!(matches!(
            session_backend_for(BackendSelection::Kernel),
            Err(QuicBackendError::BackendUnavailable {
                backend: QuicBackendKind::Kernel,
                ..
            })
        ));
    }

    #[test]
    fn self_signed_certificate_is_usable_der() {
        let certificate = SelfSignedCertificate::generate(&["localhost".to_string()]).unwrap();
        assert!(!certificate.certificate_der().is_empty());
        // A second call produces a fresh key/certificate.
        let other = SelfSignedCertificate::generate(&[]).unwrap();
        assert_ne!(certificate.certificate_der(), other.certificate_der());
    }

    #[test]
    fn channel_framing_header_is_big_endian() {
        let payload = b"hello";
        let mut frame = Vec::new();
        frame.push(ChannelId::CONTROL.raw());
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(payload);
        assert_eq!(&frame[..5], &[0, 0, 0, 0, 5]);
    }

    #[tokio::test]
    async fn cloned_senders_cannot_interleave_reliable_frames() {
        const PER_SENDER: u32 = 20;
        let server = QuicServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = server.local_addr().unwrap();
        let certificate = server.certificate_der().to_vec();

        let server_task = tokio::spawn(async move {
            let mut transport = server.accept().await.unwrap();
            let mut frames = Vec::new();
            while frames.len() < (PER_SENDER * 2) as usize {
                match transport.recv().await {
                    TransportEvent::Payload { channel, payload } => {
                        assert_eq!(channel, ChannelId::CONTROL);
                        assert!(payload.len() >= 5, "a frame must be whole");
                        let tag = payload[0];
                        let index = u32::from_le_bytes(payload[1..5].try_into().unwrap());
                        // Every payload repeats its tag so spliced bytes from
                        // another frame would fail this check.
                        assert!(
                            payload[5..].iter().all(|byte| *byte == tag),
                            "frame contents were interleaved"
                        );
                        frames.push((tag, index));
                    }
                    TransportEvent::Closed { .. } => break,
                    TransportEvent::Error { error } => panic!("transport error: {error}"),
                    _ => {}
                }
            }
            frames
        });

        let client = QuicClient::connect(
            address,
            "localhost",
            certificate,
            ChannelMap::default_session(),
        )
        .await
        .unwrap();
        let first = client.sender();
        let second = client.sender();

        let send = |sender: QuicSender, tag: u8| async move {
            for index in 0..PER_SENDER {
                let mut payload = vec![tag; 32 + (index as usize % 7)];
                payload[1..5].copy_from_slice(&index.to_le_bytes());
                sender
                    .send(ChannelId::CONTROL, Bytes::from(payload))
                    .await
                    .unwrap();
            }
        };
        let (a, b) = tokio::join!(send(first, 1), send(second, 2));
        let _ = (a, b);

        let frames = tokio::time::timeout(Duration::from_secs(5), server_task)
            .await
            .expect("timed out receiving reliable frames")
            .unwrap();
        assert_eq!(frames.len(), (PER_SENDER * 2) as usize);
        let mut next = std::collections::HashMap::new();
        for (tag, index) in frames {
            let expected = next.entry(tag).or_insert(0u32);
            assert_eq!(index, *expected, "a sender's frames must stay ordered");
            *expected += 1;
        }
        assert_eq!(next.get(&1), Some(&PER_SENDER));
        assert_eq!(next.get(&2), Some(&PER_SENDER));

        client.close_with_reason(CloseReason::Normal).await.unwrap();
    }
}
