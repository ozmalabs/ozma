// SPDX-License-Identifier: AGPL-3.0-only
//! QUIC socket adapter over one TURN allocation.
//!
//! [`TurnRelaySocket`] adapts a [`TurnAllocation`] to quinn's
//! [`AsyncUdpSocket`]. QUIC datagrams are carried as TURN ChannelData for a
//! bound peer, with Send/Data indications as the fallback when the server
//! refuses a channel. The socket's local address is the allocation's relayed
//! address, so the peer and any certificate pin see the relay as the endpoint.
//!
//! The same adapter serves both directions: a connector passes
//! `peer = Some(addr)` to pre-bind one peer channel, while a listener passes
//! `peer = None` and authorizes relay-server addresses (or specific peers) with
//! [`TurnRelaySocket::authorize_peer`]. Callers share it through
//! [`RelaySocketConfig`], so mesh and session transports do not duplicate the
//! TURN wire handling.

use std::collections::HashSet;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use thiserror::Error;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::client::{TurnAllocation, TurnClient, TurnConfig};
use crate::error::TurnError;
use crate::server::{TurnCredentials, TurnServer, TurnTransport};

/// QUIC path MTU used when the underlay is a TURN relay.
///
/// TURN ChannelData adds a four-byte header, so 1200 keeps the whole datagram
/// inside the 1280-byte IPv6 minimum path MTU. MTU discovery is disabled for
/// relayed endpoints for the same reason.
pub const TURN_RELAY_QUIC_MTU: u16 = 1200;

/// Largest payload a TURN ChannelData frame can carry (16-bit length field).
const MAX_TURN_PAYLOAD: usize = u16::MAX as usize - 4;

/// Bound on datagrams queued for the relay writer.
const RELAY_QUEUE: usize = 1024;

/// Relay socket allocation or permission failure.
///
/// [`TurnError`] is preserved so callers can map allocation expiry to their own
/// typed error. The display text never contains a credential.
#[derive(Debug, Error)]
pub enum RelaySocketError {
    /// Invalid relay configuration.
    #[error("TURN relay configuration: {0}")]
    Config(String),
    /// Allocation, permission or channel failure.
    #[error(transparent)]
    Turn(#[from] TurnError),
}

impl RelaySocketError {
    /// The underlying TURN error, when this is a TURN protocol failure.
    pub fn turn(&self) -> Option<&TurnError> {
        match self {
            Self::Turn(error) => Some(error),
            Self::Config(_) => None,
        }
    }
}

/// Configuration a [`TurnRelaySocket`] needs to allocate.
///
/// Implemented by [`TurnRelayConfig`] and by transport-specific wrappers (for
/// example the mesh relay configuration) so the socket code is shared.
pub trait RelaySocketConfig: Send + Sync {
    /// TURN server endpoint.
    fn relay_server(&self) -> &TurnServer;
    /// Long-term credentials.
    fn relay_credentials(&self) -> &TurnCredentials;
    /// Allocation and retry tuning.
    fn relay_turn_config(&self) -> &TurnConfig;
}

/// Generic TURN relay configuration.
///
/// The password is redacted from `Debug` by [`TurnCredentials`]. Never
/// serialize this value into an event, offer or log.
#[derive(Clone)]
pub struct TurnRelayConfig {
    /// TURN server endpoint and client transport.
    pub server: TurnServer,
    /// Long-term credentials, normally scoped to one node/session.
    pub credentials: TurnCredentials,
    /// Allocation and retry tuning.
    pub turn: TurnConfig,
    /// Extra peer IPs to authorize on the allocation.
    ///
    /// A relayed listener normally authorizes the TURN server's own address.
    /// When a peer allocates on a different TURN server, the controller must
    /// signal that server's relay IP here so the listener creates a TURN
    /// permission for it. Runtime-only: never serialized into offers.
    pub permission_ips: Vec<IpAddr>,
}

impl fmt::Debug for TurnRelayConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TurnRelayConfig")
            .field("server", &self.server.authority())
            .field("transport", &self.server.transport)
            .field("credentials", &"<redacted>")
            .field("permission_ips", &self.permission_ips)
            .finish()
    }
}

impl TurnRelayConfig {
    /// Build a relay configuration from a TURN URL and credentials.
    pub fn from_parts(
        url: &str,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Result<Self, RelaySocketError> {
        let server = TurnServer::parse(url).map_err(RelaySocketError::Turn)?;
        let credentials = TurnCredentials::new(username, password);
        credentials.validate()?;
        Ok(Self {
            server,
            credentials,
            turn: TurnConfig::default(),
            permission_ips: Vec::new(),
        })
    }

    /// Build from an already parsed server and validated credentials.
    pub fn new(server: TurnServer, credentials: TurnCredentials) -> Result<Self, RelaySocketError> {
        credentials.validate()?;
        Ok(Self {
            server,
            credentials,
            turn: TurnConfig::default(),
            permission_ips: Vec::new(),
        })
    }

    /// Authorize these peer IPs when the allocation is created.
    pub fn with_permission_ips(mut self, ips: impl IntoIterator<Item = IpAddr>) -> Self {
        self.permission_ips = ips.into_iter().collect();
        self
    }

    /// Read `OZMA_TURN_SERVERS`, `OZMA_TURN_USERNAME` and
    /// `OZMA_TURN_PASSWORD`. The first server in the list is used.
    ///
    /// `None` means no relay was requested. A server URL without both
    /// credential variables is a typed configuration error rather than a
    /// silent direct-only fallback.
    pub fn from_env() -> Result<Option<Self>, RelaySocketError> {
        let url = match std::env::var("OZMA_TURN_SERVERS") {
            Ok(value) if !value.trim().is_empty() => value
                .split(',')
                .map(str::trim)
                .find(|entry| !entry.is_empty())
                .unwrap_or_default()
                .to_string(),
            Ok(_) | Err(std::env::VarError::NotPresent) => return Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(RelaySocketError::Config(
                    "OZMA_TURN_SERVERS is not valid UTF-8".to_owned(),
                ))
            }
        };
        let username = required_env("OZMA_TURN_USERNAME")?;
        let password = required_env("OZMA_TURN_PASSWORD")?;
        Self::from_parts(&url, username, password).map(Some)
    }

    /// Client transport used to reach the TURN server.
    pub fn transport(&self) -> TurnTransport {
        self.server.transport
    }

    /// Credential-free server authority for diagnostics.
    pub fn server_authority(&self) -> String {
        self.server.authority()
    }
}

impl RelaySocketConfig for TurnRelayConfig {
    fn relay_server(&self) -> &TurnServer {
        &self.server
    }

    fn relay_credentials(&self) -> &TurnCredentials {
        &self.credentials
    }

    fn relay_turn_config(&self) -> &TurnConfig {
        &self.turn
    }
}

fn required_env(name: &str) -> Result<String, RelaySocketError> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(value),
        Ok(_) | Err(std::env::VarError::NotPresent) => Err(RelaySocketError::Config(format!(
            "{name} must be set with OZMA_TURN_SERVERS"
        ))),
        Err(std::env::VarError::NotUnicode(_)) => Err(RelaySocketError::Config(format!(
            "{name} is not valid UTF-8"
        ))),
    }
}

/// A QUIC-compatible UDP socket backed by one TURN allocation.
///
/// The allocation is kept alive by the socket; dropping the socket aborts the
/// writer and releases the allocation. Both a connector and a listener use the
/// same adapter: `peer = Some(addr)` pre-binds a channel for a single connector
/// peer, while `peer = None` accepts any relayed peer and binds channels lazily
/// on the first reply (listener mode).
pub struct TurnRelaySocket {
    allocation: Arc<TurnAllocation>,
    fixed_peer: Option<SocketAddr>,
    outbound: mpsc::Sender<(SocketAddr, Vec<u8>)>,
    failure: Arc<Mutex<Option<RelayFailure>>>,
    waker: Arc<Mutex<Option<Waker>>>,
    closed: AtomicBool,
    writer: JoinHandle<()>,
}

impl fmt::Debug for TurnRelaySocket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TurnRelaySocket")
            .field("relay_addr", &self.allocation.relay_addr())
            .field("peer", &self.fixed_peer)
            .field("expired", &self.allocation.is_expired())
            .finish()
    }
}

#[derive(Clone, Debug)]
enum RelayFailure {
    Expired,
    Writer(String),
}

impl RelayFailure {
    fn to_io_error(&self) -> io::Error {
        match self {
            Self::Expired => io::Error::new(io::ErrorKind::TimedOut, TurnError::Expired),
            Self::Writer(message) => io::Error::new(io::ErrorKind::BrokenPipe, message.clone()),
        }
    }
}

impl TurnRelaySocket {
    /// Allocate a relay on `relay` and wrap it as a QUIC socket.
    ///
    /// With `peer = Some`, a permission and channel are established before the
    /// socket is returned. With `peer = None` (listener), call
    /// [`TurnRelaySocket::authorize_peer`] before expecting inbound datagrams.
    pub async fn allocate(
        relay: &(impl RelaySocketConfig + ?Sized),
        peer: Option<SocketAddr>,
    ) -> Result<Arc<Self>, RelaySocketError> {
        let allocation = TurnClient::allocate_with_config(
            relay.relay_server(),
            relay.relay_credentials(),
            relay.relay_server().transport,
            relay.relay_turn_config().clone(),
        )
        .await?;
        Self::from_allocation(allocation, peer).await
    }

    /// Wrap an existing allocation.
    pub async fn from_allocation(
        allocation: TurnAllocation,
        peer: Option<SocketAddr>,
    ) -> Result<Arc<Self>, RelaySocketError> {
        if let Some(peer) = peer {
            allocation.create_permission(peer).await?;
            if let Err(error) = allocation.channel_bind(peer).await {
                debug!(
                    error = %error,
                    peer = %peer,
                    "TURN ChannelBind refused; using Send/Data indications"
                );
            }
        }

        let allocation = Arc::new(allocation);
        let (outbound, receiver) = mpsc::channel::<(SocketAddr, Vec<u8>)>(RELAY_QUEUE);
        let failure = Arc::new(Mutex::new(None));
        let waker = Arc::new(Mutex::new(None));
        let writer = spawn_writer(
            Arc::clone(&allocation),
            receiver,
            Arc::clone(&failure),
            Arc::clone(&waker),
        );
        Ok(Arc::new(Self {
            allocation,
            fixed_peer: peer,
            outbound,
            failure,
            waker,
            closed: AtomicBool::new(false),
            writer,
        }))
    }

    /// Relayed address peers send to.
    pub fn relay_addr(&self) -> SocketAddr {
        self.allocation.relay_addr()
    }

    /// The wrapped allocation (tests and diagnostics).
    pub fn allocation(&self) -> &TurnAllocation {
        &self.allocation
    }

    /// Remaining allocation lifetime.
    pub fn remaining_lifetime(&self) -> Duration {
        self.allocation
            .expires_at()
            .saturating_duration_since(std::time::Instant::now())
    }

    /// Allow datagrams from `peer` through the relay.
    ///
    /// TURN permissions are keyed by IP. A listener behind a relay must call
    /// this for the peer's source IP (normally its relay server address) before
    /// the peer's QUIC Initial can arrive.
    pub async fn authorize_peer(&self, peer: SocketAddr) -> Result<(), RelaySocketError> {
        self.authorize_ip(peer.ip()).await
    }

    /// Allow every port on `ip` through the relay.
    pub async fn authorize_ip(&self, ip: IpAddr) -> Result<(), RelaySocketError> {
        self.allocation.create_permission_ip(ip).await?;
        Ok(())
    }

    /// True once the allocation was released or its lifetime elapsed.
    pub fn is_expired(&self) -> bool {
        self.closed.load(Ordering::Acquire) || self.allocation.is_expired()
    }

    fn failure_error(&self) -> Option<io::Error> {
        if self.is_expired() {
            return Some(RelayFailure::Expired.to_io_error());
        }
        self.failure
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(RelayFailure::to_io_error)
    }

    fn poll_writable(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(error) = self.failure_error() {
            return Poll::Ready(Err(error));
        }
        if self.outbound.capacity() > 0 {
            return Poll::Ready(Ok(()));
        }
        *self.waker.lock().unwrap_or_else(|error| error.into_inner()) = Some(cx.waker().clone());
        if self.outbound.capacity() > 0 {
            cx.waker().wake_by_ref();
            return Poll::Ready(Ok(()));
        }
        Poll::Pending
    }
}

impl Drop for TurnRelaySocket {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.writer.abort();
    }
}

fn spawn_writer(
    allocation: Arc<TurnAllocation>,
    mut receiver: mpsc::Receiver<(SocketAddr, Vec<u8>)>,
    failure: Arc<Mutex<Option<RelayFailure>>>,
    waker: Arc<Mutex<Option<Waker>>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut attempted = HashSet::new();
        while let Some((peer, data)) = receiver.recv().await {
            if allocation.is_expired() {
                set_failure(&failure, RelayFailure::Expired);
                wake(&waker);
                return;
            }
            if attempted.insert(peer) {
                // ChannelData is preferred; a server that refuses the binding
                // still relays through Send/Data indications because the
                // permission set by `send_to` covers the peer.
                if let Err(error) = allocation.channel_bind(peer).await {
                    debug!(error = %error, peer = %peer,
                           "TURN ChannelBind failed; falling back to Send indications");
                }
            }
            if let Err(error) = allocation.send_to(peer, &data).await {
                warn!(error = %error, peer = %peer, "TURN relay send failed");
                let failure_kind = match error {
                    TurnError::Expired => RelayFailure::Expired,
                    other => RelayFailure::Writer(other.to_string()),
                };
                set_failure(&failure, failure_kind);
                wake(&waker);
                return;
            }
            wake(&waker);
        }
    })
}

fn set_failure(slot: &Mutex<Option<RelayFailure>>, failure: RelayFailure) {
    *slot.lock().unwrap_or_else(|error| error.into_inner()) = Some(failure);
}

fn wake(slot: &Mutex<Option<Waker>>) {
    if let Some(waker) = slot
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
    {
        waker.wake();
    }
}

impl AsyncUdpSocket for TurnRelaySocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(RelayPoller { socket: self })
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        if let Some(error) = self.failure_error() {
            return Err(error);
        }
        let destination = match self.fixed_peer {
            Some(peer) if peer != transmit.destination => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "TURN relayed socket is bound to {peer}, not {}",
                        transmit.destination
                    ),
                ))
            }
            Some(peer) => peer,
            None => transmit.destination,
        };
        if transmit.contents.len() > MAX_TURN_PAYLOAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "datagram of {} bytes exceeds the TURN payload limit {MAX_TURN_PAYLOAD}",
                    transmit.contents.len()
                ),
            ));
        }
        self.outbound
            .try_send((destination, transmit.contents.to_vec()))
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => io::Error::from(io::ErrorKind::WouldBlock),
                mpsc::error::TrySendError::Closed(_) => {
                    io::Error::new(io::ErrorKind::BrokenPipe, "TURN relay writer has stopped")
                }
            })
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [io::IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        if let Some(error) = self.failure_error() {
            return Poll::Ready(Err(error));
        }
        if bufs.is_empty() || meta.is_empty() {
            return Poll::Ready(Ok(0));
        }
        loop {
            match self.allocation.poll_datagram(cx) {
                Poll::Ready(Some(datagram)) => {
                    if let Some(peer) = self.fixed_peer {
                        if datagram.peer != peer {
                            debug!(peer = %datagram.peer, expected = %peer,
                                   "TURN relayed socket dropped a datagram from another peer");
                            continue;
                        }
                    }
                    let buffer = &mut bufs[0];
                    let length = datagram.data.len().min(buffer.len());
                    if length < datagram.data.len() {
                        debug!(
                            received = datagram.data.len(),
                            buffer = buffer.len(),
                            "truncated a TURN relayed datagram"
                        );
                    }
                    buffer[..length].copy_from_slice(&datagram.data[..length]);
                    meta[0] = RecvMeta {
                        addr: datagram.peer,
                        len: length,
                        stride: length,
                        ecn: None,
                        dst_ip: None,
                    };
                    return Poll::Ready(Ok(1));
                }
                Poll::Ready(None) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "TURN allocation reader stopped",
                    )))
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.allocation.relay_addr())
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        false
    }
}

#[derive(Debug)]
struct RelayPoller {
    socket: Arc<TurnRelaySocket>,
}

impl UdpPoller for RelayPoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.socket.poll_writable(cx)
    }
}
