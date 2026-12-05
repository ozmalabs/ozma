// SPDX-License-Identifier: AGPL-3.0-only
//! In-process STUN/TURN server for unit and integration tests.
//!
//! This is intentionally small and permissive: it implements the subset of
//! RFC 5766 the native client uses, validates long-term credentials, can rotate
//! its nonce to exercise 438 handling, and can emit deliberately malformed
//! responses. It must never be enabled in a shipping build.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rand::RngCore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::task::JoinHandle;

use crate::crypto::long_term_key;
use crate::message::{
    attr, encode_channel_data, parse_channel_data, Attribute, Class, IntegrityProfile, Message,
    Method, TRANSACTION_ID_LEN,
};
use crate::server::{TurnServer, TurnTransport};

/// Shape of MESSAGE-INTEGRITY on an authenticated success response.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SuccessIntegrity {
    /// MESSAGE-INTEGRITY covers the final attribute.
    #[default]
    Valid,
    /// No MESSAGE-INTEGRITY attribute.
    Missing,
    /// A valid MESSAGE-INTEGRITY followed by an unauthenticated attribute.
    AppendedAttribute,
    /// Header length ends before the MESSAGE-INTEGRITY attribute.
    TruncatedHeader,
    /// Valid MESSAGE-INTEGRITY and a corrupt FINGERPRINT.
    BadFingerprint,
}

/// Behaviour of the fake server.
#[derive(Clone, Debug)]
pub struct TestServerConfig {
    /// Accepted username.
    pub username: String,
    /// Accepted password.
    pub password: String,
    /// Realm returned in 401/438 responses.
    pub realm: String,
    /// Granted allocation lifetime in seconds.
    pub lifetime: u32,
    /// Rotate the nonce after this many authenticated requests. `None` keeps a
    /// stable nonce.
    pub rotate_nonce_after: Option<u64>,
    /// Respond to Allocate with an undecodable STUN message.
    pub malformed_response: bool,
    /// Damage the integrity attributes on the Allocate success response.
    pub success_integrity: SuccessIntegrity,
    /// Integrity profile the server verifies and emits.
    pub integrity_profile: IntegrityProfile,
    /// Initial nonce suffix.
    pub nonce_seed: u64,
}

impl Default for TestServerConfig {
    fn default() -> Self {
        Self {
            username: "test-user".to_string(),
            password: "test-password".to_string(),
            realm: "ozma.test".to_string(),
            lifetime: 600,
            rotate_nonce_after: None,
            malformed_response: false,
            success_integrity: SuccessIntegrity::Valid,
            integrity_profile: IntegrityProfile::Sha1,
            nonce_seed: 1,
        }
    }
}

/// Counters exposed to tests.
#[derive(Debug, Default)]
pub struct TestServerStats {
    /// All received frames, including ChannelData.
    pub requests: AtomicU64,
    /// Binding requests answered.
    pub binding_requests: AtomicU64,
    /// Successful allocations.
    pub allocations: AtomicU64,
    /// Live allocations.
    pub active_allocations: AtomicUsize,
    /// Refresh LIFETIME=0 releases.
    pub releases: AtomicU64,
    /// Requests rejected for missing or bad credentials.
    pub unauthorized: AtomicU64,
    /// Responses that advertised a rotated nonce.
    pub stale_nonces: AtomicU64,
    /// Successful ChannelBind requests.
    pub channel_binds: AtomicU64,
    /// Successful CreatePermission requests.
    pub permissions: AtomicU64,
    /// Datagrams forwarded from a client to a peer.
    pub relayed_to_peer: AtomicU64,
    /// Datagrams forwarded from a peer to a client.
    pub relayed_to_client: AtomicU64,
}

impl TestServerStats {
    /// Total allocations created.
    pub fn allocations(&self) -> u64 {
        self.allocations.load(Ordering::Acquire)
    }

    /// Live allocations.
    pub fn active_allocations(&self) -> usize {
        self.active_allocations.load(Ordering::Acquire)
    }

    /// Releases observed.
    pub fn releases(&self) -> u64 {
        self.releases.load(Ordering::Acquire)
    }

    /// Binding requests answered.
    pub fn binding_requests(&self) -> u64 {
        self.binding_requests.load(Ordering::Acquire)
    }

    /// Requests rejected for credentials.
    pub fn unauthorized(&self) -> u64 {
        self.unauthorized.load(Ordering::Acquire)
    }

    /// Stale-nonce responses sent.
    pub fn stale_nonces(&self) -> u64 {
        self.stale_nonces.load(Ordering::Acquire)
    }

    /// Successful ChannelBind requests.
    pub fn channel_binds(&self) -> u64 {
        self.channel_binds.load(Ordering::Acquire)
    }

    /// Datagrams forwarded client-to-peer and peer-to-client.
    pub fn relayed(&self) -> (u64, u64) {
        (
            self.relayed_to_peer.load(Ordering::Acquire),
            self.relayed_to_client.load(Ordering::Acquire),
        )
    }
}

/// A running fake server.
pub struct TestTurnServer {
    address: SocketAddr,
    stats: Arc<TestServerStats>,
    shutdown: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl TestTurnServer {
    /// Start a UDP server with the default configuration.
    pub async fn start_udp() -> Self {
        Self::start_udp_with(TestServerConfig::default()).await
    }

    /// Start a UDP server with explicit configuration.
    pub async fn start_udp_with(config: TestServerConfig) -> Self {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.expect("bind UDP"));
        let address = socket.local_addr().expect("UDP address");
        let (shutdown, receiver) = watch::channel(false);
        let stats = Arc::new(TestServerStats::default());
        let inner = Arc::new(ServerInner::new(config, Arc::clone(&stats), receiver));
        let task = tokio::spawn(run_udp(Arc::clone(&socket), inner));
        Self {
            address,
            stats,
            shutdown,
            task,
        }
    }

    /// Start a TCP server with the default configuration.
    pub async fn start_tcp() -> Self {
        Self::start_tcp_with(TestServerConfig::default()).await
    }

    /// Start a TCP server with explicit configuration.
    pub async fn start_tcp_with(config: TestServerConfig) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind TCP");
        let address = listener.local_addr().expect("TCP address");
        let (shutdown, receiver) = watch::channel(false);
        let stats = Arc::new(TestServerStats::default());
        let inner = Arc::new(ServerInner::new(config, Arc::clone(&stats), receiver));
        let task = tokio::spawn(run_tcp(listener, inner));
        Self {
            address,
            stats,
            shutdown,
            task,
        }
    }

    /// Bound address.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Server URL for a TURN client.
    pub fn turn_server(&self, transport: TurnTransport) -> TurnServer {
        TurnServer {
            host: self.address.ip().to_string(),
            port: self.address.port(),
            transport,
        }
    }

    /// Counters.
    pub fn stats(&self) -> &Arc<TestServerStats> {
        &self.stats
    }
}

impl Drop for TestTurnServer {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        self.task.abort();
    }
}

struct ServerInner {
    config: TestServerConfig,
    stats: Arc<TestServerStats>,
    nonce: Mutex<String>,
    auth_count: AtomicU64,
    shutdown: watch::Receiver<bool>,
}

impl ServerInner {
    fn new(
        config: TestServerConfig,
        stats: Arc<TestServerStats>,
        shutdown: watch::Receiver<bool>,
    ) -> Self {
        Self {
            nonce: Mutex::new(format!("nonce-{}", config.nonce_seed)),
            config,
            stats,
            auth_count: AtomicU64::new(0),
            shutdown,
        }
    }

    fn key(&self) -> [u8; 16] {
        long_term_key(
            &self.config.username,
            &self.config.realm,
            &self.config.password,
        )
    }

    fn is_shutdown(&self) -> bool {
        *self.shutdown.borrow()
    }
}

struct Allocation {
    relay: Arc<UdpSocket>,
    state: Arc<Mutex<AllocState>>,
    pump: JoinHandle<()>,
    stats: Arc<TestServerStats>,
}

impl Drop for Allocation {
    fn drop(&mut self) {
        self.pump.abort();
        self.stats.active_allocations.fetch_sub(1, Ordering::AcqRel);
    }
}

struct AllocState {
    permissions: HashSet<IpAddr>,
    channels: HashMap<u16, SocketAddr>,
    expires: Instant,
    lifetime: u32,
}

#[derive(Default)]
struct UdpClient {
    allocation: Option<Allocation>,
    out: Option<mpsc::UnboundedSender<Vec<u8>>>,
}

async fn run_udp(socket: Arc<UdpSocket>, inner: Arc<ServerInner>) {
    let mut clients: HashMap<SocketAddr, UdpClient> = HashMap::new();
    let mut buffer = vec![0u8; 65_535];
    loop {
        if inner.is_shutdown() {
            return;
        }
        let received = tokio::select! {
            result = socket.recv_from(&mut buffer) => result,
            _ = tokio::time::sleep(Duration::from_millis(50)) => continue,
        };
        let Ok((length, peer)) = received else {
            continue;
        };
        inner.stats.requests.fetch_add(1, Ordering::Relaxed);
        let client = clients.entry(peer).or_insert_with(|| {
            let (out, receiver) = mpsc::unbounded_channel();
            spawn_udp_writer(Arc::clone(&socket), peer, receiver);
            UdpClient {
                allocation: None,
                out: Some(out),
            }
        });
        let Some(out) = client.out.clone() else {
            continue;
        };
        handle_packet(
            &inner,
            &buffer[..length],
            peer,
            &mut client.allocation,
            &out,
        )
        .await;
    }
}

fn spawn_udp_writer(
    socket: Arc<UdpSocket>,
    peer: SocketAddr,
    mut receiver: mpsc::UnboundedReceiver<Vec<u8>>,
) {
    tokio::spawn(async move {
        while let Some(bytes) = receiver.recv().await {
            if socket.send_to(&bytes, peer).await.is_err() {
                return;
            }
        }
    });
}

async fn run_tcp(listener: TcpListener, inner: Arc<ServerInner>) {
    loop {
        if inner.is_shutdown() {
            return;
        }
        let accepted = tokio::select! {
            result = listener.accept() => result,
            _ = tokio::time::sleep(Duration::from_millis(50)) => continue,
        };
        let Ok((stream, peer)) = accepted else {
            continue;
        };
        let inner = Arc::clone(&inner);
        tokio::spawn(async move {
            if let Err(error) = serve_tcp(stream, peer, inner).await {
                tracing::debug!(error = %error, "fake TURN TCP session ended");
            }
        });
    }
}

async fn serve_tcp(
    stream: TcpStream,
    peer: SocketAddr,
    inner: Arc<ServerInner>,
) -> std::io::Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    let (out, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let writer_task = tokio::spawn(async move {
        while let Some(payload) = out_rx.recv().await {
            write_frame(&mut writer, &payload).await.ok();
        }
    });
    let mut allocation = None;
    loop {
        let Ok(payload) = read_message(&mut reader).await else {
            break;
        };
        inner.stats.requests.fetch_add(1, Ordering::Relaxed);
        handle_packet(&inner, &payload, peer, &mut allocation, &out).await;
    }
    writer_task.abort();
    Ok(())
}

/// STUN and ChannelData each carry their own length; no extra prefix.
async fn read_message(reader: &mut tokio::net::tcp::OwnedReadHalf) -> std::io::Result<Vec<u8>> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header).await?;
    let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
    let total = match header[0] & 0xC0 {
        0x00 => 20 + length,
        0x40 => 4 + ((length + 3) & !3),
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unknown TURN stream frame",
            ))
        }
    };
    let mut payload = vec![0u8; total];
    payload[..4].copy_from_slice(&header);
    reader.read_exact(&mut payload[4..]).await?;
    Ok(payload)
}

async fn write_frame(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    payload: &[u8],
) -> std::io::Result<()> {
    writer.write_all(payload).await?;
    writer.flush().await
}

enum AuthResult {
    Missing,
    Bad,
    Stale,
    UnsupportedProfile,
    Ok,
}

async fn authenticate(inner: &ServerInner, message: &Message, raw: &[u8]) -> AuthResult {
    if inner.config.integrity_profile == IntegrityProfile::Sha1
        && message.attribute(attr::MESSAGE_INTEGRITY_SHA256).is_some()
    {
        return AuthResult::UnsupportedProfile;
    }
    let Some(username) = message
        .attribute(attr::USERNAME)
        .and_then(Attribute::as_str)
    else {
        return AuthResult::Missing;
    };
    let Some(realm) = message.attribute(attr::REALM).and_then(Attribute::as_str) else {
        return AuthResult::Missing;
    };
    let Some(nonce) = message.attribute(attr::NONCE).and_then(Attribute::as_str) else {
        return AuthResult::Missing;
    };
    let current = inner.nonce.lock().await.clone();
    if nonce != current {
        inner.stats.stale_nonces.fetch_add(1, Ordering::Relaxed);
        return AuthResult::Stale;
    }
    if username != inner.config.username
        || realm != inner.config.realm
        || !Message::verify_integrity_profile(raw, &inner.key(), inner.config.integrity_profile)
    {
        return AuthResult::Bad;
    }
    let count = inner.auth_count.fetch_add(1, Ordering::AcqRel) + 1;
    if let Some(threshold) = inner.config.rotate_nonce_after {
        if count == threshold {
            let mut nonce = inner.nonce.lock().await;
            *nonce = format!("nonce-{}", inner.config.nonce_seed + count);
        }
    }
    AuthResult::Ok
}

async fn handle_packet(
    inner: &ServerInner,
    raw: &[u8],
    client: SocketAddr,
    allocation: &mut Option<Allocation>,
    out: &mpsc::UnboundedSender<Vec<u8>>,
) {
    if raw.is_empty() {
        return;
    }
    if raw[0] & 0xC0 == 0x40 {
        let Some((channel, data)) = parse_channel_data(raw) else {
            return;
        };
        let Some(allocation) = allocation.as_ref() else {
            return;
        };
        let peer = allocation
            .state
            .lock()
            .await
            .channels
            .get(&channel)
            .copied();
        if let Some(peer) = peer {
            if allocation.relay.send_to(data, peer).await.is_ok() {
                inner.stats.relayed_to_peer.fetch_add(1, Ordering::Relaxed);
            }
        }
        return;
    }
    let Ok(message) = Message::decode(raw) else {
        return;
    };
    match message.class {
        Class::Request => {}
        Class::Indication if message.method == Method::Send => {
            handle_send_indication(inner, &message, allocation).await;
            return;
        }
        _ => return,
    }
    match message.method {
        Method::Binding => {
            let mut response = Message::success(&message);
            response.attributes.push(Attribute::xor_address(
                attr::XOR_MAPPED_ADDRESS,
                client,
                &message.transaction_id,
            ));
            let _ = out.send(response.encode());
            inner.stats.binding_requests.fetch_add(1, Ordering::Relaxed);
        }
        Method::Allocate => {
            if inner.config.malformed_response {
                // Header claims four attribute bytes but the body is missing.
                let mut malformed = vec![0u8; 20];
                let message_type = crate::message::encode_type(Method::Allocate, Class::Success);
                malformed[0..2].copy_from_slice(&message_type.to_be_bytes());
                malformed[2..4].copy_from_slice(&4u16.to_be_bytes());
                malformed[4..8].copy_from_slice(&crate::message::MAGIC_COOKIE.to_be_bytes());
                let _ = out.send(malformed);
                return;
            }
            match authenticate(inner, &message, raw).await {
                AuthResult::Ok => {
                    if allocation.is_some() {
                        send_error(&message, 437, "Allocation Mismatch", out);
                        return;
                    }
                    match create_allocation(inner, client, out).await {
                        Ok(created) => {
                            let mut response = Message::success(&message);
                            response.attributes.push(Attribute::xor_address(
                                attr::XOR_RELAYED_ADDRESS,
                                created.relay_addr,
                                &message.transaction_id,
                            ));
                            response.attributes.push(Attribute::xor_address(
                                attr::XOR_MAPPED_ADDRESS,
                                client,
                                &message.transaction_id,
                            ));
                            response
                                .attributes
                                .push(Attribute::lifetime(created.lifetime));
                            *allocation = Some(created.allocation);
                            let _ = out.send(encode_success_response(inner, &response));
                            inner.stats.allocations.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(error) => {
                            tracing::debug!(error = %error, "fake TURN relay bind failed");
                            send_error(&message, 508, "Insufficient Capacity", out);
                        }
                    }
                }
                AuthResult::Missing => {
                    inner.stats.unauthorized.fetch_add(1, Ordering::Relaxed);
                    send_challenge(inner, &message, 401, "Unauthorized", out).await;
                }
                AuthResult::Bad => {
                    inner.stats.unauthorized.fetch_add(1, Ordering::Relaxed);
                    send_challenge(inner, &message, 401, "Unauthorized", out).await;
                }
                AuthResult::Stale => {
                    send_challenge(inner, &message, 438, "Stale Nonce", out).await;
                }
                AuthResult::UnsupportedProfile => {
                    send_error(&message, 420, "Unknown Attribute", out);
                }
            }
        }
        Method::Refresh => {
            match authenticate(inner, &message, raw).await {
                AuthResult::Ok => {}
                AuthResult::Stale => {
                    send_challenge(inner, &message, 438, "Stale Nonce", out).await;
                    return;
                }
                AuthResult::UnsupportedProfile => {
                    send_error(&message, 420, "Unknown Attribute", out);
                    return;
                }
                _ => {
                    inner.stats.unauthorized.fetch_add(1, Ordering::Relaxed);
                    send_challenge(inner, &message, 401, "Unauthorized", out).await;
                    return;
                }
            }
            if take_expired(allocation).await {
                send_error(&message, 437, "Allocation Mismatch", out);
                return;
            }
            let lifetime = message
                .attribute(attr::LIFETIME)
                .and_then(Attribute::as_u32)
                .unwrap_or(inner.config.lifetime);
            if lifetime == 0 {
                if allocation.take().is_none() {
                    send_error(&message, 437, "Allocation Mismatch", out);
                    return;
                }
                inner.stats.releases.fetch_add(1, Ordering::Relaxed);
                let mut response = Message::success(&message);
                response.attributes.push(Attribute::lifetime(0));
                let _ =
                    out.send(response.encode_with_integrity_profile(
                        &inner.key(),
                        inner.config.integrity_profile,
                    ));
                return;
            }
            let Some(existing) = allocation.as_ref() else {
                send_error(&message, 437, "Allocation Mismatch", out);
                return;
            };
            {
                let mut state = existing.state.lock().await;
                state.lifetime = lifetime.min(3600);
                state.expires = Instant::now() + Duration::from_secs(u64::from(state.lifetime));
            }
            let granted = {
                let state = existing.state.lock().await;
                state.lifetime
            };
            let mut response = Message::success(&message);
            response.attributes.push(Attribute::lifetime(granted));
            let _ = out.send(
                response
                    .encode_with_integrity_profile(&inner.key(), inner.config.integrity_profile),
            );
        }
        Method::CreatePermission => {
            match authenticate(inner, &message, raw).await {
                AuthResult::Ok => {}
                AuthResult::UnsupportedProfile => {
                    send_error(&message, 420, "Unknown Attribute", out);
                    return;
                }
                _ => {
                    send_challenge(inner, &message, 401, "Unauthorized", out).await;
                    return;
                }
            }
            if take_expired(allocation).await {
                send_error(&message, 437, "Allocation Mismatch", out);
                return;
            }
            let Some(existing) = allocation.as_ref() else {
                send_error(&message, 437, "Allocation Mismatch", out);
                return;
            };
            let peers: Vec<SocketAddr> = message
                .attributes
                .iter()
                .filter_map(|attribute| attribute.parse_xor_address(&message.transaction_id))
                .collect();
            if peers.is_empty() {
                send_error(&message, 400, "Bad Request", out);
                return;
            }
            {
                let mut state = existing.state.lock().await;
                for peer in &peers {
                    state.permissions.insert(peer.ip());
                }
            }
            inner.stats.permissions.fetch_add(1, Ordering::Relaxed);
            let response = Message::success(&message);
            let _ = out.send(
                response
                    .encode_with_integrity_profile(&inner.key(), inner.config.integrity_profile),
            );
        }
        Method::ChannelBind => {
            match authenticate(inner, &message, raw).await {
                AuthResult::Ok => {}
                AuthResult::UnsupportedProfile => {
                    send_error(&message, 420, "Unknown Attribute", out);
                    return;
                }
                _ => {
                    send_challenge(inner, &message, 401, "Unauthorized", out).await;
                    return;
                }
            }
            if take_expired(allocation).await {
                send_error(&message, 437, "Allocation Mismatch", out);
                return;
            }
            let Some(existing) = allocation.as_ref() else {
                send_error(&message, 437, "Allocation Mismatch", out);
                return;
            };
            let channel = message
                .attribute(attr::CHANNEL_NUMBER)
                .and_then(Attribute::as_u16);
            let peer = message
                .attribute(attr::XOR_PEER_ADDRESS)
                .and_then(|attribute| attribute.parse_xor_address(&message.transaction_id));
            let (Some(channel), Some(peer)) = (channel, peer) else {
                send_error(&message, 400, "Bad Request", out);
                return;
            };
            if !(0x4000..=0x7FFF).contains(&channel) {
                send_error(&message, 400, "Bad Request", out);
                return;
            }
            {
                let mut state = existing.state.lock().await;
                state.channels.insert(channel, peer);
                state.permissions.insert(peer.ip());
            }
            inner.stats.channel_binds.fetch_add(1, Ordering::Relaxed);
            let response = Message::success(&message);
            let _ = out.send(
                response
                    .encode_with_integrity_profile(&inner.key(), inner.config.integrity_profile),
            );
        }
        _ => send_error(&message, 400, "Bad Request", out),
    }
}

async fn take_expired(allocation: &mut Option<Allocation>) -> bool {
    let expired = match allocation.as_ref() {
        Some(existing) => Instant::now() >= existing.state.lock().await.expires,
        None => false,
    };
    if expired {
        *allocation = None;
    }
    expired
}

async fn create_allocation(
    inner: &ServerInner,
    client: SocketAddr,
    out: &mpsc::UnboundedSender<Vec<u8>>,
) -> std::io::Result<CreatedAllocation> {
    let bind = if client.is_ipv4() {
        "127.0.0.1:0"
    } else {
        "[::1]:0"
    };
    let relay = Arc::new(UdpSocket::bind(bind).await?);
    let relay_addr = relay.local_addr()?;
    let lifetime = inner.config.lifetime.min(3600);
    let state = Arc::new(Mutex::new(AllocState {
        permissions: HashSet::new(),
        channels: HashMap::new(),
        expires: Instant::now() + Duration::from_secs(u64::from(lifetime)),
        lifetime,
    }));
    let pump = spawn_relay_pump(
        Arc::clone(&relay),
        Arc::clone(&state),
        out.clone(),
        Arc::clone(&inner.stats),
        inner.shutdown.clone(),
    );
    inner
        .stats
        .active_allocations
        .fetch_add(1, Ordering::AcqRel);
    Ok(CreatedAllocation {
        allocation: Allocation {
            relay,
            state,
            pump,
            stats: Arc::clone(&inner.stats),
        },
        relay_addr,
        lifetime,
    })
}

struct CreatedAllocation {
    allocation: Allocation,
    relay_addr: SocketAddr,
    lifetime: u32,
}

fn spawn_relay_pump(
    relay: Arc<UdpSocket>,
    state: Arc<Mutex<AllocState>>,
    out: mpsc::UnboundedSender<Vec<u8>>,
    stats: Arc<TestServerStats>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut buffer = vec![0u8; 65_535];
        loop {
            if *shutdown.borrow() {
                return;
            }
            let received = tokio::select! {
                result = relay.recv_from(&mut buffer) => result,
                _ = shutdown.changed() => return,
            };
            let Ok((length, peer)) = received else {
                return;
            };
            let (channel, permitted) = {
                let state = state.lock().await;
                if Instant::now() >= state.expires {
                    return;
                }
                (
                    state
                        .channels
                        .iter()
                        .find_map(|(channel, bound)| (*bound == peer).then_some(*channel)),
                    state.permissions.contains(&peer.ip()),
                )
            };
            if !permitted {
                continue;
            }
            let frame = if let Some(channel) = channel {
                encode_channel_data(channel, &buffer[..length])
            } else {
                let transaction_id = random_transaction_id();
                Message::indication(Method::Data, transaction_id)
                    .with(Attribute::xor_address(
                        attr::XOR_PEER_ADDRESS,
                        peer,
                        &transaction_id,
                    ))
                    .with(Attribute::data(&buffer[..length]))
                    .encode()
            };
            if out.send(frame).is_err() {
                return;
            }
            stats.relayed_to_client.fetch_add(1, Ordering::Relaxed);
        }
    })
}

async fn handle_send_indication(
    inner: &ServerInner,
    message: &Message,
    allocation: &Option<Allocation>,
) {
    let Some(allocation) = allocation else {
        return;
    };
    let Some(peer) = message
        .attribute(attr::XOR_PEER_ADDRESS)
        .and_then(|attribute| attribute.parse_xor_address(&message.transaction_id))
    else {
        return;
    };
    let Some(data) = message
        .attribute(attr::DATA)
        .map(|attribute| attribute.value.as_slice())
    else {
        return;
    };
    let permitted = allocation
        .state
        .lock()
        .await
        .permissions
        .contains(&peer.ip());
    if !permitted {
        return;
    }
    if allocation.relay.send_to(data, peer).await.is_ok() {
        inner.stats.relayed_to_peer.fetch_add(1, Ordering::Relaxed);
    }
}

fn send_error(request: &Message, code: u16, reason: &str, out: &mpsc::UnboundedSender<Vec<u8>>) {
    let response = Message::error(request, code, reason);
    let _ = out.send(response.encode());
}

/// Encode an authenticated success response, optionally damaging its integrity
/// attributes to exercise client-side validation.
fn encode_success_response(inner: &ServerInner, response: &Message) -> Vec<u8> {
    let key = inner.key();
    match inner.config.success_integrity {
        SuccessIntegrity::Valid => {
            response.encode_with_integrity_profile(&key, inner.config.integrity_profile)
        }
        SuccessIntegrity::Missing => response.encode(),
        SuccessIntegrity::AppendedAttribute => {
            let mut raw =
                response.encode_with_integrity_profile(&key, inner.config.integrity_profile);
            raw.extend_from_slice(&attr::SOFTWARE.to_be_bytes());
            raw.extend_from_slice(&4u16.to_be_bytes());
            raw.extend_from_slice(b"evil");
            let length = u16::try_from(raw.len() - crate::message::HEADER_LEN)
                .expect("test response fits a STUN header");
            raw[2..4].copy_from_slice(&length.to_be_bytes());
            raw
        }
        SuccessIntegrity::TruncatedHeader => {
            let mut raw =
                response.encode_with_integrity_profile(&key, inner.config.integrity_profile);
            let length = u16::try_from(raw.len() - crate::message::HEADER_LEN - 4)
                .expect("test response fits a STUN header");
            raw[2..4].copy_from_slice(&length.to_be_bytes());
            raw
        }
        SuccessIntegrity::BadFingerprint => {
            let mut raw = crate::message::append_fingerprint(
                response.encode_with_integrity_profile(&key, inner.config.integrity_profile),
            );
            let last = raw.len() - 1;
            raw[last] ^= 1;
            raw
        }
    }
}

async fn send_challenge(
    inner: &ServerInner,
    request: &Message,
    code: u16,
    reason: &str,
    out: &mpsc::UnboundedSender<Vec<u8>>,
) {
    let nonce = inner.nonce.lock().await.clone();
    let mut response = Message::error(request, code, reason);
    response
        .attributes
        .push(Attribute::text(attr::REALM, inner.config.realm.as_str()));
    response
        .attributes
        .push(Attribute::text(attr::NONCE, nonce.as_str()));
    let _ = out.send(response.encode());
}

fn random_transaction_id() -> [u8; TRANSACTION_ID_LEN] {
    let mut id = [0u8; TRANSACTION_ID_LEN];
    rand::rngs::OsRng.fill_bytes(&mut id);
    id
}
