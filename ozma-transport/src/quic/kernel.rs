// SPDX-License-Identifier: AGPL-3.0-only
//! Linux kernel QUIC backend (`IPPROTO_QUIC`, `CONFIG_IP_QUIC=m`).
//!
//! The kernel owns QUIC framing, loss recovery, and packet protection; TLS is
//! delegated to userspace. A session therefore creates
//! `socket(AF_INET, SOCK_DGRAM, IPPROTO_QUIC)` and runs the handshake through
//! `libquic` (`quic_client_handshake` / `quic_server_handshake`), which uses
//! GnuTLS and installs the resulting secrets via
//! `QUIC_SOCKOPT_CRYPTO_SECRET`. libquic is loaded with `libloading` at
//! runtime: this crate has no build-time GnuTLS or libquic dependency.
//!
//! Data uses libquic's `quic_sendmsg` / `quic_recvmsg`, which wrap
//! `sendmsg(2)`/`recvmsg(2)` with the `QUIC_STREAM_INFO` CMSG. A single
//! blocking reader thread per connection demultiplexes stream frames
//! (keyed by stream id) and `MSG_QUIC_DATAGRAM` datagrams; the async side
//! consumes per-stream and datagram channels. Streams are opened with
//! `getsockopt(QUIC_SOCKOPT_STREAM_OPEN)`, which returns the kernel-assigned
//! stream id in `struct quic_stream_info`.
//!
//! Datagrams are RFC 9221. The listener/client advertises
//! `max_datagram_frame_size` in its local transport parameters and enforces
//! the peer's advertised value on send.
//!
//! Certificate pinning caveat: libquic's x509 client helper uses the GnuTLS
//! defaults and has no API for a caller-supplied trust anchor. The kernel
//! backend therefore does not enforce the DER pin passed to
//! [`QuicBackend::connect`]; deployments should use it on paths where the
//! peer certificate is not the only authorization boundary until libquic
//! exposes verification. The userspace backend keeps full pinning.

use std::collections::{HashMap, VecDeque};
use std::ffi::CString;
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::raw::{c_char, c_int, c_void};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use ozma_protocol::{ApiError, Result};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::sync::{mpsc, Notify};

use super::backend::{
    KernelQuicProbe, QuicBackend, QuicBackendError, QuicBackendKind, QuicConnection,
    QuicConnectionError, QuicListener, QuicReadError, QuicRecvStream, QuicSendDatagramError,
    QuicSendStream, KERNEL_QUIC_IPPROTO,
};
use super::{timeout_error, QuicConfig, SelfSignedCertificate};
use crate::error::transport_unavailable;
use crate::event::CloseReason;

/// `SOL_QUIC` from `include/uapi/linux/quic.h`.
pub const KERNEL_QUIC_SOL: c_int = 288;

/// `QUIC_STREAM_INFO` CMSG type (`enum quic_cmsg_type`).
#[allow(dead_code)] // UAPI reference constant; libquic adds the CMSG for us.
pub const QUIC_STREAM_INFO: c_int = 0;

/// `QUIC_SOCKOPT_STREAM_OPEN` (`include/uapi/linux/quic.h`).
pub const QUIC_SOCKOPT_STREAM_OPEN: c_int = 1;
/// `QUIC_SOCKOPT_CONNECTION_CLOSE`.
pub const QUIC_SOCKOPT_CONNECTION_CLOSE: c_int = 5;
/// `QUIC_SOCKOPT_TRANSPORT_PARAM`.
pub const QUIC_SOCKOPT_TRANSPORT_PARAM: c_int = 8;

/// `MSG_QUIC_STREAM_NEW` (= `MSG_SYN`): create/allocate a stream.
#[allow(dead_code)] // Streams are allocated through QUIC_SOCKOPT_STREAM_OPEN.
pub const MSG_QUIC_STREAM_NEW: u32 = libc::MSG_SYN as u32;
/// `MSG_QUIC_STREAM_FIN` (= `MSG_FIN`): finish the send side.
pub const MSG_QUIC_STREAM_FIN: u32 = libc::MSG_FIN as u32;
/// `MSG_QUIC_STREAM_UNI` (= `MSG_CONFIRM`): unidirectional stream.
pub const MSG_QUIC_STREAM_UNI: u32 = libc::MSG_CONFIRM as u32;
/// `MSG_QUIC_STREAM_DONTWAIT` (= `MSG_EOR`): non-blocking stream I/O.
#[allow(dead_code)] // Documented UAPI flag; the adapter uses socket timeouts.
pub const MSG_QUIC_STREAM_DONTWAIT: u32 = libc::MSG_EOR as u32;
/// `MSG_QUIC_STREAM_SNDBLOCK` (= `MSG_ERRQUEUE`): report STREAMS_BLOCKED.
#[allow(dead_code)] // Documented UAPI flag; blocking streams wait in the kernel.
pub const MSG_QUIC_STREAM_SNDBLOCK: u32 = libc::MSG_ERRQUEUE as u32;
/// `MSG_QUIC_DATAGRAM` (= `MSG_RST`): unreliable RFC 9221 datagram.
pub const MSG_QUIC_DATAGRAM: u32 = libc::MSG_RST as u32;
/// `MSG_QUIC_NOTIFICATION` (= `MSG_MORE`): kernel event notification.
pub const MSG_QUIC_NOTIFICATION: u32 = libc::MSG_MORE as u32;

/// `struct quic_stream_info` from the kernel UAPI. 16 bytes, 8-byte aligned.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct QuicStreamInfo {
    /// Stream id assigned by the kernel (`-1` means "pick the next id").
    pub stream_id: i64,
    /// A `MSG_QUIC_STREAM_*` bitmask.
    pub stream_flags: u32,
    /// Reserved by the UAPI; must be zero.
    pub reserved: u32,
}

/// `struct quic_transport_param` from the kernel UAPI. 56 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct QuicTransportParam {
    /// 1 to read the peer's parameters, 0 for the local parameters.
    pub remote: u8,
    /// Disable active connection migration.
    pub disable_active_migration: u8,
    /// Grease the QUIC bit.
    pub grease_quic_bit: u8,
    /// Advertise stateless reset support.
    pub stateless_reset: u8,
    /// Disable 1-RTT packet protection (testing only).
    pub disable_1rtt_encryption: u8,
    /// Disable compatible version negotiation.
    pub disable_compatible_version: u8,
    /// Active connection-id limit.
    pub active_connection_id_limit: u8,
    /// ACK delay exponent.
    pub ack_delay_exponent: u8,
    /// Maximum DATAGRAM frame size we accept (0 disables datagrams).
    pub max_datagram_frame_size: u16,
    /// Maximum UDP payload size.
    pub max_udp_payload_size: u16,
    /// Idle timeout in microseconds.
    pub max_idle_timeout: u32,
    /// Maximum ACK delay in microseconds.
    pub max_ack_delay: u32,
    /// Maximum bidirectional streams.
    pub max_streams_bidi: u16,
    /// Maximum unidirectional streams.
    pub max_streams_uni: u16,
    /// Connection-level flow-control window.
    pub max_data: u64,
    /// Local bidirectional stream flow-control window.
    pub max_stream_data_bidi_local: u64,
    /// Remote bidirectional stream flow-control window.
    pub max_stream_data_bidi_remote: u64,
    /// Unidirectional stream flow-control window.
    pub max_stream_data_uni: u64,
}

/// `struct quic_connection_close` from the kernel UAPI.
#[repr(C)]
#[derive(Clone, Copy)]
struct QuicConnectionClose {
    errcode: u32,
    frame: u32,
    phrase: [u8; 64],
}

/// Local `max_datagram_frame_size` advertised in transport parameters.
const MAX_DATAGRAM_FRAME_SIZE: u16 = 65527;
/// DATAGRAM frame overhead: 1-byte type plus a 2-byte length varint.
const DATAGRAM_FRAME_OVERHEAD: usize = 3;
/// Poll interval used to notice local shutdown while blocking in the kernel.
const READ_POLL: Duration = Duration::from_millis(500);
/// Bound on send calls so a wedged socket cannot block a runtime worker.
const SEND_TIMEOUT: Duration = Duration::from_secs(2);
/// Per-stream channel depth (chunks, not bytes).
const STREAM_QUEUE: usize = 64;
/// Datagram channel depth.
const DATAGRAM_QUEUE: usize = 128;
/// Receive buffer large enough for the largest UDP payload.
const RECV_BUFFER: usize = 65_535;

/// Environment override for the libquic shared object. Useful on hosts where
/// the library is not on the loader path and for the missing-library test.
pub const LIBQUIC_ENV: &str = "OZMA_KERNEL_QUIC_LIB";

type ClientHandshakeFn =
    unsafe extern "C" fn(c_int, *const c_char, *const c_char, *const c_char) -> c_int;
type ServerHandshakeFn =
    unsafe extern "C" fn(c_int, *const c_char, *const c_char, *const c_char) -> c_int;
type SendMsgFn = unsafe extern "C" fn(c_int, *const c_void, usize, i64, u32) -> isize;
type RecvMsgFn = unsafe extern "C" fn(c_int, *mut c_void, usize, *mut i64, *mut u32) -> isize;

/// The four libquic entry points used by this backend.
///
/// The `Library` field keeps the loaded object alive for as long as the
/// copied function pointers can be called.
pub struct LibQuic {
    _library: libloading::Library,
    client_handshake: ClientHandshakeFn,
    server_handshake: ServerHandshakeFn,
    sendmsg: SendMsgFn,
    recvmsg: RecvMsgFn,
}

impl fmt::Debug for LibQuic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("LibQuic").finish_non_exhaustive()
    }
}

impl LibQuic {
    /// Load libquic from the loader path, or from [`LIBQUIC_ENV`] when set.
    fn load() -> std::result::Result<Arc<Self>, QuicBackendError> {
        if let Some(path) = std::env::var_os(LIBQUIC_ENV) {
            return Self::load_from(Path::new(&path));
        }
        let mut attempts = Vec::new();
        for name in ["libquic.so.1", "libquic.so"] {
            match Self::load_from(Path::new(name)) {
                Ok(library) => return Ok(library),
                Err(error) => attempts.push(error.to_string()),
            }
        }
        Err(QuicBackendError::BackendUnavailable {
            backend: QuicBackendKind::Kernel,
            message: format!(
                "libquic could not be loaded (set {LIBQUIC_ENV} to an absolute path): {}",
                attempts.join("; ")
            ),
        })
    }

    fn load_from(path: &Path) -> std::result::Result<Arc<Self>, QuicBackendError> {
        // SAFETY: dlopen runs with a valid path and the handle is retained in
        // the returned struct. Symbols are copied into plain function
        // pointers while the library is alive.
        let library = unsafe { libloading::Library::new(path) };
        let library = library.map_err(|error| QuicBackendError::BackendUnavailable {
            backend: QuicBackendKind::Kernel,
            message: format!("failed to load libquic from {}: {error}", path.display()),
        })?;

        // SAFETY: the symbol names match `libquic/netinet/quic.h`, and each
        // signature is transcribed from that header.
        let (client_handshake, server_handshake, sendmsg, recvmsg) = unsafe {
            let client = *library
                .get::<ClientHandshakeFn>(b"quic_client_handshake\0")
                .map_err(|error| missing_symbol("quic_client_handshake", error))?;
            let server = *library
                .get::<ServerHandshakeFn>(b"quic_server_handshake\0")
                .map_err(|error| missing_symbol("quic_server_handshake", error))?;
            let send = *library
                .get::<SendMsgFn>(b"quic_sendmsg\0")
                .map_err(|error| missing_symbol("quic_sendmsg", error))?;
            let recv = *library
                .get::<RecvMsgFn>(b"quic_recvmsg\0")
                .map_err(|error| missing_symbol("quic_recvmsg", error))?;
            (client, server, send, recv)
        };

        Ok(Arc::new(Self {
            _library: library,
            client_handshake,
            server_handshake,
            sendmsg,
            recvmsg,
        }))
    }

    fn sendmsg(
        &self,
        socket: &Socket,
        data: &[u8],
        stream_id: i64,
        flags: u32,
    ) -> io::Result<usize> {
        let length = data.len();
        // SAFETY: `socket` owns a live fd; `data` is valid for `length` bytes
        // and libquic does not retain the pointer.
        let sent = unsafe {
            (self.sendmsg)(
                socket.as_raw_fd(),
                data.as_ptr().cast::<c_void>(),
                length,
                stream_id,
                flags,
            )
        };
        if sent < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(sent as usize)
        }
    }

    fn recvmsg(
        &self,
        socket: &Socket,
        buffer: &mut [u8],
        stream_id: &mut i64,
        flags: &mut u32,
    ) -> io::Result<usize> {
        // SAFETY: the fd is live, the buffer is valid for its length, and the
        // out-parameters point to initialized local storage.
        let received = unsafe {
            (self.recvmsg)(
                socket.as_raw_fd(),
                buffer.as_mut_ptr().cast::<c_void>(),
                buffer.len(),
                stream_id,
                flags,
            )
        };
        if received < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(received as usize)
        }
    }
}

fn missing_symbol(symbol: &str, error: libloading::Error) -> QuicBackendError {
    QuicBackendError::BackendUnavailable {
        backend: QuicBackendKind::Kernel,
        message: format!("libquic is missing symbol `{symbol}`: {error}"),
    }
}

/// True when `libquic` and all required symbols load.
pub fn libquic_available() -> bool {
    LibQuic::load().is_ok()
}

/// The Linux kernel QUIC backend.
pub struct KernelQuicBackend {
    probe: KernelQuicProbe,
    lib: Arc<LibQuic>,
}

impl fmt::Debug for KernelQuicBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KernelQuicBackend")
            .field("probe", &self.probe)
            .field("libquic", &"loaded")
            .finish()
    }
}

impl Clone for KernelQuicBackend {
    fn clone(&self) -> Self {
        Self {
            probe: self.probe.clone(),
            lib: Arc::clone(&self.lib),
        }
    }
}

impl KernelQuicBackend {
    /// Construct after verifying the kernel accepts a QUIC socket and libquic
    /// loads with every symbol the adapter needs.
    pub fn new() -> std::result::Result<Self, QuicBackendError> {
        Self::from_probe(KernelQuicProbe::detect())
    }

    /// Construct from an already-taken probe result.
    pub fn from_probe(probe: KernelQuicProbe) -> std::result::Result<Self, QuicBackendError> {
        probe.ensure_available()?;
        let lib = LibQuic::load()?;
        Ok(Self { probe, lib })
    }

    /// The probe that gated construction.
    pub const fn probe(&self) -> &KernelQuicProbe {
        &self.probe
    }

    /// True only for a backend whose socket probe and libquic load succeeded.
    pub const fn is_ready(&self) -> bool {
        true
    }
}

#[async_trait]
impl QuicBackend for KernelQuicBackend {
    fn kind(&self) -> QuicBackendKind {
        QuicBackendKind::Kernel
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
        let socket = new_quic_socket(addr)?;
        socket
            .set_reuse_address(true)
            .map_err(|error| transport_unavailable(format!("QUIC setsockopt failed: {error}")))?;
        socket.bind(&addr.into()).map_err(|error| {
            transport_unavailable(format!("failed to bind QUIC listener on {addr}: {error}"))
        })?;
        socket
            .listen(128)
            .map_err(|error| transport_unavailable(format!("QUIC listen failed: {error}")))?;
        socket
            .set_read_timeout(Some(READ_POLL))
            .map_err(|error| transport_unavailable(format!("QUIC setsockopt failed: {error}")))?;
        let local_addr = socket
            .local_addr()
            .map_err(|error| {
                transport_unavailable(format!("QUIC listener has no local address: {error}"))
            })?
            .as_socket()
            .ok_or_else(|| ApiError::internal("QUIC listener address is not IP"))?;
        let files = PemFiles::for_server(&certificate)?;
        tracing::debug!(
            %local_addr,
            datagram_limit = MAX_DATAGRAM_FRAME_SIZE,
            "bound kernel QUIC session listener"
        );
        Ok(Box::new(KernelListener {
            socket: Arc::new(socket),
            local_addr,
            certificate_der: certificate.certificate_der().to_vec(),
            alpn: config.alpn.clone(),
            handshake_timeout: config.handshake_timeout,
            transport_param: local_transport_param(config),
            files: Arc::new(files),
            lib: Arc::clone(&self.lib),
            closed: Arc::new(AtomicBool::new(false)),
        }))
    }

    async fn connect(
        &self,
        addr: SocketAddr,
        server_name: &str,
        certificate_der: &[u8],
        config: &QuicConfig,
    ) -> Result<Box<dyn QuicConnection>> {
        // libquic's x509 client helper has no trust-anchor or pin parameter.
        // Keep the contract explicit rather than pretending pinning happened.
        if !certificate_der.is_empty() {
            return Err(QuicBackendError::BackendUnavailable {
                backend: QuicBackendKind::Kernel,
                message: "kernel QUIC cannot enforce the supplied peer DER certificate pin; \
                         use the userspace backend"
                    .to_owned(),
            }
            .into());
        }
        let socket = new_quic_socket(addr)?;
        let bind_addr: SocketAddr = if addr.is_ipv4() {
            SocketAddr::from(([0u8; 4], 0))
        } else {
            SocketAddr::from(([0u16; 8], 0))
        };
        socket
            .bind(&bind_addr.into())
            .map_err(|error| transport_unavailable(format!("QUIC client bind failed: {error}")))?;
        socket.connect(&addr.into()).map_err(|error| {
            transport_unavailable(format!("QUIC connect to {addr} failed: {error}"))
        })?;
        let transport_param = local_transport_param(config);
        set_transport_param(&socket, &transport_param)?;
        socket
            .set_read_timeout(Some(config.handshake_timeout))
            .map_err(|error| transport_unavailable(format!("QUIC setsockopt failed: {error}")))?;
        socket
            .set_write_timeout(Some(SEND_TIMEOUT))
            .map_err(|error| transport_unavailable(format!("QUIC setsockopt failed: {error}")))?;

        let hostname = c_string(server_name, "server name")?;
        let alpns = alpn_string(&config.alpn)?;
        let lib = Arc::clone(&self.lib);
        let socket = run_handshake(socket, config.handshake_timeout, move |fd| {
            // SAFETY: `fd` is a live IPPROTO_QUIC socket for the duration of
            // the call; both CStrings outlive the closure.
            unsafe { (lib.client_handshake)(fd, ptr::null(), hostname.as_ptr(), alpns.as_ptr()) }
        })
        .await?;
        connection_from_socket(
            socket,
            addr,
            &config.alpn,
            local_transport_param(config),
            false,
            self.lib.clone(),
        )
    }
}

struct KernelListener {
    socket: Arc<Socket>,
    local_addr: SocketAddr,
    certificate_der: Vec<u8>,
    alpn: Vec<Vec<u8>>,
    handshake_timeout: Duration,
    transport_param: QuicTransportParam,
    files: Arc<PemFiles>,
    lib: Arc<LibQuic>,
    closed: Arc<AtomicBool>,
}

impl fmt::Debug for KernelListener {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KernelListener")
            .field("local_addr", &self.local_addr)
            .field("alpn", &self.alpn)
            .finish()
    }
}

#[async_trait]
impl QuicListener for KernelListener {
    fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.local_addr)
    }

    fn certificate_der(&self) -> &[u8] {
        &self.certificate_der
    }

    fn alpn(&self) -> &[Vec<u8>] {
        &self.alpn
    }

    async fn accept(&self) -> Result<Box<dyn QuicConnection>> {
        let socket = Arc::clone(&self.socket);
        let closed = Arc::clone(&self.closed);
        let wait = self.handshake_timeout;
        let deadline = Instant::now() + wait;
        let accepted = tokio::task::spawn_blocking(move || -> Result<(Socket, SocketAddr)> {
            loop {
                if closed.load(Ordering::SeqCst) {
                    return Err(transport_unavailable("QUIC listener is closed"));
                }
                match socket.accept() {
                    Ok((child, address)) => {
                        let address = address.as_socket().ok_or_else(|| {
                            ApiError::internal("accepted QUIC peer address is not IP")
                        })?;
                        return Ok((child, address));
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        if Instant::now() >= deadline {
                            return Err(timeout_error("accepting a kernel QUIC connection", wait));
                        }
                    }
                    Err(error) => {
                        return Err(transport_unavailable(format!(
                            "kernel QUIC accept failed: {error}"
                        )))
                    }
                }
            }
        })
        .await
        .map_err(|error| ApiError::internal(format!("QUIC accept task failed: {error}")))??;
        let (socket, remote) = accepted;

        socket
            .set_read_timeout(Some(self.handshake_timeout))
            .map_err(|error| transport_unavailable(format!("QUIC setsockopt failed: {error}")))?;
        socket
            .set_write_timeout(Some(SEND_TIMEOUT))
            .map_err(|error| transport_unavailable(format!("QUIC setsockopt failed: {error}")))?;
        set_transport_param(&socket, &self.transport_param)?;

        let files = Arc::clone(&self.files);
        let key = files.key_cstring()?;
        let cert = files.cert_cstring()?;
        let alpns = alpn_string(&self.alpn)?;
        let lib = Arc::clone(&self.lib);
        let socket = run_handshake(socket, self.handshake_timeout, move |fd| {
            // SAFETY: `fd` is a live accepted IPPROTO_QUIC socket; the key,
            // certificate, and ALPN CStrings outlive the call. Holding the
            // files guard keeps the PEM paths valid if the listener is dropped
            // while this blocking handshake finishes.
            let result =
                unsafe { (lib.server_handshake)(fd, key.as_ptr(), cert.as_ptr(), alpns.as_ptr()) };
            drop(files);
            result
        })
        .await?;
        connection_from_socket(
            socket,
            remote,
            &self.alpn,
            self.transport_param,
            true,
            self.lib.clone(),
        )
    }

    fn close(&self, _code: u32, _reason: &[u8]) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            // Wakes a blocking accept(2) on the next SO_RCVTIMEO tick.
            shutdown_socket(self.socket.as_raw_fd());
        }
    }
}

impl Drop for KernelListener {
    fn drop(&mut self) {
        self.close(0, b"listener dropped");
    }
}

/// Shared close state for one kernel connection.
struct CloseState {
    closed: AtomicBool,
    error: Mutex<Option<QuicConnectionError>>,
    notify: Notify,
}

impl CloseState {
    fn new() -> Self {
        Self {
            closed: AtomicBool::new(false),
            error: Mutex::new(None),
            notify: Notify::new(),
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn error(&self) -> QuicConnectionError {
        self.error
            .lock()
            .expect("QUIC close state poisoned")
            .clone()
            .unwrap_or(QuicConnectionError {
                reason: CloseReason::TransportError,
                message: "kernel QUIC connection closed".to_owned(),
            })
    }

    fn mark_local(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            *self.error.lock().expect("QUIC close state poisoned") = Some(QuicConnectionError {
                reason: CloseReason::LocalShutdown,
                message: "kernel QUIC connection closed locally".to_owned(),
            });
        }
        self.notify.notify_waiters();
    }

    fn mark_peer(&self, reason: CloseReason, message: String) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            *self.error.lock().expect("QUIC close state poisoned") =
                Some(QuicConnectionError { reason, message });
        }
        self.notify.notify_waiters();
    }

    async fn wait_closed(&self) -> QuicConnectionError {
        loop {
            let notified = self.notify.notified();
            if self.is_closed() {
                return self.error();
            }
            notified.await;
        }
    }
}

#[derive(Clone, Debug)]
struct StreamChunk {
    data: Bytes,
    fin: bool,
    reset: bool,
}

struct PendingStream {
    id: i64,
    recv: mpsc::Receiver<StreamChunk>,
}

#[derive(Default)]
struct PendingStreams {
    queue: Mutex<VecDeque<PendingStream>>,
    notify: Notify,
}

impl PendingStreams {
    fn push(&self, stream: PendingStream) {
        self.queue
            .lock()
            .expect("QUIC pending stream queue poisoned")
            .push_back(stream);
        self.notify.notify_waiters();
    }

    async fn accept(&self, state: &CloseState) -> Result<PendingStream> {
        loop {
            let notified = self.notify.notified();
            if let Some(stream) = self
                .queue
                .lock()
                .expect("QUIC pending stream queue poisoned")
                .pop_front()
            {
                return Ok(stream);
            }
            if state.is_closed() {
                return Err(transport_unavailable(format!(
                    "kernel QUIC connection closed while accepting a stream: {}",
                    state.error().message
                )));
            }
            notified.await;
        }
    }
}

type StreamSenders = Arc<Mutex<HashMap<i64, mpsc::Sender<StreamChunk>>>>;

struct KernelConnection {
    socket: Arc<Socket>,
    peer: SocketAddr,
    alpn: Vec<Vec<u8>>,
    state: Arc<CloseState>,
    senders: StreamSenders,
    incoming_bidi: Arc<PendingStreams>,
    incoming_uni: Arc<PendingStreams>,
    datagrams: tokio::sync::Mutex<mpsc::Receiver<Bytes>>,
    max_datagram_size: Option<usize>,
    lib: Arc<LibQuic>,
    reader: Mutex<Option<tokio::task::JoinHandle<()>>>,
    closed_sent: AtomicBool,
}

impl fmt::Debug for KernelConnection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KernelConnection")
            .field("remote_address", &self.peer)
            .field("alpn", &self.alpn)
            .field("max_datagram_size", &self.max_datagram_size)
            .finish()
    }
}

impl KernelConnection {
    fn check_open(&self) -> Result<()> {
        if self.state.is_closed() {
            return Err(transport_unavailable(format!(
                "kernel QUIC connection is closed: {}",
                self.state.error().message
            )));
        }
        Ok(())
    }

    fn open_stream(&self, uni: bool) -> Result<i64> {
        self.check_open()?;
        let mut info = QuicStreamInfo {
            stream_id: -1,
            stream_flags: if uni { MSG_QUIC_STREAM_UNI } else { 0 },
            reserved: 0,
        };
        let mut length = std::mem::size_of::<QuicStreamInfo>() as libc::socklen_t;
        // SAFETY: the fd is live and both pointers reference initialized
        // local storage of the advertised size.
        let result = unsafe {
            libc::getsockopt(
                self.socket.as_raw_fd(),
                KERNEL_QUIC_SOL,
                QUIC_SOCKOPT_STREAM_OPEN,
                (&mut info as *mut QuicStreamInfo).cast::<c_void>(),
                &mut length,
            )
        };
        if result != 0 {
            return Err(transport_unavailable(format!(
                "QUIC stream open failed: {}",
                io::Error::last_os_error()
            )));
        }
        if info.stream_id < 0 {
            return Err(ApiError::internal(
                "QUIC stream open returned no stream id".to_owned(),
            ));
        }
        Ok(info.stream_id)
    }

    fn register_stream(&self, id: i64) -> mpsc::Receiver<StreamChunk> {
        let (sender, receiver) = mpsc::channel(STREAM_QUEUE);
        self.senders
            .lock()
            .expect("QUIC stream sender map poisoned")
            .insert(id, sender);
        receiver
    }
}

#[async_trait]
impl QuicConnection for KernelConnection {
    fn alpn(&self) -> &[Vec<u8>] {
        &self.alpn
    }

    fn local_ip(&self) -> Option<std::net::IpAddr> {
        self.socket
            .local_addr()
            .ok()
            .and_then(|address| address.as_socket())
            .map(|address| address.ip())
    }

    fn remote_address(&self) -> SocketAddr {
        self.peer
    }

    async fn open_bi(&self) -> Result<(Box<dyn QuicSendStream>, Box<dyn QuicRecvStream>)> {
        let id = self.open_stream(false)?;
        let recv = self.register_stream(id);
        Ok((
            Box::new(KernelSendStream {
                socket: Arc::clone(&self.socket),
                lib: Arc::clone(&self.lib),
                state: Arc::clone(&self.state),
                stream_id: id,
                finished: false,
            }),
            Box::new(KernelRecvStream::new(Arc::clone(&self.state), recv)),
        ))
    }

    async fn accept_bi(&self) -> Result<(Box<dyn QuicSendStream>, Box<dyn QuicRecvStream>)> {
        let stream = self.incoming_bidi.accept(&self.state).await?;
        Ok((
            Box::new(KernelSendStream {
                socket: Arc::clone(&self.socket),
                lib: Arc::clone(&self.lib),
                state: Arc::clone(&self.state),
                stream_id: stream.id,
                finished: false,
            }),
            Box::new(KernelRecvStream::new(Arc::clone(&self.state), stream.recv)),
        ))
    }

    async fn open_uni(&self) -> Result<Box<dyn QuicSendStream>> {
        let id = self.open_stream(true)?;
        Ok(Box::new(KernelSendStream {
            socket: Arc::clone(&self.socket),
            lib: Arc::clone(&self.lib),
            state: Arc::clone(&self.state),
            stream_id: id,
            finished: false,
        }))
    }

    async fn accept_uni(&self) -> Result<Box<dyn QuicRecvStream>> {
        let stream = self.incoming_uni.accept(&self.state).await?;
        Ok(Box::new(KernelRecvStream::new(
            Arc::clone(&self.state),
            stream.recv,
        )))
    }

    fn send_datagram(&self, payload: Bytes) -> std::result::Result<(), QuicSendDatagramError> {
        if self.state.is_closed() {
            return Err(QuicSendDatagramError::ConnectionLost(
                self.state.error().reason,
            ));
        }
        let Some(maximum) = self.max_datagram_size else {
            return Err(QuicSendDatagramError::Unsupported);
        };
        if payload.len() > maximum {
            return Err(QuicSendDatagramError::TooLarge);
        }
        self.lib
            .sendmsg(&self.socket, &payload, -1, MSG_QUIC_DATAGRAM)
            .map_err(datagram_send_error)?;
        Ok(())
    }

    async fn recv_datagram(&self) -> std::result::Result<Bytes, QuicConnectionError> {
        if self.max_datagram_size.is_none() {
            return Err(self.state.wait_closed().await);
        }
        let mut datagrams = self.datagrams.lock().await;
        match datagrams.recv().await {
            Some(datagram) => Ok(datagram),
            None => Err(self.state.error()),
        }
    }

    fn max_datagram_size(&self) -> Option<usize> {
        self.max_datagram_size
    }

    fn close(&self, code: u32, reason: &[u8]) {
        if self.closed_sent.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut close = QuicConnectionClose {
            errcode: code,
            frame: 0,
            phrase: [0; 64],
        };
        let length = reason.len().min(close.phrase.len().saturating_sub(1));
        close.phrase[..length].copy_from_slice(&reason[..length]);
        // SAFETY: the fd is live and the option value is a correctly sized
        // `struct quic_connection_close`.
        unsafe {
            libc::setsockopt(
                self.socket.as_raw_fd(),
                KERNEL_QUIC_SOL,
                QUIC_SOCKOPT_CONNECTION_CLOSE,
                (&close as *const QuicConnectionClose).cast::<c_void>(),
                std::mem::size_of::<QuicConnectionClose>() as libc::socklen_t,
            );
        }
        self.state.mark_local();
        shutdown_socket(self.socket.as_raw_fd());
    }

    fn close_endpoint(&self, code: u32, reason: &[u8]) {
        self.close(code, reason);
    }

    fn is_closed(&self) -> bool {
        self.state.is_closed()
    }
}

impl Drop for KernelConnection {
    fn drop(&mut self) {
        self.close(0, b"connection dropped");
        shutdown_socket(self.socket.as_raw_fd());
        if let Some(reader) = self
            .reader
            .lock()
            .expect("QUIC reader handle poisoned")
            .take()
        {
            reader.abort();
        }
    }
}

struct KernelSendStream {
    socket: Arc<Socket>,
    lib: Arc<LibQuic>,
    state: Arc<CloseState>,
    stream_id: i64,
    finished: bool,
}

#[async_trait]
impl QuicSendStream for KernelSendStream {
    async fn write_all(&mut self, data: &[u8]) -> Result<()> {
        if self.finished {
            return Err(transport_unavailable("QUIC stream is already finished"));
        }
        if self.state.is_closed() {
            return Err(transport_unavailable(format!(
                "kernel QUIC connection is closed: {}",
                self.state.error().message
            )));
        }
        let socket = Arc::clone(&self.socket);
        let lib = Arc::clone(&self.lib);
        let stream_id = self.stream_id;
        let payload = data.to_vec();
        let state = Arc::clone(&self.state);
        tokio::task::spawn_blocking(move || -> io::Result<()> {
            let mut written = 0;
            let deadline = Instant::now() + SEND_TIMEOUT;
            while written < payload.len() {
                if state.is_closed() {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "QUIC connection closed",
                    ));
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "QUIC stream write timed out",
                    ));
                }
                match lib.sendmsg(&socket, &payload[written..], stream_id, 0) {
                    Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
                    Ok(sent) => written += sent,
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        // Flow control or the send buffer is full. The kernel
                        // idle timeout closes the socket if the peer stalls.
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        })
        .await
        .map_err(|error| ApiError::internal(format!("QUIC stream write task failed: {error}")))?
        .map_err(|error| transport_unavailable(format!("QUIC stream send failed: {error}")))
    }

    fn finish(&mut self) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        if self.state.is_closed() {
            return Err(transport_unavailable(format!(
                "kernel QUIC connection is closed: {}",
                self.state.error().message
            )));
        }
        self.lib
            .sendmsg(&self.socket, &[], self.stream_id, MSG_QUIC_STREAM_FIN)
            .map_err(|error| {
                transport_unavailable(format!("QUIC stream finish failed: {error}"))
            })?;
        self.finished = true;
        Ok(())
    }
}

struct KernelRecvStream {
    state: Arc<CloseState>,
    chunks: mpsc::Receiver<StreamChunk>,
    buffer: Vec<u8>,
    offset: usize,
    fin: bool,
}

impl KernelRecvStream {
    fn new(state: Arc<CloseState>, chunks: mpsc::Receiver<StreamChunk>) -> Self {
        Self {
            state,
            chunks,
            buffer: Vec::new(),
            offset: 0,
            fin: false,
        }
    }

    fn available(&self) -> usize {
        self.buffer.len() - self.offset
    }

    fn append(&mut self, data: &[u8]) {
        if self.offset > 0 && self.offset * 2 >= self.buffer.len() {
            self.buffer.drain(..self.offset);
            self.offset = 0;
        }
        self.buffer.extend_from_slice(data);
    }

    async fn next_chunk(&mut self) -> std::result::Result<(), QuicReadError> {
        match self.chunks.recv().await {
            Some(chunk) => {
                if chunk.reset {
                    return Err(QuicReadError::Reset);
                }
                self.append(&chunk.data);
                if chunk.fin {
                    self.fin = true;
                }
                Ok(())
            }
            None => {
                self.fin = true;
                if self.state.is_closed() {
                    let error = self.state.error();
                    if error.reason != CloseReason::PeerClosed {
                        return Err(QuicReadError::ConnectionLost(error.reason));
                    }
                }
                Ok(())
            }
        }
    }

    async fn fill(&mut self, wanted: usize) -> std::result::Result<(), QuicReadError> {
        while self.available() < wanted && !self.fin {
            self.next_chunk().await?;
        }
        Ok(())
    }
}

#[async_trait]
impl QuicRecvStream for KernelRecvStream {
    async fn read_exact(&mut self, output: &mut [u8]) -> std::result::Result<(), QuicReadError> {
        self.fill(output.len()).await?;
        if self.available() < output.len() {
            return Err(QuicReadError::FinishedEarly(self.available()));
        }
        output.copy_from_slice(&self.buffer[self.offset..self.offset + output.len()]);
        self.offset += output.len();
        Ok(())
    }

    async fn read_to_end(&mut self, limit: usize) -> std::result::Result<Vec<u8>, QuicReadError> {
        loop {
            if self.available() > limit {
                return Err(QuicReadError::TooLong);
            }
            if self.fin {
                break;
            }
            self.next_chunk().await?;
        }
        if self.available() > limit {
            return Err(QuicReadError::TooLong);
        }
        let payload = self.buffer[self.offset..].to_vec();
        self.offset = self.buffer.len();
        Ok(payload)
    }
}

fn connection_from_socket(
    socket: Socket,
    peer: SocketAddr,
    alpn: &[Vec<u8>],
    local_param: QuicTransportParam,
    is_server: bool,
    lib: Arc<LibQuic>,
) -> Result<Box<dyn QuicConnection>> {
    let socket = Arc::new(socket);
    socket
        .set_read_timeout(Some(READ_POLL))
        .map_err(|error| transport_unavailable(format!("QUIC setsockopt failed: {error}")))?;
    socket
        .set_write_timeout(Some(SEND_TIMEOUT))
        .map_err(|error| transport_unavailable(format!("QUIC setsockopt failed: {error}")))?;
    let max_datagram_size = peer_datagram_size(&socket, local_param);
    let state = Arc::new(CloseState::new());
    let senders: StreamSenders = Arc::new(Mutex::new(HashMap::new()));
    let incoming_bidi = Arc::new(PendingStreams::default());
    let incoming_uni = Arc::new(PendingStreams::default());
    let (datagram_sender, datagram_receiver) = mpsc::channel(DATAGRAM_QUEUE);

    let reader = tokio::task::spawn_blocking({
        let socket = Arc::clone(&socket);
        let state = Arc::clone(&state);
        let senders = Arc::clone(&senders);
        let incoming_bidi = Arc::clone(&incoming_bidi);
        let incoming_uni = Arc::clone(&incoming_uni);
        let lib = Arc::clone(&lib);
        move || {
            read_loop(
                &socket,
                &lib,
                &state,
                &senders,
                &incoming_bidi,
                &incoming_uni,
                &datagram_sender,
                is_server,
            );
        }
    });

    Ok(Box::new(KernelConnection {
        socket,
        peer,
        alpn: alpn.to_vec(),
        state,
        senders,
        incoming_bidi,
        incoming_uni,
        datagrams: tokio::sync::Mutex::new(datagram_receiver),
        max_datagram_size,
        lib,
        reader: Mutex::new(Some(reader)),
        closed_sent: AtomicBool::new(false),
    }))
}

#[allow(clippy::too_many_arguments)]
fn read_loop(
    socket: &Socket,
    lib: &LibQuic,
    state: &CloseState,
    senders: &StreamSenders,
    incoming_bidi: &PendingStreams,
    incoming_uni: &PendingStreams,
    datagrams: &mpsc::Sender<Bytes>,
    is_server: bool,
) {
    let mut buffer = vec![0u8; RECV_BUFFER];
    let mut finished = std::collections::HashSet::new();
    let peer_initiator_bit = if is_server { 0 } else { 1 };
    loop {
        if state.is_closed() {
            break;
        }
        let mut stream_id: i64 = -1;
        let mut flags: u32 = 0;
        let received = match lib.recvmsg(socket, &mut buffer, &mut stream_id, &mut flags) {
            Ok(received) => received,
            Err(error) => {
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) {
                    continue;
                }
                let reason = match error.raw_os_error() {
                    Some(libc::ECONNRESET | libc::EPIPE | libc::ENOTCONN) => {
                        CloseReason::PeerClosed
                    }
                    _ => CloseReason::TransportError,
                };
                state.mark_peer(reason, format!("kernel QUIC receive failed: {error}"));
                break;
            }
        };
        let data = Bytes::copy_from_slice(&buffer[..received]);
        if flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) as u32 != 0 {
            state.mark_peer(
                CloseReason::ProtocolError,
                "kernel QUIC frame or control message was truncated".to_owned(),
            );
            break;
        }
        if flags & MSG_QUIC_DATAGRAM != 0 {
            // DATAGRAM frames are unreliable by definition. Drop on overflow
            // rather than stall the sole socket reader (which also demuxes streams).
            let _ = datagrams.try_send(data);
            continue;
        }
        if flags & MSG_QUIC_NOTIFICATION != 0 {
            // Events (stream reset, idle timeout) are not subscribed; ignore.
            continue;
        }
        if stream_id < 0 || finished.contains(&stream_id) {
            // Non-stream control frame, or data after a FIN.
            continue;
        }
        let chunk = StreamChunk {
            data,
            fin: flags & MSG_QUIC_STREAM_FIN != 0,
            reset: false,
        };
        let existing = senders
            .lock()
            .expect("QUIC stream sender map poisoned")
            .get(&stream_id)
            .cloned();
        if let Some(sender) = existing {
            let is_fin = flags & MSG_QUIC_STREAM_FIN != 0;
            if sender.blocking_send(chunk).is_err() || is_fin {
                senders
                    .lock()
                    .expect("QUIC stream sender map poisoned")
                    .remove(&stream_id);
            }
            if is_fin {
                finished.insert(stream_id);
            }
            continue;
        }
        if stream_id & 1 != peer_initiator_bit {
            // Data on an unknown locally-initiated stream: the receive half was
            // already dropped. Nothing can consume it.
            continue;
        }
        let (sender, receiver) = mpsc::channel(STREAM_QUEUE);
        senders
            .lock()
            .expect("QUIC stream sender map poisoned")
            .insert(stream_id, sender.clone());
        let pending = if stream_id & 2 != 0 {
            incoming_uni
        } else {
            incoming_bidi
        };
        pending.push(PendingStream {
            id: stream_id,
            recv: receiver,
        });
        let is_fin = flags & MSG_QUIC_STREAM_FIN != 0;
        if sender.blocking_send(chunk).is_err() || is_fin {
            senders
                .lock()
                .expect("QUIC stream sender map poisoned")
                .remove(&stream_id);
        }
        if is_fin {
            finished.insert(stream_id);
        }
    }
    senders
        .lock()
        .expect("QUIC stream sender map poisoned")
        .clear();
    incoming_bidi
        .queue
        .lock()
        .expect("QUIC pending stream queue poisoned")
        .clear();
    incoming_uni
        .queue
        .lock()
        .expect("QUIC pending stream queue poisoned")
        .clear();
    incoming_bidi.notify.notify_waiters();
    incoming_uni.notify.notify_waiters();
    if !state.is_closed() {
        state.mark_peer(
            CloseReason::PeerClosed,
            "kernel QUIC reader stopped".to_owned(),
        );
    }
}

fn new_quic_socket(addr: SocketAddr) -> Result<Socket> {
    let domain = if addr.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    Socket::new(
        domain,
        Type::DGRAM,
        Some(Protocol::from(KERNEL_QUIC_IPPROTO)),
    )
    .map_err(|error| {
        transport_unavailable(format!(
            "socket(AF_INET, SOCK_DGRAM, IPPROTO_QUIC={KERNEL_QUIC_IPPROTO}) failed: {error}"
        ))
    })
}

fn local_transport_param(config: &QuicConfig) -> QuicTransportParam {
    QuicTransportParam {
        max_datagram_frame_size: MAX_DATAGRAM_FRAME_SIZE,
        max_idle_timeout: config.idle_timeout.as_micros().min(u32::MAX as u128) as u32,
        ..QuicTransportParam::default()
    }
}

fn set_transport_param(socket: &Socket, param: &QuicTransportParam) -> Result<()> {
    // SAFETY: the fd is live and `param` is a correctly sized
    // `struct quic_transport_param` valid for the duration of the call.
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            KERNEL_QUIC_SOL,
            QUIC_SOCKOPT_TRANSPORT_PARAM,
            (param as *const QuicTransportParam).cast::<c_void>(),
            std::mem::size_of::<QuicTransportParam>() as libc::socklen_t,
        )
    };
    if result != 0 {
        return Err(transport_unavailable(format!(
            "QUIC transport parameter setsockopt failed: {}",
            io::Error::last_os_error()
        )));
    }
    Ok(())
}

fn peer_datagram_size(socket: &Socket, local: QuicTransportParam) -> Option<usize> {
    let mut param = QuicTransportParam {
        remote: 1,
        ..QuicTransportParam::default()
    };
    let mut length = std::mem::size_of::<QuicTransportParam>() as libc::socklen_t;
    // SAFETY: the fd is live and the option buffer is correctly sized.
    let result = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            KERNEL_QUIC_SOL,
            QUIC_SOCKOPT_TRANSPORT_PARAM,
            (&mut param as *mut QuicTransportParam).cast::<c_void>(),
            &mut length,
        )
    };
    if result != 0 {
        tracing::debug!(
            "kernel QUIC peer transport parameters unavailable; datagrams disabled: {}",
            io::Error::last_os_error()
        );
        return None;
    }
    datagram_payload_capacity(param.max_datagram_frame_size, local.max_datagram_frame_size)
}

/// Peer frame size minus DATAGRAM frame overhead, capped by our own advertised
/// frame size. `None` when either side disabled datagrams.
fn datagram_payload_capacity(peer: u16, local: u16) -> Option<usize> {
    if peer == 0 || local == 0 {
        return None;
    }
    let frame = peer.min(local) as usize;
    frame
        .checked_sub(DATAGRAM_FRAME_OVERHEAD)
        .filter(|size| *size > 0)
}

fn shutdown_socket(fd: RawFd) {
    // SAFETY: `fd` belongs to a live `Socket` owned by the caller; shutdown on
    // an already-closed or unconnected socket only returns an error.
    unsafe {
        libc::shutdown(fd, libc::SHUT_RDWR);
    }
}

fn datagram_send_error(error: io::Error) -> QuicSendDatagramError {
    match error.raw_os_error() {
        Some(libc::EMSGSIZE) => QuicSendDatagramError::TooLarge,
        Some(libc::EINVAL) => QuicSendDatagramError::Unsupported,
        Some(libc::EAGAIN) => QuicSendDatagramError::WouldBlock,
        Some(libc::EPIPE | libc::ECONNRESET | libc::ENOTCONN) => {
            QuicSendDatagramError::ConnectionLost(CloseReason::PeerClosed)
        }
        _ => QuicSendDatagramError::Other(error.to_string()),
    }
}

async fn run_handshake<F>(socket: Socket, duration: Duration, handshake: F) -> Result<Socket>
where
    F: FnOnce(RawFd) -> c_int + Send + 'static,
{
    // libquic drives GnuTLS with blocking sendmsg/recvmsg (and poll on
    // EAGAIN), so a timed-out handshake cannot be cancelled directly. A dup of
    // the socket lets the timeout path shutdown the shared file description,
    // which wakes the blocked syscall and lets the blocking task exit.
    // SAFETY: `socket` owns a live fd and dup returns a new independent fd.
    let wake = unsafe { libc::dup(socket.as_raw_fd()) };
    let wake: Option<OwnedFd> = (wake >= 0).then(|| {
        // SAFETY: dup returned a fresh owned descriptor above.
        unsafe { OwnedFd::from_raw_fd(wake) }
    });
    let task = tokio::task::spawn_blocking(move || {
        let code = handshake(socket.as_raw_fd());
        (socket, code)
    });
    match tokio::time::timeout(duration, task).await {
        Ok(Ok((socket, 0))) => Ok(socket),
        Ok(Ok((_socket, code))) => {
            let errno = if code < 0 { -code } else { code };
            Err(transport_unavailable(format!(
                "libquic handshake failed: {}",
                io::Error::from_raw_os_error(errno)
            )))
        }
        Ok(Err(error)) => Err(ApiError::internal(format!(
            "libquic handshake task failed: {error}"
        ))),
        Err(_) => {
            if let Some(wake) = &wake {
                shutdown_socket(wake.as_raw_fd());
            }
            Err(timeout_error(
                "completing the kernel QUIC handshake",
                duration,
            ))
        }
    }
}

fn c_string(value: &str, what: &str) -> Result<CString> {
    CString::new(value)
        .map_err(|_| ApiError::invalid(format!("QUIC {what} contains an interior NUL byte")))
}

fn alpn_string(alpn: &[Vec<u8>]) -> Result<CString> {
    // libquic's quic_session_set_alpn() accepts a comma-separated string, has
    // room for five protocols, and rejects 64 bytes or more.
    if alpn.is_empty() || alpn.iter().any(Vec::is_empty) {
        return Err(ApiError::invalid(
            "at least one non-empty QUIC ALPN protocol is required",
        ));
    }
    if alpn.len() > 5 {
        return Err(ApiError::invalid(
            "libquic accepts at most five QUIC ALPN protocols",
        ));
    }
    let mut joined = Vec::new();
    for (index, protocol) in alpn.iter().enumerate() {
        if index > 0 {
            joined.push(b',');
        }
        joined.extend_from_slice(protocol);
    }
    if joined.len() >= 64 {
        return Err(ApiError::invalid(
            "the QUIC ALPN list must be shorter than 64 bytes for libquic",
        ));
    }
    CString::new(joined).map_err(|_| ApiError::invalid("QUIC ALPN contains an interior NUL byte"))
}

/// PEM identity files for libquic, removed when the guard drops.
struct PemFiles {
    directory: PathBuf,
    key: PathBuf,
    cert: PathBuf,
}

impl PemFiles {
    fn for_server(certificate: &SelfSignedCertificate) -> Result<Self> {
        let mut directory = std::env::temp_dir();
        directory.push(format!(
            "ozma-quic-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .map_err(|error| {
                ApiError::internal(format!("failed to create QUIC identity directory: {error}"))
            })?;
        let key = directory.join("identity.key");
        let cert = directory.join("identity.crt");
        let key_pem = certificate.key_pem()?;
        let cert_pem = certificate.certificate_pem()?;
        if let Err(error) = write_private(&key, key_pem.as_bytes())
            .and_then(|()| write_private(&cert, cert_pem.as_bytes()))
        {
            let _ = std::fs::remove_dir_all(&directory);
            return Err(ApiError::internal(format!(
                "failed to write the QUIC identity files: {error}"
            )));
        }
        Ok(Self {
            directory,
            key,
            cert,
        })
    }

    fn key_cstring(&self) -> Result<CString> {
        path_cstring(&self.key, "private key")
    }

    fn cert_cstring(&self) -> Result<CString> {
        path_cstring(&self.cert, "certificate")
    }
}

impl Drop for PemFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn unique_suffix() -> u128 {
    use std::sync::atomic::AtomicU64;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    nanos ^ ((count as u128) << 64)
}

fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(contents)?;
    file.flush()
}

fn path_cstring(path: &Path, what: &str) -> Result<CString> {
    use std::os::unix::ffi::OsStrExt;
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| ApiError::internal(format!("QUIC {what} path contains a NUL byte")))
}

impl SelfSignedCertificate {
    fn certificate_pem(&self) -> Result<String> {
        Ok(pem_encode("CERTIFICATE", self.certificate_der()))
    }

    fn key_pem(&self) -> Result<String> {
        use rustls::pki_types::PrivateKeyDer;
        let (label, der) = match self.key() {
            PrivateKeyDer::Pkcs8(key) => ("PRIVATE KEY", key.secret_pkcs8_der().to_vec()),
            PrivateKeyDer::Sec1(key) => ("EC PRIVATE KEY", key.secret_sec1_der().to_vec()),
            PrivateKeyDer::Pkcs1(key) => ("RSA PRIVATE KEY", key.secret_pkcs1_der().to_vec()),
            _ => {
                return Err(ApiError::internal(
                    "unsupported QUIC private key encoding for libquic".to_owned(),
                ))
            }
        };
        Ok(pem_encode(label, &der))
    }
}

fn pem_encode(label: &str, der: &[u8]) -> String {
    let encoded = base64_encode(der);
    let mut pem = String::with_capacity(encoded.len() + 64);
    pem.push_str("-----BEGIN ");
    pem.push_str(label);
    pem.push_str("-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        // Base64 is ASCII, so this cannot fail.
        pem.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        pem.push('\n');
    }
    pem.push_str("-----END ");
    pem.push_str(label);
    pem.push_str("-----\n");
    pem
}

fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        output.push(ALPHABET[(first >> 2) as usize] as char);
        output.push(ALPHABET[(((first & 0x03) << 4) | (second >> 4)) as usize] as char);
        output.push(if chunk.len() > 1 {
            ALPHABET[(((second & 0x0f) << 2) | (third >> 6)) as usize] as char
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            ALPHABET[(third & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uapi_constants_match_linux_quic_h() {
        assert_eq!(KERNEL_QUIC_IPPROTO, 261);
        assert_eq!(KERNEL_QUIC_SOL, 288);
        assert_eq!(QUIC_STREAM_INFO, 0);
        assert_eq!(QUIC_SOCKOPT_STREAM_OPEN, 1);
        assert_eq!(QUIC_SOCKOPT_CONNECTION_CLOSE, 5);
        assert_eq!(QUIC_SOCKOPT_TRANSPORT_PARAM, 8);
        assert_eq!(MSG_QUIC_STREAM_NEW, libc::MSG_SYN as u32);
        assert_eq!(MSG_QUIC_STREAM_FIN, libc::MSG_FIN as u32);
        assert_eq!(MSG_QUIC_STREAM_UNI, libc::MSG_CONFIRM as u32);
        assert_eq!(MSG_QUIC_STREAM_DONTWAIT, libc::MSG_EOR as u32);
        assert_eq!(MSG_QUIC_STREAM_SNDBLOCK, libc::MSG_ERRQUEUE as u32);
        assert_eq!(MSG_QUIC_DATAGRAM, libc::MSG_RST as u32);
        assert_eq!(MSG_QUIC_NOTIFICATION, libc::MSG_MORE as u32);
    }

    #[test]
    fn cmsg_layout_matches_the_kernel_abi() {
        assert_eq!(std::mem::size_of::<QuicStreamInfo>(), 16);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::align_of::<QuicStreamInfo>(), 8);
        assert_eq!(std::mem::offset_of!(QuicStreamInfo, stream_id), 0);
        assert_eq!(std::mem::offset_of!(QuicStreamInfo, stream_flags), 8);
        assert_eq!(std::mem::offset_of!(QuicStreamInfo, reserved), 12);

        let length = std::mem::size_of::<QuicStreamInfo>() as u32;
        // SAFETY: CMSG_LEN/CMSG_SPACE are pure layout helpers on Linux; they
        // do not dereference a pointer.
        let (cmsg_len, cmsg_space, header_len) = unsafe {
            (
                libc::CMSG_LEN(length),
                libc::CMSG_SPACE(length),
                libc::CMSG_LEN(0),
            )
        };
        assert_eq!(header_len as usize, std::mem::size_of::<libc::cmsghdr>());
        assert_eq!(cmsg_len, header_len + length);
        assert!(cmsg_space >= cmsg_len);
        assert_eq!(cmsg_space % std::mem::align_of::<libc::cmsghdr>() as u32, 0);
    }

    #[test]
    fn transport_param_layout_matches_the_kernel_abi() {
        assert_eq!(std::mem::size_of::<QuicTransportParam>(), 56);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::align_of::<QuicTransportParam>(), 8);
        assert_eq!(std::mem::offset_of!(QuicTransportParam, remote), 0);
        assert_eq!(
            std::mem::offset_of!(QuicTransportParam, max_datagram_frame_size),
            8
        );
        assert_eq!(
            std::mem::offset_of!(QuicTransportParam, max_udp_payload_size),
            10
        );
        assert_eq!(
            std::mem::offset_of!(QuicTransportParam, max_idle_timeout),
            12
        );
        assert_eq!(
            std::mem::offset_of!(QuicTransportParam, max_streams_bidi),
            20
        );
        assert_eq!(
            std::mem::offset_of!(QuicTransportParam, max_streams_uni),
            22
        );
        assert_eq!(std::mem::offset_of!(QuicTransportParam, max_data), 24);
        assert_eq!(
            std::mem::offset_of!(QuicTransportParam, max_stream_data_uni),
            48
        );
    }

    #[test]
    fn missing_libquic_is_a_typed_backend_error() {
        let error = LibQuic::load_from(Path::new("/nonexistent/ozma-libquic.so"))
            .expect_err("a missing library must not load");
        match error {
            QuicBackendError::BackendUnavailable { backend, message } => {
                assert_eq!(backend, QuicBackendKind::Kernel);
                assert!(message.contains("libquic"), "{message}");
            }
            other => panic!("expected BackendUnavailable, got {other:?}"),
        }
    }

    #[test]
    fn pem_encoding_round_trips_known_bytes() {
        let pem = pem_encode("CERTIFICATE", b"ozma");
        assert_eq!(
            pem,
            "-----BEGIN CERTIFICATE-----\nb3ptYQ==\n-----END CERTIFICATE-----\n"
        );
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn datagram_capacity_accounts_for_frame_overhead() {
        assert_eq!(datagram_payload_capacity(1200, 65527), Some(1197));
        assert_eq!(datagram_payload_capacity(65527, 1200), Some(1197));
        assert_eq!(datagram_payload_capacity(0, 1200), None);
        assert_eq!(datagram_payload_capacity(1200, 0), None);
        assert_eq!(datagram_payload_capacity(3, 1200), None);
    }

    #[test]
    fn pem_files_are_private_and_cleaned_up() {
        use std::os::unix::fs::PermissionsExt;
        let certificate = SelfSignedCertificate::generate(&["localhost".to_owned()]).unwrap();
        let files = PemFiles::for_server(&certificate).unwrap();
        let mode = std::fs::metadata(&files.key).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let directory = files.directory.clone();
        assert!(directory.is_dir());
        drop(files);
        assert!(!directory.exists());
    }

    #[test]
    fn c_strings_reject_interior_nul() {
        assert!(c_string("localhost", "host").is_ok());
        assert!(c_string("bad\0host", "host").is_err());
    }

    #[test]
    fn alpn_join_is_comma_separated() {
        let joined = alpn_string(&[b"ozma/1".to_vec(), b"h3".to_vec()]).unwrap();
        assert_eq!(joined.to_str().unwrap(), "ozma/1,h3");
        assert_eq!(alpn_string(&[vec![0xff]]).unwrap().as_bytes(), &[0xff]);
        assert!(alpn_string(&vec![b"a".to_vec(); 6]).is_err());
        assert!(alpn_string(&[vec![b'a'; 64]]).is_err());
        assert!(alpn_string(&[]).is_err());
        assert!(alpn_string(&[Vec::new()]).is_err());
    }
}
