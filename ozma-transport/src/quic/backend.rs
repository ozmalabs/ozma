// SPDX-License-Identifier: AGPL-3.0-only
//! Pluggable QUIC backends.
//!
//! A session opens the same channels and uses the same framing whether its
//! connection comes from the userspace `quinn` stack or from the Linux kernel
//! QUIC datapath. This module owns that boundary:
//!
//! - [`QuicBackend`] binds listeners and starts client connections;
//! - [`QuicListener`] accepts server connections and owns the certificate/ALPN;
//! - [`QuicConnection`] opens and accepts streams, sends datagrams, and closes;
//! - [`QuicSendStream`] / [`QuicRecvStream`] are the byte-stream primitives.
//!
//! [`UserspaceQuicBackend`] adapts the existing `quinn` code. The kernel side
//! ([`KernelQuicBackend`], behind `kernel-quic`) implements the same traits on
//! `socket(AF_INET, SOCK_DGRAM, IPPROTO_QUIC)` and loads `libquic` at runtime
//! for the TLS handshake. [`KernelQuicProbe`] caches the socket probe per
//! process.
//!
//! Selection is `OZMA_QUIC_BACKEND=auto|userspace|kernel` (default `auto`).
//! Auto chooses the kernel backend only when it was compiled in, the probe
//! succeeds, *and* libquic loads; every other case uses userspace. Explicit
//! `kernel` never falls back silently.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use ozma_protocol::{codes, ApiError, Result};
#[cfg(feature = "turn")]
use quinn::AsyncUdpSocket;
use quinn::{
    Connection, ConnectionError, Endpoint, ReadError, ReadExactError, ReadToEndError, RecvStream,
    SendDatagramError, SendStream, VarInt,
};
#[cfg(any(feature = "turn", target_os = "linux"))]
use quinn::{EndpointConfig, TokioRuntime};
use tokio::time::timeout;

#[cfg(all(feature = "kernel-quic", target_os = "linux"))]
use super::kernel::KernelQuicBackend;
use super::{
    build_client_config, build_server_config, timeout_error, QuicConfig, SelfSignedCertificate,
};
#[cfg(feature = "turn")]
use super::{build_client_config_with_mtu, build_server_config_with_mtu};
use crate::error::transport_unavailable;
use crate::event::CloseReason;

/// Environment variable that selects the QUIC backend.
pub const QUIC_BACKEND_ENV: &str = "OZMA_QUIC_BACKEND";

/// Linux `IPPROTO_QUIC` value used by mainline-next and Ozma OS.
///
/// `libc` 0.2 does not define this constant yet, so the probe passes the
/// numeric protocol directly.
pub const KERNEL_QUIC_IPPROTO: i32 = 261;

/// Which QUIC implementation a backend uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QuicBackendKind {
    /// The userspace `quinn` stack.
    Userspace,
    /// The Linux kernel QUIC datapath.
    Kernel,
}

impl QuicBackendKind {
    /// Stable configuration/diagnostic name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Userspace => "userspace",
            Self::Kernel => "kernel",
        }
    }
}

impl fmt::Display for QuicBackendKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The operator's requested backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BackendSelection {
    /// Kernel when compiled and supported, userspace otherwise.
    #[default]
    Auto,
    /// Always use the userspace `quinn` stack.
    Userspace,
    /// Always use kernel QUIC; fail when it is unavailable.
    Kernel,
}

impl BackendSelection {
    /// Stable configuration name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Userspace => "userspace",
            Self::Kernel => "kernel",
        }
    }

    /// Parse a selection value. Surrounding whitespace is ignored; matching is
    /// ASCII case-insensitive.
    pub fn parse(value: &str) -> std::result::Result<Self, QuicBackendError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "userspace" => Ok(Self::Userspace),
            "kernel" => Ok(Self::Kernel),
            other => Err(QuicBackendError::InvalidSelection {
                env: QUIC_BACKEND_ENV,
                value: other.to_owned(),
            }),
        }
    }

    /// Read [`QUIC_BACKEND_ENV`], defaulting to `auto` when unset.
    pub fn from_env() -> std::result::Result<Self, QuicBackendError> {
        match std::env::var(QUIC_BACKEND_ENV) {
            Ok(value) => Self::parse(&value),
            Err(std::env::VarError::NotPresent) => Ok(Self::Auto),
            Err(std::env::VarError::NotUnicode(_)) => Err(QuicBackendError::InvalidSelection {
                env: QUIC_BACKEND_ENV,
                value: "<non-unicode>".to_owned(),
            }),
        }
    }
}

impl FromStr for BackendSelection {
    type Err = QuicBackendError;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl fmt::Display for BackendSelection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Typed backend construction/selection errors.
///
/// These never collapse into a silent userspace fallback: an operator who asks
/// for `kernel` gets `.BackendUnavailable` or `.NotImplemented` with a reason.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum QuicBackendError {
    /// The requested backend cannot be used on this host/build.
    #[error("QUIC backend `{backend}` is unavailable: {message}")]
    BackendUnavailable {
        /// Backend that was requested.
        backend: QuicBackendKind,
        /// Why it is unavailable, including the probe errno when applicable.
        message: String,
    },
    /// The backend exists but its datapath is not wired yet.
    #[error("QUIC backend `{backend}` is not implemented: {message}")]
    NotImplemented {
        /// Backend that was requested.
        backend: QuicBackendKind,
        /// What is still missing.
        message: String,
    },
    /// `OZMA_QUIC_BACKEND` held an unknown value.
    #[error("invalid {env} value {value:?}; expected auto, userspace, or kernel")]
    InvalidSelection {
        /// Configuration variable name.
        env: &'static str,
        /// Rejected value.
        value: String,
    },
}

impl QuicBackendError {
    /// Stable reason label for logs and diagnostic details.
    pub const fn reason(&self) -> &'static str {
        match self {
            Self::BackendUnavailable { .. } => "unavailable",
            Self::NotImplemented { .. } => "not_implemented",
            Self::InvalidSelection { .. } => "invalid_selection",
        }
    }

    /// Backend the error refers to, when one was named.
    pub const fn backend(&self) -> Option<QuicBackendKind> {
        match self {
            Self::BackendUnavailable { backend, .. } | Self::NotImplemented { backend, .. } => {
                Some(*backend)
            }
            Self::InvalidSelection { .. } => None,
        }
    }
}

impl From<QuicBackendError> for ApiError {
    fn from(error: QuicBackendError) -> Self {
        let code = match error {
            QuicBackendError::InvalidSelection { .. } => codes::INVALID_REQUEST,
            QuicBackendError::BackendUnavailable { .. }
            | QuicBackendError::NotImplemented { .. } => codes::TRANSPORT_UNAVAILABLE,
        };
        let backend = error.backend().map_or("none", QuicBackendKind::as_str);
        ApiError::new(code, error.to_string())
            .with_details(format!("backend={backend} reason={}", error.reason()))
    }
}

/// Result of the process-wide kernel QUIC probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KernelQuicProbeResult {
    /// The kernel accepted a QUIC datagram socket.
    Supported,
    /// The module, protocol, or platform is absent.
    Unavailable {
        /// Human-readable reason, including the OS error when there was one.
        message: String,
    },
}

impl KernelQuicProbeResult {
    /// True only when the socket probe succeeded.
    pub const fn is_supported(&self) -> bool {
        matches!(self, Self::Supported)
    }

    /// A one-line description suitable for diagnostics.
    pub fn describe(&self) -> String {
        match self {
            Self::Supported => "kernel QUIC socket available".to_owned(),
            Self::Unavailable { message } => message.clone(),
        }
    }
}

/// Linux kernel QUIC capability probe, cached for the life of the process.
#[derive(Clone, Debug)]
pub struct KernelQuicProbe {
    result: KernelQuicProbeResult,
}

static KERNEL_PROBE: OnceLock<KernelQuicProbeResult> = OnceLock::new();

impl KernelQuicProbe {
    /// Probe once per process and return the cached result.
    pub fn detect() -> Self {
        Self {
            result: KERNEL_PROBE.get_or_init(probe_kernel_quic).clone(),
        }
    }

    /// Construct a probe with an explicit result. Intended for selection tests
    /// and diagnostics that must not touch the host.
    pub fn from_result(result: KernelQuicProbeResult) -> Self {
        Self { result }
    }

    /// The probe result.
    pub const fn result(&self) -> &KernelQuicProbeResult {
        &self.result
    }

    /// True only when the kernel accepted a QUIC datagram socket.
    pub const fn is_supported(&self) -> bool {
        self.result.is_supported()
    }

    /// Turn an unavailable probe into the typed error.
    pub fn ensure_available(&self) -> std::result::Result<(), QuicBackendError> {
        match &self.result {
            KernelQuicProbeResult::Supported => Ok(()),
            KernelQuicProbeResult::Unavailable { message } => {
                Err(QuicBackendError::BackendUnavailable {
                    backend: QuicBackendKind::Kernel,
                    message: message.clone(),
                })
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn probe_kernel_quic() -> KernelQuicProbeResult {
    use socket2::{Domain, Protocol, Socket, Type};

    // `Protocol::from(261)` is the safe path to IPPROTO_QUIC; `Socket::new`
    // returns the kernel's error when the module is missing.
    match Socket::new(
        Domain::IPV4,
        Type::DGRAM,
        Some(Protocol::from(KERNEL_QUIC_IPPROTO)),
    ) {
        Ok(socket) => {
            drop(socket);
            KernelQuicProbeResult::Supported
        }
        Err(error) => KernelQuicProbeResult::Unavailable {
            message: format!(
                "socket(AF_INET, SOCK_DGRAM, IPPROTO_QUIC={KERNEL_QUIC_IPPROTO}) failed: {error}"
            ),
        },
    }
}

#[cfg(not(target_os = "linux"))]
fn probe_kernel_quic() -> KernelQuicProbeResult {
    KernelQuicProbeResult::Unavailable {
        message: "kernel QUIC probe is only implemented on Linux".to_owned(),
    }
}

/// A server-side QUIC listener.
#[async_trait]
pub trait QuicListener: Send + Sync + fmt::Debug {
    /// The bound local address, including the port when port 0 was requested.
    fn local_addr(&self) -> Result<SocketAddr>;

    /// DER certificate this listener presents to clients.
    fn certificate_der(&self) -> &[u8];

    /// ALPN protocols this listener accepts.
    fn alpn(&self) -> &[Vec<u8>];

    /// Wait for one handshaked connection. Implementations apply the
    /// configured handshake timeout.
    async fn accept(&self) -> Result<Box<dyn QuicConnection>>;

    /// Stop accepting new connections.
    fn close(&self, code: u32, reason: &[u8]);
}

/// A handshaked QUIC connection.
#[async_trait]
pub trait QuicConnection: Send + Sync + fmt::Debug {
    /// ALPN protocols configured for this connection.
    fn alpn(&self) -> &[Vec<u8>];

    /// Local IP the connection is bound to, when the stack exposes it.
    fn local_ip(&self) -> Option<IpAddr>;

    /// The peer's address.
    fn remote_address(&self) -> SocketAddr;

    /// Open a bidirectional stream.
    async fn open_bi(&self) -> Result<(Box<dyn QuicSendStream>, Box<dyn QuicRecvStream>)>;

    /// Accept a peer-opened bidirectional stream.
    async fn accept_bi(&self) -> Result<(Box<dyn QuicSendStream>, Box<dyn QuicRecvStream>)>;

    /// Open a unidirectional stream (resource transfer).
    async fn open_uni(&self) -> Result<Box<dyn QuicSendStream>>;

    /// Accept a peer-opened unidirectional stream (resource transfer).
    async fn accept_uni(&self) -> Result<Box<dyn QuicRecvStream>>;

    /// Send one unreliable datagram.
    fn send_datagram(&self, payload: Bytes) -> std::result::Result<(), QuicSendDatagramError>;

    /// Receive one unreliable datagram.
    async fn recv_datagram(&self) -> std::result::Result<Bytes, QuicConnectionError>;

    /// The current maximum datagram payload, or `None` when unsupported.
    fn max_datagram_size(&self) -> Option<usize>;

    /// Close the connection with an application code and reason.
    fn close(&self, code: u32, reason: &[u8]);

    /// Close the endpoint owned by the client side, if this connection owns
    /// one. Listeners close their own endpoint separately.
    fn close_endpoint(&self, _code: u32, _reason: &[u8]) {}

    /// True once the connection has closed locally or observed a peer close.
    fn is_closed(&self) -> bool;
}

/// A writable QUIC stream.
#[async_trait]
pub trait QuicSendStream: Send {
    /// Write all bytes in order.
    async fn write_all(&mut self, data: &[u8]) -> Result<()>;

    /// Finish the stream, signalling the end of the payload.
    fn finish(&mut self) -> Result<()>;
}

/// A readable QUIC stream.
#[async_trait]
pub trait QuicRecvStream: Send {
    /// Read exactly `buffer.len()` bytes.
    async fn read_exact(&mut self, buffer: &mut [u8]) -> std::result::Result<(), QuicReadError>;

    /// Read to the end of the stream, rejecting payloads above `limit`.
    async fn read_to_end(&mut self, limit: usize) -> std::result::Result<Vec<u8>, QuicReadError>;
}

/// Stream read failure with enough detail to preserve close semantics.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum QuicReadError {
    /// The peer finished the stream before producing the requested bytes.
    #[error("stream finished early ({0} bytes read)")]
    FinishedEarly(usize),
    /// The peer reset the stream.
    #[error("stream reset by peer")]
    Reset,
    /// The stream was already closed locally.
    #[error("closed stream")]
    ClosedStream,
    /// The connection was lost; carries the mapped session close reason.
    #[error("connection lost ({0:?})")]
    ConnectionLost(CloseReason),
    /// The stream exceeded the caller's size limit.
    #[error("stream exceeds the size limit")]
    TooLong,
    /// Any other stream error.
    #[error("{0}")]
    Other(String),
}

/// Datagram send failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum QuicSendDatagramError {
    /// The datagram exceeds the path/peer limit.
    #[error("datagram too large")]
    TooLarge,
    /// The peer did not advertise RFC 9221 datagram support.
    #[error("datagrams not supported by peer")]
    Unsupported,
    /// Datagram support is disabled locally.
    #[error("datagram support disabled")]
    Disabled,
    /// The socket has no send buffer; the datagram may be retried.
    #[error("datagram send would block")]
    WouldBlock,
    /// Any other datagram send error.
    #[error("{0}")]
    Other(String),
    /// The connection was lost.
    #[error("connection lost ({0:?})")]
    ConnectionLost(CloseReason),
}

/// Datagram receive failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("QUIC connection lost ({reason:?}): {message}")]
pub struct QuicConnectionError {
    /// Mapped session close reason.
    pub reason: CloseReason,
    /// Underlying stack error text.
    pub message: String,
}

/// A pluggable QUIC implementation.
///
/// Backends only provide connection primitives. Channel framing, channel ids,
/// metrics, and session events stay in [`super::QuicTransport`], so both
/// implementations are byte-compatible by construction.
#[async_trait]
pub trait QuicBackend: Send + Sync + fmt::Debug {
    /// Which implementation this is.
    fn kind(&self) -> QuicBackendKind;

    /// Bind a server listener and generate the certificate described by
    /// `config` (names, ALPN, idle timeout).
    fn bind(&self, addr: SocketAddr, config: &QuicConfig) -> Result<Box<dyn QuicListener>>;

    /// Bind with an optional certificate shared with another listener.
    ///
    /// The default ignores the identity and calls [`QuicBackend::bind`], which
    /// keeps non-userspace backends source-compatible.
    fn bind_with_identity(
        &self,
        addr: SocketAddr,
        config: &QuicConfig,
        identity: Option<SelfSignedCertificate>,
    ) -> Result<Box<dyn QuicListener>> {
        let _ = identity;
        self.bind(addr, config)
    }

    /// Connect to a server, trusting (pinning) exactly the supplied DER
    /// certificate.
    async fn connect(
        &self,
        addr: SocketAddr,
        server_name: &str,
        certificate_der: &[u8],
        config: &QuicConfig,
    ) -> Result<Box<dyn QuicConnection>>;
}

/// The `quinn` userspace backend.
#[derive(Clone, Copy, Debug, Default)]
pub struct UserspaceQuicBackend;

impl UserspaceQuicBackend {
    /// Construct the userspace backend.
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl QuicBackend for UserspaceQuicBackend {
    fn kind(&self) -> QuicBackendKind {
        QuicBackendKind::Userspace
    }

    fn bind(&self, addr: SocketAddr, config: &QuicConfig) -> Result<Box<dyn QuicListener>> {
        self.bind_with_identity(addr, config, None)
    }

    fn bind_with_identity(
        &self,
        addr: SocketAddr,
        config: &QuicConfig,
        identity: Option<SelfSignedCertificate>,
    ) -> Result<Box<dyn QuicListener>> {
        let certificate = match identity {
            Some(certificate) => certificate,
            None => SelfSignedCertificate::generate(&config.certificate_names)?,
        };
        let server_config = build_server_config(config, &certificate)?;
        let endpoint = Endpoint::server(server_config, addr).map_err(|error| {
            ApiError::internal(format!("failed to bind QUIC endpoint on {addr}: {error}"))
        })?;
        Ok(Box::new(QuinnListener {
            endpoint,
            certificate_der: certificate.certificate_der().to_vec(),
            alpn: config.alpn.clone(),
            handshake_timeout: config.handshake_timeout,
        }))
    }

    async fn connect(
        &self,
        addr: SocketAddr,
        server_name: &str,
        certificate_der: &[u8],
        config: &QuicConfig,
    ) -> Result<Box<dyn QuicConnection>> {
        let client_config = build_client_config(config, certificate_der)?;
        let bind: SocketAddr = if addr.is_ipv6() {
            SocketAddr::from(([0u16; 8], 0))
        } else {
            SocketAddr::from(([0u8; 4], 0))
        };
        let mut endpoint = Endpoint::client(bind).map_err(|error| {
            ApiError::internal(format!("failed to create QUIC client endpoint: {error}"))
        })?;
        endpoint.set_default_client_config(client_config);

        let connecting = endpoint.connect(addr, server_name).map_err(|error| {
            transport_unavailable(format!("could not start QUIC connect: {error}"))
        })?;
        let conn = timeout(config.handshake_timeout, connecting)
            .await
            .map_err(|_| timeout_error("connecting over QUIC", config.handshake_timeout))?
            .map_err(|error| {
                transport_unavailable(format!("QUIC handshake with {addr} failed: {error}"))
            })?;
        tracing::debug!(%addr, "connected QUIC session");
        Ok(Box::new(QuinnConnection {
            conn,
            endpoint: Some(endpoint),
            alpn: config.alpn.clone(),
        }))
    }
}

#[cfg(target_os = "linux")]
pub(super) fn bind_mesh(
    addr: SocketAddr,
    interface: &str,
    config: &QuicConfig,
    certificate: SelfSignedCertificate,
) -> Result<Arc<dyn QuicListener>> {
    let mut server = build_server_config(config, &certificate)?;
    server.migration(false);
    let bind = || -> std::io::Result<Endpoint> {
        let socket = socket2::Socket::new(
            socket2::Domain::for_address(addr),
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )?;
        socket.bind_device(Some(interface.as_bytes()))?;
        socket.bind(&addr.into())?;
        Endpoint::new(
            EndpointConfig::default(),
            Some(server),
            socket.into(),
            Arc::new(TokioRuntime),
        )
    };
    let endpoint = bind()
        .map_err(|error| ApiError::internal(format!("binding mesh QUIC on {addr}: {error}")))?;
    Ok(Arc::new(QuinnListener {
        endpoint,
        certificate_der: certificate.certificate_der().to_vec(),
        alpn: config.alpn.clone(),
        handshake_timeout: config.handshake_timeout,
    }))
}

/// Bind a userspace QUIC listener on an abstract UDP socket (TURN relay).
#[cfg(feature = "turn")]
pub(super) fn bind_over_socket(
    socket: Arc<dyn AsyncUdpSocket>,
    config: &QuicConfig,
    initial_mtu: Option<u16>,
    identity: Option<SelfSignedCertificate>,
) -> Result<Arc<dyn QuicListener>> {
    let certificate = match identity {
        Some(certificate) => certificate,
        None => SelfSignedCertificate::generate(&config.certificate_names)?,
    };
    let server_config = build_server_config_with_mtu(config, &certificate, initial_mtu)?;
    let endpoint = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        Some(server_config),
        socket,
        Arc::new(TokioRuntime),
    )
    .map_err(|error| {
        ApiError::internal(format!("failed to bind QUIC endpoint over TURN: {error}"))
    })?;
    Ok(Arc::new(QuinnListener {
        endpoint,
        certificate_der: certificate.certificate_der().to_vec(),
        alpn: config.alpn.clone(),
        handshake_timeout: config.handshake_timeout,
    }))
}

/// Connect a userspace QUIC client through an abstract UDP socket.
#[cfg(feature = "turn")]
pub(super) async fn connect_over_socket(
    socket: Arc<dyn AsyncUdpSocket>,
    addr: SocketAddr,
    server_name: &str,
    certificate_der: &[u8],
    config: &QuicConfig,
    initial_mtu: Option<u16>,
) -> Result<Box<dyn QuicConnection>> {
    let client_config = build_client_config_with_mtu(config, certificate_der, initial_mtu)?;
    let mut endpoint = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        None,
        socket,
        Arc::new(TokioRuntime),
    )
    .map_err(|error| {
        ApiError::internal(format!("failed to create QUIC client over TURN: {error}"))
    })?;
    endpoint.set_default_client_config(client_config);
    let connecting = endpoint
        .connect(addr, server_name)
        .map_err(|error| transport_unavailable(format!("could not start QUIC connect: {error}")))?;
    let conn = timeout(config.handshake_timeout, connecting)
        .await
        .map_err(|_| timeout_error("connecting over QUIC", config.handshake_timeout))?
        .map_err(|error| {
            transport_unavailable(format!("QUIC handshake with {addr} failed: {error}"))
        })?;
    Ok(Box::new(QuinnConnection {
        conn,
        endpoint: Some(endpoint),
        alpn: config.alpn.clone(),
    }))
}

struct QuinnListener {
    endpoint: Endpoint,
    certificate_der: Vec<u8>,
    alpn: Vec<Vec<u8>>,
    handshake_timeout: Duration,
}

impl fmt::Debug for QuinnListener {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QuinnListener")
            .field("local_addr", &self.endpoint.local_addr().ok())
            .field("alpn", &self.alpn)
            .finish()
    }
}

#[async_trait]
impl QuicListener for QuinnListener {
    fn local_addr(&self) -> Result<SocketAddr> {
        self.endpoint.local_addr().map_err(|error| {
            ApiError::internal(format!("QUIC endpoint has no local address: {error}"))
        })
    }

    fn certificate_der(&self) -> &[u8] {
        &self.certificate_der
    }

    fn alpn(&self) -> &[Vec<u8>] {
        &self.alpn
    }

    async fn accept(&self) -> Result<Box<dyn QuicConnection>> {
        let incoming = timeout(self.handshake_timeout, self.endpoint.accept())
            .await
            .map_err(|_| timeout_error("accepting a QUIC connection", self.handshake_timeout))?
            .ok_or_else(|| transport_unavailable("QUIC endpoint is closed"))?;
        let remote = incoming.remote_address();
        let conn = timeout(self.handshake_timeout, incoming)
            .await
            .map_err(|_| timeout_error("completing the QUIC handshake", self.handshake_timeout))?
            .map_err(|error| {
                transport_unavailable(format!("QUIC handshake with {remote} failed: {error}"))
            })?;
        tracing::debug!(%remote, "accepted QUIC session connection");
        Ok(Box::new(QuinnConnection {
            conn,
            endpoint: None,
            alpn: self.alpn.clone(),
        }))
    }

    fn close(&self, code: u32, reason: &[u8]) {
        self.endpoint.close(VarInt::from_u32(code), reason);
    }
}

struct QuinnConnection {
    conn: Connection,
    /// Present on the client side; the listener owns the server endpoint.
    endpoint: Option<Endpoint>,
    alpn: Vec<Vec<u8>>,
}

impl fmt::Debug for QuinnConnection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QuinnConnection")
            .field("remote_address", &self.conn.remote_address())
            .field("alpn", &self.alpn)
            .finish()
    }
}

#[async_trait]
impl QuicConnection for QuinnConnection {
    fn alpn(&self) -> &[Vec<u8>] {
        &self.alpn
    }

    fn local_ip(&self) -> Option<IpAddr> {
        self.conn.local_ip()
    }

    fn remote_address(&self) -> SocketAddr {
        self.conn.remote_address()
    }

    async fn open_bi(&self) -> Result<(Box<dyn QuicSendStream>, Box<dyn QuicRecvStream>)> {
        let (send, recv) = self.conn.open_bi().await.map_err(stream_open_error)?;
        Ok((
            Box::new(QuinnSendStream { inner: send }),
            Box::new(QuinnRecvStream {
                inner: recv,
                conn: self.conn.clone(),
            }),
        ))
    }

    async fn accept_bi(&self) -> Result<(Box<dyn QuicSendStream>, Box<dyn QuicRecvStream>)> {
        let (send, recv) = self.conn.accept_bi().await.map_err(stream_open_error)?;
        Ok((
            Box::new(QuinnSendStream { inner: send }),
            Box::new(QuinnRecvStream {
                inner: recv,
                conn: self.conn.clone(),
            }),
        ))
    }

    async fn open_uni(&self) -> Result<Box<dyn QuicSendStream>> {
        let send = self.conn.open_uni().await.map_err(stream_open_error)?;
        Ok(Box::new(QuinnSendStream { inner: send }))
    }

    async fn accept_uni(&self) -> Result<Box<dyn QuicRecvStream>> {
        let recv = self.conn.accept_uni().await.map_err(stream_open_error)?;
        Ok(Box::new(QuinnRecvStream {
            inner: recv,
            conn: self.conn.clone(),
        }))
    }

    fn send_datagram(&self, payload: Bytes) -> std::result::Result<(), QuicSendDatagramError> {
        self.conn
            .send_datagram(payload)
            .map_err(|error| match error {
                SendDatagramError::TooLarge => QuicSendDatagramError::TooLarge,
                SendDatagramError::UnsupportedByPeer => QuicSendDatagramError::Unsupported,
                SendDatagramError::Disabled => QuicSendDatagramError::Disabled,
                SendDatagramError::ConnectionLost(error) => {
                    QuicSendDatagramError::ConnectionLost(quinn_close_reason(&error, &self.conn))
                }
            })
    }

    async fn recv_datagram(&self) -> std::result::Result<Bytes, QuicConnectionError> {
        self.conn
            .read_datagram()
            .await
            .map_err(|error| QuicConnectionError {
                reason: quinn_close_reason(&error, &self.conn),
                message: error.to_string(),
            })
    }

    fn max_datagram_size(&self) -> Option<usize> {
        self.conn.max_datagram_size()
    }

    fn close(&self, code: u32, reason: &[u8]) {
        self.conn.close(VarInt::from_u32(code), reason);
    }

    fn close_endpoint(&self, code: u32, reason: &[u8]) {
        if let Some(endpoint) = &self.endpoint {
            endpoint.close(VarInt::from_u32(code), reason);
        }
    }

    fn is_closed(&self) -> bool {
        self.conn.close_reason().is_some()
    }
}

struct QuinnSendStream {
    inner: SendStream,
}

#[async_trait]
impl QuicSendStream for QuinnSendStream {
    async fn write_all(&mut self, data: &[u8]) -> Result<()> {
        self.inner
            .write_all(data)
            .await
            .map_err(|error| transport_unavailable(format!("QUIC stream send failed: {error}")))
    }

    fn finish(&mut self) -> Result<()> {
        self.inner
            .finish()
            .map_err(|error| transport_unavailable(format!("QUIC stream finish failed: {error}")))
    }
}

struct QuinnRecvStream {
    inner: RecvStream,
    /// Used to resolve the close reason carried by connection-loss errors.
    conn: Connection,
}

#[async_trait]
impl QuicRecvStream for QuinnRecvStream {
    async fn read_exact(&mut self, buffer: &mut [u8]) -> std::result::Result<(), QuicReadError> {
        self.inner
            .read_exact(buffer)
            .await
            .map_err(|error| read_exact_error(error, &self.conn))
    }

    async fn read_to_end(&mut self, limit: usize) -> std::result::Result<Vec<u8>, QuicReadError> {
        self.inner
            .read_to_end(limit)
            .await
            .map_err(|error| read_to_end_error(error, &self.conn))
    }
}

fn stream_open_error(error: impl fmt::Display) -> ApiError {
    transport_unavailable(format!("QUIC stream open failed: {error}"))
}

fn read_exact_error(error: ReadExactError, conn: &Connection) -> QuicReadError {
    match error {
        ReadExactError::FinishedEarly(read) => QuicReadError::FinishedEarly(read),
        ReadExactError::ReadError(error) => read_error(error, conn),
    }
}

fn read_to_end_error(error: ReadToEndError, conn: &Connection) -> QuicReadError {
    match error {
        ReadToEndError::TooLong => QuicReadError::TooLong,
        ReadToEndError::Read(error) => read_error(error, conn),
    }
}

fn read_error(error: ReadError, conn: &Connection) -> QuicReadError {
    match error {
        ReadError::Reset(_) => QuicReadError::Reset,
        ReadError::ClosedStream => QuicReadError::ClosedStream,
        ReadError::ConnectionLost(error) => {
            QuicReadError::ConnectionLost(quinn_close_reason(&error, conn))
        }
        other => QuicReadError::Other(other.to_string()),
    }
}

/// Map a `quinn` connection error to the session close vocabulary.
fn quinn_close_reason(error: &ConnectionError, conn: &Connection) -> CloseReason {
    match error {
        ConnectionError::ApplicationClosed(_) => CloseReason::PeerClosed,
        ConnectionError::LocallyClosed => CloseReason::LocalShutdown,
        ConnectionError::TimedOut => CloseReason::Timeout,
        _ => match conn.close_reason() {
            Some(reason) => quinn_close_reason(&reason, conn),
            None => CloseReason::TransportError,
        },
    }
}

/// Linux kernel QUIC backend (compiled with `kernel-quic`).
///
/// On Linux the real adapter lives in [`super::kernel`]. Other platforms keep
/// a construction-only stub so selection still produces typed errors.
#[cfg(all(feature = "kernel-quic", not(target_os = "linux")))]
#[derive(Clone, Copy, Debug)]
pub struct KernelQuicBackend;

#[cfg(all(feature = "kernel-quic", not(target_os = "linux")))]
impl KernelQuicBackend {
    fn unavailable() -> QuicBackendError {
        QuicBackendError::BackendUnavailable {
            backend: QuicBackendKind::Kernel,
            message: "the kernel QUIC backend is only implemented on Linux".to_owned(),
        }
    }

    /// Construction always fails outside Linux.
    pub fn new() -> std::result::Result<Self, QuicBackendError> {
        Err(Self::unavailable())
    }

    /// Construction always fails outside Linux.
    pub fn from_probe(_probe: KernelQuicProbe) -> std::result::Result<Self, QuicBackendError> {
        Self::new()
    }

    /// Never ready outside Linux.
    pub const fn is_ready(&self) -> bool {
        false
    }
}

#[cfg(all(feature = "kernel-quic", not(target_os = "linux")))]
#[async_trait]
impl QuicBackend for KernelQuicBackend {
    fn kind(&self) -> QuicBackendKind {
        QuicBackendKind::Kernel
    }

    fn bind(&self, _addr: SocketAddr, _config: &QuicConfig) -> Result<Box<dyn QuicListener>> {
        Err(Self::unavailable().into())
    }

    async fn connect(
        &self,
        _addr: SocketAddr,
        _server_name: &str,
        _certificate_der: &[u8],
        _config: &QuicConfig,
    ) -> Result<Box<dyn QuicConnection>> {
        Err(Self::unavailable().into())
    }
}

/// True only when this build has the kernel adapter, the kernel accepts a
/// QUIC socket, and `libquic` loads with every symbol the adapter needs.
pub fn kernel_backend_ready() -> bool {
    cfg!(all(feature = "kernel-quic", target_os = "linux"))
        && KernelQuicProbe::detect().is_supported()
        && kernel_libquic_available()
}

#[cfg(all(feature = "kernel-quic", target_os = "linux"))]
fn kernel_libquic_available() -> bool {
    super::kernel::libquic_available()
}

#[cfg(not(all(feature = "kernel-quic", target_os = "linux")))]
fn kernel_libquic_available() -> bool {
    false
}

/// Resolve a selection against a probe result.
///
/// `kernel_compiled` is a parameter so tests can exercise both build shapes.
/// Auto only selects kernel when the adapter is compiled, the probe succeeds,
/// *and* libquic loads. Explicit kernel reports its typed error instead of
/// falling back.
pub fn select_backend_with(
    selection: BackendSelection,
    probe: &KernelQuicProbe,
    kernel_compiled: bool,
) -> std::result::Result<Arc<dyn QuicBackend>, QuicBackendError> {
    match selection {
        BackendSelection::Userspace => Ok(Arc::new(UserspaceQuicBackend)),
        BackendSelection::Kernel => select_kernel(probe, kernel_compiled),
        BackendSelection::Auto => {
            if kernel_compiled && probe.is_supported() && kernel_libquic_available() {
                match select_kernel(probe, kernel_compiled) {
                    Ok(backend) => Ok(backend),
                    // The library can disappear between the readiness check and
                    // construction. Auto falls back; explicit kernel does not.
                    Err(_) => Ok(Arc::new(UserspaceQuicBackend)),
                }
            } else {
                Ok(Arc::new(UserspaceQuicBackend))
            }
        }
    }
}

/// Resolve a backend for a connection whose peer certificate may be pinned.
/// The kernel adapter cannot enforce DER pins, so automatic selection must
/// remain on userspace for pinned connections. Explicit kernel requests fail
/// closed instead of weakening the requested peer authentication.
pub fn select_connect_backend_with(
    selection: BackendSelection,
    probe: &KernelQuicProbe,
    kernel_compiled: bool,
    peer_certificate_der: &[u8],
) -> std::result::Result<Arc<dyn QuicBackend>, QuicBackendError> {
    if peer_certificate_der.is_empty() {
        return select_backend_with(selection, probe, kernel_compiled);
    }

    match selection {
        BackendSelection::Auto | BackendSelection::Userspace => Ok(Arc::new(UserspaceQuicBackend)),
        BackendSelection::Kernel => Err(QuicBackendError::BackendUnavailable {
            backend: QuicBackendKind::Kernel,
            message: "kernel QUIC does not support pinned peer DER certificates; set \
                     OZMA_QUIC_BACKEND=userspace or use auto"
                .to_owned(),
        }),
    }
}

fn select_kernel(
    probe: &KernelQuicProbe,
    kernel_compiled: bool,
) -> std::result::Result<Arc<dyn QuicBackend>, QuicBackendError> {
    if !kernel_compiled {
        return Err(QuicBackendError::BackendUnavailable {
            backend: QuicBackendKind::Kernel,
            message: format!(
                "this build has no `kernel-quic` feature; rebuild with \
                 --features kernel-quic or set {QUIC_BACKEND_ENV}=userspace"
            ),
        });
    }
    probe.ensure_available()?;
    #[cfg(feature = "kernel-quic")]
    {
        Ok(Arc::new(KernelQuicBackend::from_probe(probe.clone())?))
    }
    #[cfg(not(feature = "kernel-quic"))]
    {
        // `kernel_compiled` is only true when the caller passed cfg!(feature),
        // so this is unreachable in a real build; keep it honest for tests.
        Err(QuicBackendError::BackendUnavailable {
            backend: QuicBackendKind::Kernel,
            message: "kernel backend is not compiled into this build".to_owned(),
        })
    }
}

/// Resolve an explicit selection against the live process probe.
pub fn select_backend(
    selection: BackendSelection,
) -> std::result::Result<Arc<dyn QuicBackend>, QuicBackendError> {
    select_backend_with(
        selection,
        &KernelQuicProbe::detect(),
        cfg!(feature = "kernel-quic"),
    )
}

/// The backend selected by [`QUIC_BACKEND_ENV`], or the typed error.
pub fn selected_backend() -> std::result::Result<Arc<dyn QuicBackend>, QuicBackendError> {
    select_backend(BackendSelection::from_env()?)
}

/// A snapshot of this process's QUIC backend selection for diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuicBackendStatus {
    /// Requested selection, defaulting to `auto` when the environment is
    /// malformed.
    pub requested: BackendSelection,
    /// Resolved backend, or `None` when selection failed.
    pub selected: Option<QuicBackendKind>,
    /// Process-cached kernel probe result.
    pub kernel_probe: KernelQuicProbeResult,
    /// One-line explanation for logs and diagnostics.
    pub detail: String,
}

/// Inspect the configured backend without binding or connecting.
pub fn backend_status() -> QuicBackendStatus {
    let probe = KernelQuicProbe::detect();
    let requested = match BackendSelection::from_env() {
        Ok(selection) => selection,
        Err(error) => {
            return QuicBackendStatus {
                requested: BackendSelection::Auto,
                selected: None,
                kernel_probe: probe.result().clone(),
                detail: error.to_string(),
            };
        }
    };
    match select_backend_with(requested, &probe, cfg!(feature = "kernel-quic")) {
        Ok(backend) => QuicBackendStatus {
            requested,
            selected: Some(backend.kind()),
            kernel_probe: probe.result().clone(),
            detail: format!(
                "selected {} for {}; kernel probe: {}",
                backend.kind(),
                requested,
                probe.result().describe()
            ),
        },
        Err(error) => QuicBackendStatus {
            requested,
            selected: None,
            kernel_probe: probe.result().clone(),
            detail: error.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(supported: bool) -> KernelQuicProbe {
        KernelQuicProbe::from_result(if supported {
            KernelQuicProbeResult::Supported
        } else {
            KernelQuicProbeResult::Unavailable {
                message: "test: IPPROTO_QUIC unsupported".to_owned(),
            }
        })
    }

    #[test]
    fn selection_parses_the_documented_values() {
        assert_eq!(
            BackendSelection::parse("auto").unwrap(),
            BackendSelection::Auto
        );
        assert_eq!(
            BackendSelection::parse(" UserSpace ").unwrap(),
            BackendSelection::Userspace
        );
        assert_eq!(
            BackendSelection::parse("kernel").unwrap(),
            BackendSelection::Kernel
        );
        let error = BackendSelection::parse("qquic").unwrap_err();
        assert!(matches!(error, QuicBackendError::InvalidSelection { .. }));
    }

    #[test]
    fn auto_uses_userspace_when_the_probe_fails() {
        let backend = select_backend_with(BackendSelection::Auto, &probe(false), true).unwrap();
        assert_eq!(backend.kind(), QuicBackendKind::Userspace);
    }

    #[test]
    fn auto_uses_userspace_when_kernel_is_not_compiled() {
        let backend = select_backend_with(BackendSelection::Auto, &probe(true), false).unwrap();
        assert_eq!(backend.kind(), QuicBackendKind::Userspace);
    }

    #[cfg(feature = "kernel-quic")]
    #[test]
    fn auto_uses_kernel_only_when_the_datapath_is_ready() {
        let backend = select_backend_with(BackendSelection::Auto, &probe(true), true).unwrap();
        let expected = if kernel_backend_ready() {
            QuicBackendKind::Kernel
        } else {
            QuicBackendKind::Userspace
        };
        assert_eq!(backend.kind(), expected);
    }

    #[test]
    fn explicit_kernel_returns_a_typed_error_when_unavailable() {
        let error = select_backend_with(BackendSelection::Kernel, &probe(false), true).unwrap_err();
        match error {
            QuicBackendError::BackendUnavailable { backend, message } => {
                assert_eq!(backend, QuicBackendKind::Kernel);
                assert!(message.contains("unsupported"), "{message}");
            }
            other => panic!("expected BackendUnavailable, got {other:?}"),
        }
    }

    #[test]
    fn explicit_kernel_without_the_feature_is_typed() {
        let error = select_backend_with(BackendSelection::Kernel, &probe(true), false).unwrap_err();
        match error {
            QuicBackendError::BackendUnavailable { backend, message } => {
                assert_eq!(backend, QuicBackendKind::Kernel);
                assert!(message.contains("kernel-quic"), "{message}");
            }
            other => panic!("expected BackendUnavailable, got {other:?}"),
        }
    }

    #[test]
    fn explicit_kernel_never_silently_falls_back() {
        let probe = probe(false);
        for compiled in [false, true] {
            let error =
                select_backend_with(BackendSelection::Kernel, &probe, compiled).unwrap_err();
            assert_eq!(error.backend(), Some(QuicBackendKind::Kernel));
        }
    }

    #[test]
    fn pinned_connect_auto_and_userspace_select_userspace() {
        for selection in [BackendSelection::Auto, BackendSelection::Userspace] {
            let backend =
                select_connect_backend_with(selection, &probe(true), true, b"pin").unwrap();
            assert_eq!(backend.kind(), QuicBackendKind::Userspace);
        }
    }

    #[test]
    fn pinned_connect_explicit_kernel_is_typed_unavailable() {
        let error =
            select_connect_backend_with(BackendSelection::Kernel, &probe(true), true, b"pin")
                .unwrap_err();
        match error {
            QuicBackendError::BackendUnavailable { backend, message } => {
                assert_eq!(backend, QuicBackendKind::Kernel);
                assert!(message.contains("pinned peer DER"));
            }
            other => panic!("expected BackendUnavailable, got {other:?}"),
        }
    }

    #[cfg(all(feature = "kernel-quic", target_os = "linux"))]
    #[test]
    fn kernel_backend_construction_matches_readiness() {
        match KernelQuicBackend::new() {
            Ok(backend) => {
                assert_eq!(backend.kind(), QuicBackendKind::Kernel);
                assert!(backend.is_ready());
                assert!(kernel_backend_ready());
            }
            Err(QuicBackendError::BackendUnavailable { backend, message }) => {
                assert_eq!(backend, QuicBackendKind::Kernel);
                assert!(!message.is_empty());
                assert!(!kernel_backend_ready());
            }
            Err(other) => panic!("unexpected kernel backend error: {other:?}"),
        }
    }
}
