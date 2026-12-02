// SPDX-License-Identifier: AGPL-3.0-only
//! TURN-relayed QUIC mesh paths.
//!
//! A [`TurnRelaySocket`] adapts a [`ozma_turn::TurnAllocation`] to quinn's
//! [`AsyncUdpSocket`]. QUIC datagrams are carried as TURN ChannelData for a
//! bound peer, with Send/Data indications as the fallback when the server
//! refuses a channel. The socket's local address is the allocation's relayed
//! address, so the peer and the certificate pin see the relay as the endpoint.
//!
//! [`MeshRelayConfig`] is the credential injection point: the environment
//! variant is for development, while the controller/Connect can construct one
//! directly. Credentials never appear in `Debug`, logs, errors or mDNS TXT.
//!
//! Selection is explicit: [`MeshQuicDirector`] tries a direct QUIC descriptor
//! first and the relay descriptor second. A failed direct path never falls
//! back to WireGuard when QUIC was requested.

use std::collections::HashSet;
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use ozma_turn::{
    TurnAllocation, TurnClient, TurnConfig, TurnCredentials, TurnError, TurnServer, TurnTransport,
};

use crate::error::{MeshError, Result};
use crate::node::MeshNode;
use crate::quic_tunnel::{QuicMeshLink, QuicTunnelConnector};
use crate::transport::TunnelDescriptor;

/// Environment variable selecting the mesh TURN relay
/// (`turn:host:port?transport=udp|tcp|tls`).
pub const MESH_RELAY_ENV: &str = "OZMA_MESH_RELAY";
/// Development-only TURN username paired with [`MESH_RELAY_PASSWORD_ENV`].
pub const MESH_RELAY_USERNAME_ENV: &str = "OZMA_MESH_RELAY_USERNAME";
/// Development-only TURN password paired with [`MESH_RELAY_USERNAME_ENV`].
pub const MESH_RELAY_PASSWORD_ENV: &str = "OZMA_MESH_RELAY_PASSWORD";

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

/// TURN server, credentials and tuning for a mesh relay.
///
/// The password is redacted from `Debug` by [`TurnCredentials`]. Never
/// serialize this value into an event, offer or log.
#[derive(Clone)]
pub struct MeshRelayConfig {
    /// TURN server endpoint and client transport.
    pub server: TurnServer,
    /// Long-term credentials, normally scoped to one node/session.
    pub credentials: TurnCredentials,
    /// Allocation and retry tuning.
    pub turn: TurnConfig,
}

impl fmt::Debug for MeshRelayConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeshRelayConfig")
            .field("server", &self.server.authority())
            .field("transport", &self.server.transport)
            .field("credentials", &"<redacted>")
            .finish()
    }
}

impl MeshRelayConfig {
    /// Build a relay configuration from a TURN URL and credentials.
    pub fn from_parts(
        url: &str,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Result<Self> {
        let server = TurnServer::parse(url).map_err(relay_config_error)?;
        let credentials = TurnCredentials::new(username, password);
        credentials.validate().map_err(relay_config_error)?;
        Ok(Self {
            server,
            credentials,
            turn: TurnConfig::default(),
        })
    }

    /// Read `OZMA_MESH_RELAY`, `OZMA_MESH_RELAY_USERNAME` and
    /// `OZMA_MESH_RELAY_PASSWORD`.
    ///
    /// `None` means no relay was requested. A relay URL without both
    /// credential variables is a typed configuration error rather than a
    /// silent direct-only fallback.
    pub fn from_env() -> Result<Option<Self>> {
        let url = match std::env::var(MESH_RELAY_ENV) {
            Ok(value) if !value.trim().is_empty() => value,
            Ok(_) | Err(std::env::VarError::NotPresent) => return Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(MeshError::TransportInvalid(format!(
                    "{MESH_RELAY_ENV} is not valid UTF-8"
                )))
            }
        };
        let username = required_env(MESH_RELAY_USERNAME_ENV)?;
        let password = required_env(MESH_RELAY_PASSWORD_ENV)?;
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

fn required_env(name: &str) -> Result<String> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(value),
        Ok(_) | Err(std::env::VarError::NotPresent) => Err(MeshError::TransportInvalid(format!(
            "{name} must be set with {MESH_RELAY_ENV}"
        ))),
        Err(std::env::VarError::NotUnicode(_)) => Err(MeshError::TransportInvalid(format!(
            "{name} is not valid UTF-8"
        ))),
    }
}

fn relay_config_error(error: TurnError) -> MeshError {
    // TurnError display never contains the credential.
    MeshError::TransportInvalid(format!("mesh TURN relay configuration: {error}"))
}

fn relay_error(context: &str, error: TurnError) -> MeshError {
    match error {
        TurnError::Expired => MeshError::RelayExpired,
        other => MeshError::RelayUnavailable(format!("{context}: {other}")),
    }
}

/// QUIC path selected for a mesh peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshQuicPath {
    /// Direct QUIC to the peer's advertised listener.
    Direct,
    /// QUIC carried over a TURN allocation.
    Relay,
}

impl MeshQuicPath {
    /// Stable diagnostic label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct-quic",
            Self::Relay => "turn-relayed-quic",
        }
    }
}

/// A QUIC-compatible UDP socket backed by one TURN allocation.
///
/// The allocation is kept alive by the socket; dropping the socket aborts the
/// writer and releases the allocation. Both the connector and a listener use
/// the same adapter: `peer = Some(addr)` pre-binds a channel for a single
/// connector peer, while `peer = None` accepts any relayed peer and binds
/// channels lazily on the first reply (listener mode).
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
    pub async fn allocate(relay: &MeshRelayConfig, peer: Option<SocketAddr>) -> Result<Arc<Self>> {
        let allocation = TurnClient::allocate_with_config(
            &relay.server,
            &relay.credentials,
            relay.transport(),
            relay.turn.clone(),
        )
        .await
        .map_err(|error| relay_error("TURN allocation failed", error))?;
        Self::from_allocation(allocation, peer).await
    }

    /// Wrap an existing allocation.
    pub async fn from_allocation(
        allocation: TurnAllocation,
        peer: Option<SocketAddr>,
    ) -> Result<Arc<Self>> {
        if let Some(peer) = peer {
            allocation
                .create_permission(peer)
                .await
                .map_err(|error| relay_error("TURN CreatePermission failed", error))?;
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

    /// Allow datagrams from `peer` through the relay.
    ///
    /// TURN permissions are keyed by IP. A listener behind a relay must call
    /// this for the peer's source IP (normally its relay server address) before
    /// the peer's QUIC Initial can arrive.
    pub async fn authorize_peer(&self, peer: SocketAddr) -> Result<()> {
        self.allocation
            .create_permission(peer)
            .await
            .map_err(|error| relay_error("TURN CreatePermission failed", error))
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

/// Direct-first, TURN-second QUIC path selection.
pub struct MeshQuicDirector<'a> {
    /// Connector carrying the local mesh identity.
    pub connector: &'a QuicTunnelConnector,
    /// Relay credentials, when a relay candidate is available.
    pub relay: Option<&'a MeshRelayConfig>,
}

impl<'a> MeshQuicDirector<'a> {
    /// Connect to `peer` directly when `direct` is present, then through the
    /// TURN relay when the direct attempt fails and `relay` is present.
    ///
    /// Returns the established link and the selected path. There is no
    /// WireGuard fallback here: an explicit QUIC request fails with a typed
    /// error when both paths fail.
    pub async fn connect(
        &self,
        peer: &MeshNode,
        direct: Option<&TunnelDescriptor>,
        relay: Option<&TunnelDescriptor>,
    ) -> Result<(QuicMeshLink, MeshQuicPath)> {
        let mut direct_error = None;
        if let Some(descriptor) = direct {
            match self.connector.connect(peer.clone(), descriptor).await {
                Ok(link) => return Ok((link, MeshQuicPath::Direct)),
                Err(error) if relay_fallback_eligible(&error) => direct_error = Some(error),
                Err(error) => return Err(error),
            }
        }

        let Some(relay_config) = self.relay else {
            return Err(direct_error.unwrap_or_else(|| {
                MeshError::TransportUnavailable(
                    "no direct QUIC path and no TURN relay configured".to_owned(),
                )
            }));
        };
        let Some(descriptor) = relay else {
            return Err(direct_error.unwrap_or_else(|| {
                MeshError::RelayUnavailable("peer advertises no QUIC relay endpoint".to_owned())
            }));
        };

        match self
            .connector
            .connect_via_relay(peer.clone(), descriptor, relay_config)
            .await
        {
            Ok(link) => Ok((link, MeshQuicPath::Relay)),
            Err(relay_error) => {
                let direct = direct_error
                    .map(|error| format!("; direct QUIC failed: {error}"))
                    .unwrap_or_default();
                Err(MeshError::RelayUnavailable(format!(
                    "TURN relayed QUIC failed: {relay_error}{direct}"
                )))
            }
        }
    }
}

fn relay_fallback_eligible(error: &MeshError) -> bool {
    !matches!(
        error,
        MeshError::TransportInvalid(_)
            | MeshError::TransportUnsupported(_)
            | MeshError::TunnelUnauthenticated(_)
    )
}

/// Allocation lifetime used by tests and diagnostics.
pub const DEFAULT_RELAY_LIFETIME: Duration = ozma_turn::DEFAULT_LIFETIME;
