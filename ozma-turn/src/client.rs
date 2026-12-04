// SPDX-License-Identifier: AGPL-3.0-only
//! Native TURN client: allocation, permissions, channel binding, refresh and
//! relayed datagrams.
//!
//! The client speaks RFC 5766/8656 over UDP, and (behind features) over TCP or
//! TLS. It implements the long-term credential mechanism with MESSAGE-INTEGRITY
//! and transparently retries 401/438 challenges. Credentials are held in memory
//! only and never appear in `Debug` output or logs.

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use rand::RngCore;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::{lookup_host, TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::task::{AbortHandle, JoinHandle};
use tracing::{debug, trace, warn};

use crate::crypto::long_term_key;
use crate::error::{Result, TurnError};
use crate::message::{
    attr, encode_channel_data, parse_channel_data, Attribute, Class, IntegrityProfile, Message,
    Method, TRANSACTION_ID_LEN,
};
use crate::server::{TurnCredentials, TurnServer, TurnTransport};

/// Default requested allocation lifetime.
pub const DEFAULT_LIFETIME: Duration = Duration::from_secs(600);
/// TURN permission lifetime (RFC 5766 section 8).
pub const PERMISSION_LIFETIME: Duration = Duration::from_secs(300);
/// TURN channel lifetime (RFC 5766 section 11).
pub const CHANNEL_LIFETIME: Duration = Duration::from_secs(600);
/// First channel number allocated by the client.
const FIRST_CHANNEL: u16 = 0x4000;
const LAST_CHANNEL: u16 = 0x7FFF;

/// Client tuning for allocation and retransmission.
#[derive(Clone, Debug)]
pub struct TurnConfig {
    /// Time to wait for one response before retransmitting a request.
    pub request_timeout: Duration,
    /// STUN-level retransmissions per request.
    pub request_retries: u32,
    /// Lifetime requested in Allocate and Refresh.
    pub lifetime: Duration,
    /// Refresh this long before the allocation expires.
    pub refresh_margin: Duration,
    /// Run a background refresh task. Disable for one-shot tests or callers
    /// that refresh explicitly.
    pub auto_refresh: bool,
    /// Message-integrity profile used for authenticated requests.
    ///
    /// [`IntegrityProfile::Sha1`] is the default coturn-compatible profile.
    /// [`IntegrityProfile::Sha256`] is explicit and only works with a server
    /// that implements RFC 8489 MESSAGE-INTEGRITY-SHA256.
    pub integrity_profile: IntegrityProfile,
    /// DER-encoded trust anchor for TURN over TLS.
    ///
    /// When set, this replaces the system/webpki roots so a private CA can be
    /// validated without disabling certificate verification. `None` uses the
    /// public roots. The value is runtime-only and never serialized.
    pub tls_root_ca_der: Option<Vec<u8>>,
}

impl Default for TurnConfig {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(3),
            request_retries: 2,
            lifetime: DEFAULT_LIFETIME,
            refresh_margin: Duration::from_secs(60),
            auto_refresh: true,
            integrity_profile: IntegrityProfile::Sha1,
            tls_root_ca_der: None,
        }
    }
}

impl TurnConfig {
    /// Set the per-request response timeout.
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Set the retransmission count.
    pub fn with_request_retries(mut self, retries: u32) -> Self {
        self.request_retries = retries;
        self
    }

    /// Set the requested allocation lifetime.
    pub fn with_lifetime(mut self, lifetime: Duration) -> Self {
        self.lifetime = lifetime;
        self
    }

    /// Set how early the background task refreshes.
    pub fn with_refresh_margin(mut self, margin: Duration) -> Self {
        self.refresh_margin = margin;
        self
    }

    /// Disable the background refresh task.
    pub fn without_auto_refresh(mut self) -> Self {
        self.auto_refresh = false;
        self
    }

    /// Select the message-integrity profile.
    ///
    /// Keep [`IntegrityProfile::Sha1`] for coturn. Ask for
    /// [`IntegrityProfile::Sha256`] only when the server is known to implement
    /// RFC 8489 MESSAGE-INTEGRITY-SHA256; a SHA-1-only server produces
    /// [`TurnError::UnsupportedIntegrityProfile`] instead of a silent fallback.
    pub fn with_integrity_profile(mut self, profile: IntegrityProfile) -> Self {
        self.integrity_profile = profile;
        self
    }

    /// Trust a private CA for TURN over TLS instead of the public roots.
    ///
    /// `ca_der` must be a DER-encoded X.509 certificate. Certificate
    /// verification (name, validity and chain) stays enabled.
    pub fn with_tls_root_ca_der(mut self, ca_der: impl Into<Vec<u8>>) -> Self {
        self.tls_root_ca_der = Some(ca_der.into());
        self
    }
}

/// One datagram received through the relay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnDatagram {
    /// Peer address that sent the datagram.
    pub peer: SocketAddr,
    /// Relayed payload.
    pub data: Vec<u8>,
}

/// A live TURN allocation.
///
/// Dropping the allocation releases it best-effort (Refresh LIFETIME=0) and
/// stops the refresh task. Call [`TurnAllocation::close`] when the caller can
/// await the release. `Debug` never prints credentials.
pub struct TurnAllocation {
    inner: Arc<AllocationInner>,
    refresh_task: Option<JoinHandle<()>>,
}

impl fmt::Debug for TurnAllocation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TurnAllocation")
            .field("server", &self.inner.core.server.authority())
            .field("transport", &self.inner.core.transport)
            .field("relay_addr", &self.inner.relay_addr)
            .field("mapped_addr", &self.inner.mapped_addr)
            .field("lifetime", &self.lifetime())
            .field("permissions", &self.permissions())
            .finish()
    }
}

impl TurnAllocation {
    /// The relayed transport address a peer can send to.
    pub fn relay_addr(&self) -> SocketAddr {
        self.inner.relay_addr
    }

    /// The client's address as observed by the TURN server.
    pub fn mapped_addr(&self) -> SocketAddr {
        self.inner.mapped_addr
    }

    /// The server that granted this allocation.
    pub fn server(&self) -> &TurnServer {
        &self.inner.core.server
    }

    /// The client-to-server transport.
    pub fn transport(&self) -> TurnTransport {
        self.inner.core.transport
    }

    /// When the allocation expires locally.
    pub fn expires_at(&self) -> Instant {
        *lock(&self.inner.expires_at)
    }

    /// Current granted lifetime.
    pub fn lifetime(&self) -> Duration {
        *lock(&self.inner.lifetime)
    }

    /// True once the allocation was released or its lifetime elapsed.
    pub fn is_expired(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire) || Instant::now() >= self.expires_at()
    }

    /// Installed permissions, including ones past their local expiry.
    pub fn permissions(&self) -> Vec<IpAddr> {
        lock(&self.inner.permissions).keys().copied().collect()
    }

    /// Bound channels as `(channel, peer)` pairs.
    pub fn channels(&self) -> Vec<(u16, SocketAddr)> {
        lock(&self.inner.channels)
            .by_number
            .iter()
            .map(|(channel, binding)| (*channel, binding.peer))
            .collect()
    }

    /// Refresh the allocation with the configured lifetime.
    pub async fn refresh(&self) -> Result<()> {
        let seconds = self
            .inner
            .core
            .config
            .lifetime
            .as_secs()
            .min(u32::MAX as u64) as u32;
        self.inner.refresh(seconds).await.map(|_| ())
    }

    /// Create or refresh a permission for a peer address.
    pub async fn create_permission(&self, peer: SocketAddr) -> Result<()> {
        self.inner.create_permission(peer).await
    }

    /// Create or refresh a permission for every port on `ip`.
    ///
    /// TURN permissions are keyed by IP (RFC 5766 section 8), so a listener
    /// that accepts relayed peers from another TURN server authorizes that
    /// server's relay IP, not one guessed port.
    pub async fn create_permission_ip(&self, ip: IpAddr) -> Result<()> {
        self.inner.create_permission(SocketAddr::new(ip, 0)).await
    }

    /// Bind a channel number to a peer, returning the channel.
    pub async fn channel_bind(&self, peer: SocketAddr) -> Result<u16> {
        self.inner.channel_bind(peer).await
    }

    /// Send a relayed datagram using ChannelData when bound, otherwise a Send
    /// indication. A missing or expired permission is created first.
    pub async fn send_to(&self, peer: SocketAddr, data: &[u8]) -> Result<()> {
        self.inner.send_to(peer, data).await
    }

    /// Receive one relayed datagram.
    pub async fn recv(&mut self) -> Option<TurnDatagram> {
        let inner = Arc::clone(&self.inner);
        std::future::poll_fn(move |cx| lock(&inner.incoming).poll_recv(cx)).await
    }

    /// Poll one relayed datagram without an async lock.
    ///
    /// This is the receive seam used by socket adapters (for example a QUIC
    /// `AsyncUdpSocket`) whose `poll_recv` cannot await.
    pub fn poll_datagram(&self, cx: &mut Context<'_>) -> Poll<Option<TurnDatagram>> {
        lock(&self.inner.incoming).poll_recv(cx)
    }

    /// Try to receive without waiting.
    pub fn try_recv(&self) -> Option<TurnDatagram> {
        lock(&self.inner.incoming).try_recv().ok()
    }

    /// Release the allocation explicitly, awaiting the server response.
    pub async fn close(self) -> Result<()> {
        if let Some(task) = &self.refresh_task {
            task.abort();
        }
        self.inner.closed.store(true, Ordering::Release);
        *lock(&self.inner.expires_at) = Instant::now();
        let result = self.inner.core.release().await;
        self.inner.core.reader_abort.abort();
        result
    }
}

impl Drop for TurnAllocation {
    fn drop(&mut self) {
        if let Some(task) = &self.refresh_task {
            task.abort();
        }
        if self.inner.closed.swap(true, Ordering::AcqRel) {
            self.inner.core.reader_abort.abort();
            return;
        }
        let core = Arc::clone(&self.inner.core);
        let reader = core.reader_abort.clone();
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                let _ = core.release().await;
                reader.abort();
            });
        } else {
            reader.abort();
        }
    }
}

/// TURN client entry point.
#[derive(Clone, Copy, Debug, Default)]
pub struct TurnClient;

impl TurnClient {
    /// Allocate a relay on `server` with long-term `credentials`.
    pub async fn allocate(
        server: &TurnServer,
        credentials: &TurnCredentials,
        transport: TurnTransport,
    ) -> Result<TurnAllocation> {
        Self::allocate_with_config(server, credentials, transport, TurnConfig::default()).await
    }

    /// Allocate with explicit tuning.
    pub async fn allocate_with_config(
        server: &TurnServer,
        credentials: &TurnCredentials,
        transport: TurnTransport,
        config: TurnConfig,
    ) -> Result<TurnAllocation> {
        credentials.validate()?;
        let lifetime_seconds = config.lifetime.as_secs().min(u32::MAX as u64) as u32;
        let auto_refresh = config.auto_refresh;
        let (core, incoming) = ClientCore::connect(server, credentials, transport, config).await?;
        let received = core
            .request(Method::Allocate, 2, |_| {
                vec![
                    Attribute::requested_transport_udp(),
                    Attribute::lifetime(lifetime_seconds),
                ]
            })
            .await?;

        let relay_addr = received
            .message
            .attribute(attr::XOR_RELAYED_ADDRESS)
            .and_then(|attribute| attribute.parse_xor_address(&received.message.transaction_id))
            .or_else(|| {
                received
                    .message
                    .attribute(attr::MAPPED_ADDRESS)
                    .and_then(Attribute::parse_mapped_address)
            })
            .ok_or_else(|| {
                TurnError::Protocol("Allocate response has no relayed address".to_string())
            })?;
        let mapped_addr = received
            .message
            .attribute(attr::XOR_MAPPED_ADDRESS)
            .and_then(|attribute| attribute.parse_xor_address(&received.message.transaction_id))
            .or_else(|| {
                received
                    .message
                    .attribute(attr::MAPPED_ADDRESS)
                    .and_then(Attribute::parse_mapped_address)
            })
            .unwrap_or(relay_addr);
        let granted = received
            .message
            .attribute(attr::LIFETIME)
            .and_then(Attribute::as_u32)
            .unwrap_or(lifetime_seconds);
        let lifetime = Duration::from_secs(u64::from(granted));

        let inner = Arc::new(AllocationInner {
            core: Arc::new(core),
            relay_addr,
            mapped_addr,
            lifetime: StdMutex::new(lifetime),
            expires_at: StdMutex::new(Instant::now() + lifetime),
            permissions: StdMutex::new(HashMap::new()),
            channels: StdMutex::new(ChannelState::default()),
            bind_lock: Mutex::new(()),
            incoming: StdMutex::new(incoming),
            closed: AtomicBool::new(granted == 0),
        });
        let refresh_task = if auto_refresh {
            Some(spawn_refresh(Arc::downgrade(&inner)))
        } else {
            None
        };
        Ok(TurnAllocation {
            inner,
            refresh_task,
        })
    }
}

#[derive(Debug)]
struct Received {
    message: Message,
    raw: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
struct AuthState {
    realm: Option<String>,
    nonce: Option<String>,
}

struct ClientCore {
    server: TurnServer,
    transport: TurnTransport,
    credentials: TurnCredentials,
    config: TurnConfig,
    io: Io,
    dispatcher: Arc<Dispatcher>,
    auth: Mutex<AuthState>,
    reader_abort: AbortHandle,
}

impl Drop for ClientCore {
    fn drop(&mut self) {
        self.reader_abort.abort();
    }
}

impl ClientCore {
    async fn connect(
        server: &TurnServer,
        credentials: &TurnCredentials,
        transport: TurnTransport,
        config: TurnConfig,
    ) -> Result<(Self, mpsc::UnboundedReceiver<TurnDatagram>)> {
        let address = resolve(&server.authority()).await?;
        let (incoming_tx, incoming) = mpsc::unbounded_channel();
        let dispatcher = Arc::new(Dispatcher::new(incoming_tx));

        let (io, reader_abort) = match transport {
            TurnTransport::Udp => {
                let bind = if address.is_ipv4() {
                    "0.0.0.0:0"
                } else {
                    "[::]:0"
                };
                let socket = Arc::new(UdpSocket::bind(bind).await?);
                socket.connect(address).await?;
                let abort = spawn_udp_reader(Arc::clone(&socket), Arc::clone(&dispatcher));
                (Io::Udp(socket), abort)
            }
            TurnTransport::Tcp => {
                #[cfg(feature = "tcp")]
                {
                    let stream = TcpStream::connect(address).await?;
                    let (io, abort) = stream_io(Box::new(stream), Arc::clone(&dispatcher));
                    (io, abort)
                }
                #[cfg(not(feature = "tcp"))]
                {
                    return Err(TurnError::UnsupportedTransport("tcp"));
                }
            }
            TurnTransport::Tls => {
                #[cfg(feature = "tls")]
                {
                    let stream =
                        connect_tls(server, address, config.tls_root_ca_der.as_deref()).await?;
                    let (io, abort) = stream_io(stream, Arc::clone(&dispatcher));
                    (io, abort)
                }
                #[cfg(not(feature = "tls"))]
                {
                    return Err(TurnError::UnsupportedTransport("tls"));
                }
            }
        };

        Ok((
            Self {
                server: server.clone(),
                transport,
                credentials: credentials.clone(),
                config,
                io,
                dispatcher,
                auth: Mutex::new(AuthState::default()),
                reader_abort,
            },
            incoming,
        ))
    }

    async fn request<F>(
        &self,
        method: Method,
        max_challenges: u32,
        build_attributes: F,
    ) -> Result<Received>
    where
        F: Fn(&[u8; TRANSACTION_ID_LEN]) -> Vec<Attribute>,
    {
        let mut challenges = 0;
        let profile = self.config.integrity_profile;
        loop {
            let auth = self.auth.lock().await.clone();
            let authenticated = auth.realm.is_some() && auth.nonce.is_some();
            let transaction_id = random_transaction_id();
            let mut message = Message::request(method, transaction_id);
            message.attributes = build_attributes(&transaction_id);
            let key = if let (Some(realm), Some(nonce)) = (&auth.realm, &auth.nonce) {
                message.attributes.push(Attribute::text(
                    attr::USERNAME,
                    self.credentials.username.as_str(),
                ));
                message.attributes.push(Attribute::text(attr::REALM, realm));
                message.attributes.push(Attribute::text(attr::NONCE, nonce));
                Some(long_term_key(
                    &self.credentials.username,
                    realm,
                    &self.credentials.password,
                ))
            } else {
                None
            };
            let encoded = match &key {
                Some(key) => message.encode_with_integrity_profile(key, profile),
                None => message.encode(),
            };
            trace!(
                method = ?method,
                authenticated,
                bytes = encoded.len(),
                "sending TURN request"
            );
            let received = self
                .transact(
                    &encoded,
                    &message.transaction_id,
                    self.config.request_retries,
                )
                .await?;
            if received.message.attribute(attr::FINGERPRINT).is_some()
                && !Message::verify_fingerprint(&received.raw)
            {
                return Err(TurnError::Protocol(
                    "TURN response has an invalid FINGERPRINT".to_string(),
                ));
            }
            match received.message.class {
                Class::Success => {
                    if let Some(key) = &key {
                        if !Message::verify_integrity_profile(&received.raw, key, profile) {
                            if profile == IntegrityProfile::Sha256
                                && Message::verify_integrity(&received.raw, key)
                            {
                                return Err(TurnError::UnsupportedIntegrityProfile {
                                    offered: IntegrityProfile::Sha1,
                                });
                            }
                            return Err(TurnError::Protocol(format!(
                                "TURN success response is missing a valid {}",
                                match profile {
                                    IntegrityProfile::Sha1 => "MESSAGE-INTEGRITY",
                                    IntegrityProfile::Sha256 => "MESSAGE-INTEGRITY-SHA256",
                                }
                            )));
                        }
                    }
                    return Ok(received);
                }
                Class::Error => {
                    let code = received.message.error_code().map(|(code, _)| code);
                    if profile == IntegrityProfile::Sha256 && code == Some(420) {
                        return Err(TurnError::UnsupportedIntegrityProfile {
                            offered: IntegrityProfile::Sha1,
                        });
                    }
                    if matches!(code, Some(401) | Some(438)) && challenges < max_challenges {
                        let mut state = self.auth.lock().await;
                        if let Some(nonce) = received
                            .message
                            .attribute(attr::NONCE)
                            .and_then(Attribute::as_str)
                        {
                            state.nonce = Some(nonce.to_string());
                        }
                        if let Some(realm) = received
                            .message
                            .attribute(attr::REALM)
                            .and_then(Attribute::as_str)
                        {
                            state.realm = Some(realm.to_string());
                        }
                        drop(state);
                        challenges += 1;
                        debug!(
                            code = code.unwrap_or_default(),
                            "retrying TURN request after a challenge"
                        );
                        continue;
                    }
                    return Err(TurnError::from_response(&received.message));
                }
                other => {
                    return Err(TurnError::Protocol(format!(
                        "expected a TURN success or error response, got {other:?}"
                    )))
                }
            }
        }
    }

    async fn transact(
        &self,
        encoded: &[u8],
        transaction_id: &[u8; TRANSACTION_ID_LEN],
        retries: u32,
    ) -> Result<Received> {
        let mut last_error = TurnError::Timeout;
        for attempt in 0..=retries {
            let (sender, receiver) = oneshot::channel();
            {
                let mut pending = self.dispatcher.pending.lock().await;
                if pending.insert(*transaction_id, sender).is_some() {
                    return Err(TurnError::Protocol(
                        "duplicate STUN transaction id".to_string(),
                    ));
                }
            }
            if let Err(error) = self.io.send(encoded).await {
                self.dispatcher.pending.lock().await.remove(transaction_id);
                return Err(TurnError::Io(error));
            }
            match tokio::time::timeout(self.config.request_timeout, receiver).await {
                Ok(Ok(received)) => return Ok(received),
                Ok(Err(_)) => {
                    self.dispatcher.pending.lock().await.remove(transaction_id);
                    return Err(TurnError::Io(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "TURN reader stopped",
                    )));
                }
                Err(_) => {
                    self.dispatcher.pending.lock().await.remove(transaction_id);
                    trace!(
                        transaction = %hex_id(transaction_id),
                        attempt,
                        "TURN request timed out"
                    );
                    last_error = TurnError::Timeout;
                }
            }
        }
        Err(last_error)
    }

    async fn send_indication(&self, method: Method, attributes: Vec<Attribute>) -> Result<()> {
        let mut message = Message::indication(method, random_transaction_id());
        message.attributes = attributes;
        self.io.send(&message.encode()).await.map_err(TurnError::Io)
    }

    async fn release(&self) -> Result<()> {
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            self.request(Method::Refresh, 1, |_| vec![Attribute::lifetime(0)]),
        )
        .await;
        match result {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => Err(error),
            // A release is best-effort; a server that has already forgotten the
            // allocation must not make `close` fail.
            Err(_) => Ok(()),
        }
    }
}

struct AllocationInner {
    core: Arc<ClientCore>,
    relay_addr: SocketAddr,
    mapped_addr: SocketAddr,
    lifetime: StdMutex<Duration>,
    expires_at: StdMutex<Instant>,
    permissions: StdMutex<HashMap<IpAddr, Instant>>,
    channels: StdMutex<ChannelState>,
    bind_lock: Mutex<()>,
    incoming: StdMutex<mpsc::UnboundedReceiver<TurnDatagram>>,
    closed: AtomicBool,
}

impl AllocationInner {
    async fn refresh(&self, seconds: u32) -> Result<Duration> {
        let received = self
            .core
            .request(Method::Refresh, 2, |_| vec![Attribute::lifetime(seconds)])
            .await?;
        let granted = received
            .message
            .attribute(attr::LIFETIME)
            .and_then(Attribute::as_u32)
            .unwrap_or(seconds);
        let lifetime = Duration::from_secs(u64::from(granted));
        *lock(&self.lifetime) = lifetime;
        *lock(&self.expires_at) = Instant::now() + lifetime;
        if granted == 0 {
            self.closed.store(true, Ordering::Release);
        }
        Ok(lifetime)
    }

    async fn create_permission(&self, peer: SocketAddr) -> Result<()> {
        let _guard = self.bind_lock.lock().await;
        self.core
            .request(Method::CreatePermission, 2, |transaction_id| {
                vec![Attribute::xor_address(
                    attr::XOR_PEER_ADDRESS,
                    peer,
                    transaction_id,
                )]
            })
            .await?;
        lock(&self.permissions).insert(peer.ip(), Instant::now() + PERMISSION_LIFETIME);
        Ok(())
    }

    fn has_permission(&self, peer: SocketAddr) -> bool {
        lock(&self.permissions)
            .get(&peer.ip())
            .is_some_and(|expires| Instant::now() < *expires)
    }

    async fn channel_bind(&self, peer: SocketAddr) -> Result<u16> {
        let _guard = self.bind_lock.lock().await;
        let channel = {
            let channels = lock(&self.channels);
            channels.next_free_channel().ok_or_else(|| {
                TurnError::Protocol("all TURN channel numbers are in use".to_string())
            })?
        };
        self.core
            .request(Method::ChannelBind, 2, |transaction_id| {
                vec![
                    Attribute::channel_number(channel),
                    Attribute::xor_address(attr::XOR_PEER_ADDRESS, peer, transaction_id),
                ]
            })
            .await?;
        {
            let mut channels = lock(&self.channels);
            channels.by_number.insert(
                channel,
                ChannelBinding {
                    peer,
                    expires: Instant::now() + CHANNEL_LIFETIME,
                },
            );
            channels.by_peer.insert(peer, channel);
            channels.next = if channel >= LAST_CHANNEL {
                FIRST_CHANNEL
            } else {
                channel + 1
            };
        }
        lock(&self.permissions).insert(peer.ip(), Instant::now() + PERMISSION_LIFETIME);
        self.core
            .dispatcher
            .channels
            .lock()
            .await
            .insert(channel, peer);
        Ok(channel)
    }

    async fn send_to(&self, peer: SocketAddr, data: &[u8]) -> Result<()> {
        if !self.has_permission(peer) {
            self.create_permission(peer).await?;
        }
        let channel = {
            let channels = lock(&self.channels);
            channels.by_peer.get(&peer).copied().filter(|channel| {
                channels
                    .by_number
                    .get(channel)
                    .is_some_and(|binding| Instant::now() < binding.expires)
            })
        };
        if let Some(channel) = channel {
            let frame = encode_channel_data(channel, data);
            self.core.io.send(&frame).await.map_err(TurnError::Io)
        } else {
            let transaction_id = random_transaction_id();
            self.core
                .send_indication(
                    Method::Send,
                    vec![
                        Attribute::xor_address(attr::XOR_PEER_ADDRESS, peer, &transaction_id),
                        Attribute::data(data),
                    ],
                )
                .await
        }
    }

    fn refresh_delay(&self) -> Duration {
        let lifetime = *lock(&self.lifetime);
        let margin = self.core.config.refresh_margin.min(lifetime / 4);
        lifetime.saturating_sub(margin).max(Duration::from_secs(1))
    }
}

fn spawn_refresh(inner: Weak<AllocationInner>) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let delay = match inner.upgrade() {
                Some(allocation) => allocation.refresh_delay(),
                None => return,
            };
            tokio::time::sleep(delay).await;
            let Some(allocation) = inner.upgrade() else {
                return;
            };
            if allocation.closed.load(Ordering::Acquire) {
                return;
            }
            let seconds = allocation
                .core
                .config
                .lifetime
                .as_secs()
                .min(u32::MAX as u64) as u32;
            if let Err(error) = allocation.refresh(seconds).await {
                warn!(error = %error, "TURN allocation refresh failed");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    })
}

#[derive(Default)]
struct ChannelState {
    by_number: HashMap<u16, ChannelBinding>,
    by_peer: HashMap<SocketAddr, u16>,
    next: u16,
}

struct ChannelBinding {
    peer: SocketAddr,
    expires: Instant,
}

impl ChannelState {
    fn next_free_channel(&self) -> Option<u16> {
        let start = if self.next == 0 {
            FIRST_CHANNEL
        } else {
            self.next
        };
        let mut channel = start;
        for _ in 0..=(LAST_CHANNEL - FIRST_CHANNEL) {
            if !self.by_number.contains_key(&channel) {
                return Some(channel);
            }
            channel = if channel >= LAST_CHANNEL {
                FIRST_CHANNEL
            } else {
                channel + 1
            };
        }
        None
    }
}

trait AsyncReadWrite: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncReadWrite for T {}

type BoxedStream = Box<dyn AsyncReadWrite>;

enum Io {
    Udp(Arc<UdpSocket>),
    Stream {
        writer: Mutex<WriteHalf<BoxedStream>>,
    },
}

impl Io {
    async fn send(&self, payload: &[u8]) -> std::io::Result<()> {
        match self {
            Self::Udp(socket) => {
                socket.send(payload).await?;
                Ok(())
            }
            Self::Stream { writer } => {
                // STUN and ChannelData both carry their own length field, so
                // the stream is framed by those headers; no extra prefix.
                let mut writer = writer.lock().await;
                writer.write_all(payload).await?;
                writer.flush().await?;
                Ok(())
            }
        }
    }
}

struct Dispatcher {
    pending: Mutex<HashMap<[u8; TRANSACTION_ID_LEN], oneshot::Sender<Received>>>,
    incoming: mpsc::UnboundedSender<TurnDatagram>,
    channels: Mutex<HashMap<u16, SocketAddr>>,
}

impl Dispatcher {
    fn new(incoming: mpsc::UnboundedSender<TurnDatagram>) -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
            incoming,
            channels: Mutex::new(HashMap::new()),
        }
    }

    async fn dispatch(&self, raw: &[u8]) {
        if raw.is_empty() {
            return;
        }
        match raw[0] & 0xC0 {
            0x00 => match Message::decode(raw) {
                Ok(message) => self.dispatch_message(message, raw).await,
                Err(error) => debug!(error = %error, "dropping malformed STUN packet"),
            },
            0x40 => {
                let Some((channel, data)) = parse_channel_data(raw) else {
                    debug!(bytes = raw.len(), "dropping malformed TURN ChannelData");
                    return;
                };
                let peer = self.channels.lock().await.get(&channel).copied();
                match peer {
                    Some(peer) => {
                        let _ = self.incoming.send(TurnDatagram {
                            peer,
                            data: data.to_vec(),
                        });
                    }
                    None => debug!(channel, "TURN ChannelData for an unbound channel"),
                }
            }
            _ => debug!("dropping unknown TURN frame"),
        }
    }

    async fn dispatch_message(&self, message: Message, raw: &[u8]) {
        match message.class {
            Class::Success | Class::Error => {
                let sender = self.pending.lock().await.remove(&message.transaction_id);
                if let Some(sender) = sender {
                    let _ = sender.send(Received {
                        message,
                        raw: raw.to_vec(),
                    });
                } else {
                    trace!(method = ?message.method, "unsolicited TURN response");
                }
            }
            Class::Indication if message.method == Method::Data => {
                let peer = message
                    .attribute(attr::XOR_PEER_ADDRESS)
                    .and_then(|attribute| attribute.parse_xor_address(&message.transaction_id));
                let data = message
                    .attribute(attr::DATA)
                    .map(|attribute| attribute.value.clone());
                match (peer, data) {
                    (Some(peer), Some(data)) => {
                        let _ = self.incoming.send(TurnDatagram { peer, data });
                    }
                    _ => debug!("TURN Data indication is missing address or data"),
                }
            }
            _ => trace!(
                method = ?message.method,
                class = ?message.class,
                "ignoring TURN message"
            ),
        }
    }
}

fn spawn_udp_reader(socket: Arc<UdpSocket>, dispatcher: Arc<Dispatcher>) -> AbortHandle {
    tokio::spawn(async move {
        let mut buffer = vec![0u8; 65_535];
        loop {
            match socket.recv(&mut buffer).await {
                Ok(length) => dispatcher.dispatch(&buffer[..length]).await,
                Err(error) => {
                    debug!(error = %error, "TURN UDP reader stopped");
                    return;
                }
            }
        }
    })
    .abort_handle()
}

fn stream_io(stream: BoxedStream, dispatcher: Arc<Dispatcher>) -> (Io, AbortHandle) {
    let (reader, writer) = tokio::io::split(stream);
    let abort = spawn_stream_reader(reader, dispatcher);
    (
        Io::Stream {
            writer: Mutex::new(writer),
        },
        abort,
    )
}

fn spawn_stream_reader(
    mut reader: ReadHalf<BoxedStream>,
    dispatcher: Arc<Dispatcher>,
) -> AbortHandle {
    tokio::spawn(async move {
        loop {
            let payload = match read_stream_message(&mut reader).await {
                Ok(payload) => payload,
                Err(error) => {
                    debug!(error = %error, "TURN stream reader stopped");
                    return;
                }
            };
            dispatcher.dispatch(&payload).await;
        }
    })
    .abort_handle()
}

/// Read one RFC 5766 stream message.
///
/// STUN messages carry their body length in the header (total 20 + length);
/// ChannelData carries the payload length at bytes 2..4 and is padded to a
/// four-byte boundary. The first two bits distinguish the two formats.
async fn read_stream_message(reader: &mut ReadHalf<BoxedStream>) -> std::io::Result<Vec<u8>> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header).await?;
    let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
    let total = match header[0] & 0xC0 {
        0x00 => 20 + length,
        0x40 => 4 + ((length + 3) & !3),
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "TURN stream message has an unknown frame type",
            ))
        }
    };
    let mut payload = vec![0u8; total];
    payload[..4].copy_from_slice(&header);
    reader.read_exact(&mut payload[4..]).await?;
    Ok(payload)
}

async fn resolve(authority: &str) -> Result<SocketAddr> {
    let mut addresses = lookup_host(authority).await.map_err(TurnError::Io)?;
    addresses.next().ok_or_else(|| {
        TurnError::Config(format!(
            "TURN server '{authority}' resolved to no addresses"
        ))
    })
}

fn random_transaction_id() -> [u8; TRANSACTION_ID_LEN] {
    let mut id = [0u8; TRANSACTION_ID_LEN];
    rand::rngs::OsRng.fill_bytes(&mut id);
    id
}

fn hex_id(id: &[u8; TRANSACTION_ID_LEN]) -> String {
    id.iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
}

fn lock<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(feature = "tls")]
async fn connect_tls(
    server: &TurnServer,
    address: SocketAddr,
    root_ca_der: Option<&[u8]>,
) -> Result<BoxedStream> {
    use rustls::pki_types::{CertificateDer, ServerName};

    let mut roots = rustls::RootCertStore::empty();
    match root_ca_der {
        Some(ca_der) => {
            roots
                .add(CertificateDer::from(ca_der.to_vec()))
                .map_err(|error| {
                    TurnError::Tls(format!("invalid TURN TLS root CA certificate: {error}"))
                })?;
        }
        None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| TurnError::Tls(format!("invalid TURN TLS versions: {error}")))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let stream = TcpStream::connect(address).await?;
    let server_name = ServerName::try_from(server.host.clone())
        .map_err(|error| TurnError::Config(format!("invalid TURN TLS server name: {error}")))?;
    let stream = connector
        .connect(server_name, stream)
        .await
        .map_err(|error| TurnError::Tls(format!("TURN TLS handshake failed: {error}")))?;
    Ok(Box::new(stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::StunServer;
    use crate::stun::StunClient;
    use crate::test_server::{SuccessIntegrity, TestServerConfig, TestTurnServer};
    use tokio::net::UdpSocket;

    fn credentials() -> TurnCredentials {
        TurnCredentials::new("test-user", "test-password")
    }

    async fn udp_server(config: TestServerConfig) -> (TestTurnServer, TurnServer) {
        let server = TestTurnServer::start_udp_with(config).await;
        let endpoint = server.turn_server(TurnTransport::Udp);
        (server, endpoint)
    }

    #[tokio::test]
    async fn allocation_lifecycle_permission_channel_and_relay() {
        let (server, endpoint) = udp_server(TestServerConfig::default()).await;
        let allocation = TurnClient::allocate(&endpoint, &credentials(), TurnTransport::Udp)
            .await
            .expect("allocate");
        assert_eq!(allocation.mapped_addr().ip().to_string(), "127.0.0.1");
        assert_ne!(allocation.relay_addr().port(), 0);
        assert!(!allocation.is_expired());
        assert_eq!(server.stats().allocations(), 1);

        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer.local_addr().unwrap();
        allocation
            .create_permission(peer_addr)
            .await
            .expect("permission");
        allocation
            .create_permission_ip(peer_addr.ip())
            .await
            .expect("permission by IP");
        assert_eq!(allocation.permissions(), vec![peer_addr.ip()]);

        // Send indication path before a channel exists.
        allocation
            .send_to(peer_addr, b"indication")
            .await
            .expect("send indication");
        let mut buffer = [0u8; 64];
        let (length, _) = tokio::time::timeout(Duration::from_secs(2), peer.recv_from(&mut buffer))
            .await
            .expect("peer receive timed out")
            .expect("peer receive");
        assert_eq!(&buffer[..length], b"indication");
    }

    #[tokio::test]
    async fn channel_bind_uses_channel_data_both_ways() {
        let (server, endpoint) = udp_server(TestServerConfig::default()).await;
        let mut allocation = TurnClient::allocate(&endpoint, &credentials(), TurnTransport::Udp)
            .await
            .expect("allocate");
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer.local_addr().unwrap();
        let channel = allocation
            .channel_bind(peer_addr)
            .await
            .expect("channel bind");
        assert!((0x4000..=0x7FFF).contains(&channel));
        assert_eq!(allocation.channels(), vec![(channel, peer_addr)]);

        peer.send_to(b"channel-data", allocation.relay_addr())
            .await
            .unwrap();
        let datagram = tokio::time::timeout(Duration::from_secs(2), allocation.recv())
            .await
            .expect("relay receive timed out")
            .expect("relay receive");
        assert_eq!(datagram.peer, peer_addr);
        assert_eq!(datagram.data, b"channel-data");

        allocation
            .send_to(peer_addr, b"back")
            .await
            .expect("send through channel");
        let mut buffer = [0u8; 64];
        let (length, _) = tokio::time::timeout(Duration::from_secs(2), peer.recv_from(&mut buffer))
            .await
            .expect("peer receive timed out")
            .expect("peer receive");
        assert_eq!(&buffer[..length], b"back");

        allocation.close().await.expect("release");
        assert!(server.stats().releases() >= 1);
        assert_eq!(server.stats().active_allocations(), 0);
    }

    #[tokio::test]
    async fn send_and_data_indications_carry_datagrams_without_a_channel() {
        let (_server, endpoint) = udp_server(TestServerConfig::default()).await;
        let mut allocation = TurnClient::allocate(&endpoint, &credentials(), TurnTransport::Udp)
            .await
            .expect("allocate");
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer.local_addr().unwrap();
        allocation
            .create_permission(peer_addr)
            .await
            .expect("permission");
        assert!(allocation.channels().is_empty());

        allocation
            .send_to(peer_addr, b"send-indication")
            .await
            .expect("send indication");
        let mut buffer = [0u8; 64];
        let (length, _) = tokio::time::timeout(Duration::from_secs(2), peer.recv_from(&mut buffer))
            .await
            .expect("peer receive timed out")
            .expect("peer receive");
        assert_eq!(&buffer[..length], b"send-indication");

        peer.send_to(b"data-indication", allocation.relay_addr())
            .await
            .unwrap();
        let datagram = tokio::time::timeout(Duration::from_secs(2), allocation.recv())
            .await
            .expect("relay receive timed out")
            .expect("relay receive");
        assert_eq!(datagram.peer, peer_addr);
        assert_eq!(datagram.data, b"data-indication");
    }

    #[tokio::test]
    async fn two_allocations_relay_channel_data_between_peers() {
        let (server, endpoint) = udp_server(TestServerConfig::default()).await;
        let mut peer_a = TurnClient::allocate(&endpoint, &credentials(), TurnTransport::Udp)
            .await
            .expect("allocate A");
        let mut peer_b = TurnClient::allocate(&endpoint, &credentials(), TurnTransport::Udp)
            .await
            .expect("allocate B");
        assert_ne!(peer_a.relay_addr(), peer_b.relay_addr());

        let channel_a = peer_a
            .channel_bind(peer_b.relay_addr())
            .await
            .expect("A binds B");
        let channel_b = peer_b
            .channel_bind(peer_a.relay_addr())
            .await
            .expect("B binds A");
        assert!((0x4000..=0x7FFF).contains(&channel_a));
        assert!((0x4000..=0x7FFF).contains(&channel_b));
        assert_eq!(server.stats().channel_binds(), 2);

        peer_a
            .send_to(peer_b.relay_addr(), b"a-to-b")
            .await
            .expect("A sends through the relay");
        let datagram = tokio::time::timeout(Duration::from_secs(2), peer_b.recv())
            .await
            .expect("B relay receive timed out")
            .expect("B relay receive");
        assert_eq!(datagram.peer, peer_a.relay_addr());
        assert_eq!(datagram.data, b"a-to-b");

        peer_b
            .send_to(peer_a.relay_addr(), b"b-to-a")
            .await
            .expect("B sends through the relay");
        let datagram = tokio::time::timeout(Duration::from_secs(2), peer_a.recv())
            .await
            .expect("A relay receive timed out")
            .expect("A relay receive");
        assert_eq!(datagram.peer, peer_b.relay_addr());
        assert_eq!(datagram.data, b"b-to-a");

        let (to_peer, to_client) = server.stats().relayed();
        assert!(to_peer >= 2, "relayed_to_peer={to_peer}");
        assert!(to_client >= 2, "relayed_to_client={to_client}");
    }

    #[tokio::test]
    async fn dropping_an_allocation_releases_it() {
        let (server, endpoint) = udp_server(TestServerConfig::default()).await;
        let allocation = TurnClient::allocate(&endpoint, &credentials(), TurnTransport::Udp)
            .await
            .expect("allocate");
        assert_eq!(server.stats().active_allocations(), 1);
        drop(allocation);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(server.stats().releases() >= 1);
        assert_eq!(server.stats().active_allocations(), 0);
    }

    #[tokio::test]
    async fn refresh_extends_the_allocation() {
        let config = TestServerConfig {
            lifetime: 30,
            ..TestServerConfig::default()
        };
        let (_server, endpoint) = udp_server(config).await;
        let allocation = TurnClient::allocate_with_config(
            &endpoint,
            &credentials(),
            TurnTransport::Udp,
            TurnConfig::default()
                .with_lifetime(Duration::from_secs(30))
                .without_auto_refresh(),
        )
        .await
        .expect("allocate");
        let before = allocation.expires_at();
        tokio::time::sleep(Duration::from_millis(30)).await;
        allocation.refresh().await.expect("refresh");
        assert!(allocation.expires_at() > before);
        assert_eq!(allocation.lifetime(), Duration::from_secs(30));
    }

    #[tokio::test]
    async fn expiry_is_reported() {
        let config = TestServerConfig {
            lifetime: 1,
            ..TestServerConfig::default()
        };
        let (_server, endpoint) = udp_server(config).await;
        let allocation = TurnClient::allocate_with_config(
            &endpoint,
            &credentials(),
            TurnTransport::Udp,
            TurnConfig::default()
                .with_lifetime(Duration::from_secs(1))
                .without_auto_refresh(),
        )
        .await
        .expect("allocate");
        assert!(!allocation.is_expired());
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert!(allocation.is_expired());
    }

    #[tokio::test]
    async fn refresh_after_server_expiry_returns_a_typed_error() {
        let config = TestServerConfig {
            lifetime: 1,
            ..TestServerConfig::default()
        };
        let (_server, endpoint) = udp_server(config).await;
        let allocation = TurnClient::allocate_with_config(
            &endpoint,
            &credentials(),
            TurnTransport::Udp,
            TurnConfig::default()
                .with_lifetime(Duration::from_secs(1))
                .without_auto_refresh(),
        )
        .await
        .expect("allocate");
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let error = allocation.refresh().await.expect_err("expired allocation");
        assert_eq!(error.code(), Some(437), "{error:?}");
    }

    #[tokio::test]
    async fn wrong_password_is_typed_as_unauthorized() {
        let config = TestServerConfig {
            password: "right-password".to_string(),
            ..TestServerConfig::default()
        };
        let (server, endpoint) = udp_server(config).await;
        let error = TurnClient::allocate(
            &endpoint,
            &TurnCredentials::new("test-user", "wrong-password"),
            TurnTransport::Udp,
        )
        .await
        .expect_err("wrong credentials must fail");
        assert!(error.is_authentication_failure(), "{error:?}");
        assert!(!error.to_string().contains("wrong-password"));
        assert!(server.stats().unauthorized() >= 1);
    }

    #[tokio::test]
    async fn sha256_profile_allocates_against_a_sha256_server() {
        let config = TestServerConfig {
            integrity_profile: IntegrityProfile::Sha256,
            ..TestServerConfig::default()
        };
        let (_server, endpoint) = udp_server(config).await;
        let allocation = TurnClient::allocate_with_config(
            &endpoint,
            &credentials(),
            TurnTransport::Udp,
            TurnConfig::default().with_integrity_profile(IntegrityProfile::Sha256),
        )
        .await
        .expect("SHA-256 profile allocation");
        assert_ne!(allocation.relay_addr().port(), 0);
    }

    #[tokio::test]
    async fn sha256_profile_against_a_sha1_only_server_is_typed() {
        let (_server, endpoint) = udp_server(TestServerConfig::default()).await;
        let error = TurnClient::allocate_with_config(
            &endpoint,
            &credentials(),
            TurnTransport::Udp,
            TurnConfig::default().with_integrity_profile(IntegrityProfile::Sha256),
        )
        .await
        .expect_err("SHA-1-only server must not silently downgrade");
        assert!(error.is_integrity_profile_unsupported(), "{error:?}");
        match &error {
            TurnError::UnsupportedIntegrityProfile { offered } => {
                assert_eq!(*offered, IntegrityProfile::Sha1);
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(!error.to_string().contains("test-password"));
        assert!(!error.to_string().contains("test-user"));
    }

    #[tokio::test]
    async fn stale_nonce_is_refreshed_and_retried() {
        let config = TestServerConfig {
            rotate_nonce_after: Some(1),
            ..TestServerConfig::default()
        };
        let (server, endpoint) = udp_server(config).await;
        let allocation = TurnClient::allocate(&endpoint, &credentials(), TurnTransport::Udp)
            .await
            .expect("allocate");
        allocation
            .refresh()
            .await
            .expect("refresh after nonce rotation");
        assert!(server.stats().stale_nonces() >= 1);
    }

    #[tokio::test]
    async fn malformed_response_surfaces_as_timeout() {
        let config = TestServerConfig {
            malformed_response: true,
            ..TestServerConfig::default()
        };
        let (_server, endpoint) = udp_server(config).await;
        let error = TurnClient::allocate_with_config(
            &endpoint,
            &credentials(),
            TurnTransport::Udp,
            TurnConfig::default()
                .with_request_timeout(Duration::from_millis(100))
                .with_request_retries(0),
        )
        .await
        .expect_err("malformed response must not decode");
        assert!(matches!(error, TurnError::Timeout), "{error:?}");
    }

    async fn allocate_expecting_failure(
        integrity: SuccessIntegrity,
    ) -> (TurnError, TestTurnServer) {
        let config = TestServerConfig {
            success_integrity: integrity,
            ..TestServerConfig::default()
        };
        let (server, endpoint) = udp_server(config).await;
        let error = TurnClient::allocate_with_config(
            &endpoint,
            &credentials(),
            TurnTransport::Udp,
            TurnConfig::default()
                .with_request_timeout(Duration::from_millis(100))
                .with_request_retries(0),
        )
        .await
        .expect_err("damaged integrity must be rejected");
        (error, server)
    }

    #[tokio::test]
    async fn success_without_message_integrity_is_rejected() {
        let (error, _server) = allocate_expecting_failure(SuccessIntegrity::Missing).await;
        assert!(matches!(error, TurnError::Protocol(_)), "{error:?}");
        assert!(error.to_string().contains("MESSAGE-INTEGRITY"), "{error}");
    }

    #[tokio::test]
    async fn success_with_appended_attributes_is_rejected() {
        let (error, _server) =
            allocate_expecting_failure(SuccessIntegrity::AppendedAttribute).await;
        assert!(matches!(error, TurnError::Protocol(_)), "{error:?}");
    }

    #[tokio::test]
    async fn success_with_truncated_integrity_header_is_rejected() {
        let (error, _server) = allocate_expecting_failure(SuccessIntegrity::TruncatedHeader).await;
        // The truncated header no longer decodes, so the response is dropped
        // and the request times out rather than being accepted.
        assert!(matches!(error, TurnError::Timeout), "{error:?}");
    }

    #[tokio::test]
    async fn success_with_bad_fingerprint_is_rejected() {
        let (error, _server) = allocate_expecting_failure(SuccessIntegrity::BadFingerprint).await;
        assert!(matches!(error, TurnError::Protocol(_)), "{error:?}");
    }

    #[tokio::test]
    async fn stun_binding_returns_the_observed_address() {
        let server = TestTurnServer::start_udp().await;
        let stun_server = StunServer {
            host: server.address().ip().to_string(),
            port: server.address().port(),
        };
        let binding = StunClient::binding(&stun_server, Duration::from_secs(2))
            .await
            .expect("binding");
        assert_eq!(binding.mapped_addr.ip().to_string(), "127.0.0.1");
        assert_ne!(binding.mapped_addr.port(), 0);
        assert_eq!(server.stats().binding_requests(), 1);
    }

    #[tokio::test]
    async fn debug_redacts_the_allocation_credentials() {
        let (_server, endpoint) = udp_server(TestServerConfig::default()).await;
        let allocation = TurnClient::allocate(&endpoint, &credentials(), TurnTransport::Udp)
            .await
            .expect("allocate");
        let debug = format!("{allocation:?}");
        assert!(!debug.contains("test-password"));
        assert!(debug.contains("127.0.0.1"));
    }

    #[cfg(feature = "tcp")]
    #[tokio::test]
    async fn tcp_allocation_and_relay() {
        let server = TestTurnServer::start_tcp().await;
        let endpoint = server.turn_server(TurnTransport::Tcp);
        let mut allocation = TurnClient::allocate(&endpoint, &credentials(), TurnTransport::Tcp)
            .await
            .expect("allocate over TCP");
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer.local_addr().unwrap();
        allocation
            .create_permission(peer_addr)
            .await
            .expect("permission");
        allocation
            .channel_bind(peer_addr)
            .await
            .expect("channel bind");
        allocation
            .send_to(peer_addr, b"tcp-relay")
            .await
            .expect("send over TCP");
        let mut buffer = [0u8; 64];
        let (length, _) = tokio::time::timeout(Duration::from_secs(2), peer.recv_from(&mut buffer))
            .await
            .expect("peer receive timed out")
            .expect("peer receive");
        assert_eq!(&buffer[..length], b"tcp-relay");

        peer.send_to(b"tcp-back", allocation.relay_addr())
            .await
            .unwrap();
        let datagram = tokio::time::timeout(Duration::from_secs(2), allocation.recv())
            .await
            .expect("relay receive timed out")
            .expect("relay receive");
        assert_eq!(datagram.data, b"tcp-back");
    }
}
