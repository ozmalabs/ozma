// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Native QUIC session service.
//!
//! One QUIC connection carries a session's typed channels:
//! reliable control/input on the QUIC stream, unreliable video/audio on QUIC
//! datagrams. The node verifies the controller-issued session token in the
//! first `Hello`, then runs the fake media pipeline while the client is
//! attached. Real V4L2 capture replaces the fake source without changing this
//! control contract.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use async_trait::async_trait;
use bytes::Bytes;
use ozma_client_core::VideoAssembler;
use ozma_display_protocol::{scene_convert, DisplayMessage};
use ozma_media::{
    CaptureSource, FakeCapture, Frame, FrameFormat, MediaError, Pipeline, PipelineConfig,
    RunningPipeline,
};
use ozma_protocol::scene::{DisplayCapabilities, DisplayProfile};
use ozma_protocol::{
    ApiError, ChannelKind, ClientId, ControlMessage, DisplayId, EndReason, InputEvent, Permission,
    ProtocolVersion, SessionEvent, SessionId, TransportCandidate, TransportCandidateKind,
    TransportMode, TurnRelay, WireFormat, CURRENT_PROTOCOL_VERSION,
};
use ozma_transport::TurnRelayConfig;
use ozma_transport::{
    ChannelId, CloseReason, QuicConfig, QuicServer, SelfSignedCertificate, SessionTransport,
    TransportEvent,
};
#[cfg(feature = "webtransport")]
use ozma_transport::{ChannelMap, WebTransportConfig, WebTransportServer};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio::time::{interval, timeout, Interval};
use tracing::{debug, info, warn};

use crate::audio_runtime::AudioRuntime;
use crate::backend::SessionBackend;
#[cfg(feature = "resident-nvenc")]
mod adaptive_avc;
mod cpu_avc;
pub(crate) mod shared;
use crate::client_capture::{ClientCaptureHub, MAX_CAMERA_ACCESS_UNIT};
#[cfg(feature = "resident-nvenc")]
pub use adaptive_avc::ProviderEvent;
use shared::VideoFeed;
pub use shared::{AvcTiming, ReadTrace};

/// A bound QUIC listener plus the certificate information clients need.
pub struct QuicRuntime {
    server: QuicServer,
    advertised: SocketAddr,
    certificate_der: Vec<u8>,
    fingerprint: String,
    relay: Option<RelayRuntime>,
}

struct RelayRuntime {
    server: QuicServer,
    candidate: TransportCandidate,
}

impl QuicRuntime {
    /// Bind the native QUIC listener on `port` (`0` for an ephemeral port).
    pub fn bind(port: u16) -> Result<Self> {
        Self::bind_on(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
    }

    /// Bind on an explicit address. Tests use loopback with port 0.
    pub fn bind_on(bind_addr: SocketAddr) -> Result<Self> {
        let server = QuicServer::bind(bind_addr).context("binding native QUIC listener")?;
        Self::from_server(server)
    }

    #[cfg(target_os = "linux")]
    pub fn bind_mesh(bind_addr: SocketAddr, interface: &str) -> Result<Self> {
        let certificate =
            SelfSignedCertificate::generate(&QuicConfig::default().certificate_names)?;
        Self::from_server(QuicServer::bind_mesh(bind_addr, interface, certificate)?)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn bind_mesh(_: SocketAddr, _: &str) -> Result<Self> {
        anyhow::bail!("offline mesh admission requires Linux interface binding")
    }

    fn from_server(server: QuicServer) -> Result<Self> {
        let local = server.local_addr().context("reading QUIC local address")?;
        let advertised = advertised_address(local);
        let certificate_der = server.certificate_der().to_vec();
        let fingerprint = hex_sha256(&certificate_der);
        Ok(Self {
            server,
            advertised,
            certificate_der,
            fingerprint,
            relay: None,
        })
    }

    /// Bind the direct listener and, when TURN is configured, a QUIC listener
    /// over a successful TURN allocation.
    ///
    /// Both listeners share one certificate so a client pins the same identity
    /// on either path. A failed allocation is logged and leaves the node
    /// direct-only; no relay candidate is fabricated.
    pub async fn bind_with_relay(
        bind_addr: SocketAddr,
        relay: Option<&TurnRelayConfig>,
    ) -> Result<Self> {
        let config = QuicConfig::default();
        let certificate = SelfSignedCertificate::generate(&config.certificate_names)
            .context("generating the native QUIC certificate")?;
        let server = QuicServer::bind_with_certificate(
            bind_addr,
            config.clone(),
            ozma_transport::ChannelMap::default_session(),
            certificate.clone(),
        )
        .context("binding native QUIC listener")?;
        let local = server.local_addr().context("reading QUIC local address")?;
        let advertised = advertised_address(local);
        let certificate_der = server.certificate_der().to_vec();
        let fingerprint = hex_sha256(&certificate_der);

        let relay = match relay {
            Some(relay) => match QuicServer::bind_relay(
                relay,
                config,
                ozma_transport::ChannelMap::default_session(),
                certificate,
            )
            .await
            {
                Ok(relay_server) => match relay_server.relay_addr() {
                    Some(endpoint) => {
                        let lifetime = relay_server
                            .relay_lifetime()
                            .unwrap_or_default()
                            .as_secs()
                            .max(1);
                        Some(RelayRuntime {
                            server: relay_server,
                            candidate: TransportCandidate {
                                kind: TransportCandidateKind::Relay,
                                mode: TransportMode::Quic,
                                endpoint: endpoint.to_string(),
                                priority: ozma_transport::RELAY_PRIORITY,
                                expires_at: now_millis().saturating_add(lifetime * 1000),
                                certificate_fingerprint: Some(fingerprint.clone()),
                                relay: Some(TurnRelay {
                                    server: relay.server_authority(),
                                    realm: String::new(),
                                    nonce: String::new(),
                                    username: relay.credentials.username.clone(),
                                    credential: relay.credentials.password.clone(),
                                    transport: TransportMode::Relay,
                                    ttl_seconds: lifetime,
                                    permission_ips: Vec::new(),
                                }),
                            },
                        })
                    }
                    None => {
                        warn!("TURN relay listener returned no allocation; staying direct-only");
                        None
                    }
                },
                Err(error) => {
                    warn!(error = %error, "TURN relay allocation failed; node stays direct-only");
                    None
                }
            },
            None => None,
        };

        Ok(Self {
            server,
            advertised,
            certificate_der,
            fingerprint,
            relay,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.advertised
    }

    pub fn endpoint(&self) -> String {
        self.advertised.to_string()
    }

    pub fn certificate_der(&self) -> &[u8] {
        &self.certificate_der
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// The relay candidate, present only while its allocation is alive.
    pub fn relay_candidate(&self) -> Option<TransportCandidate> {
        let relay = self.relay.as_ref()?;
        let remaining = relay.server.relay_lifetime()?;
        if remaining.is_zero() {
            return None;
        }
        let mut candidate = relay.candidate.clone();
        candidate.expires_at = now_millis().saturating_add(remaining.as_millis() as u64);
        Some(candidate)
    }

    /// The relayed QUIC endpoint, present only after a successful allocation.
    pub fn relay_endpoint(&self) -> Option<SocketAddr> {
        self.relay
            .as_ref()
            .and_then(|relay| relay.server.relay_addr())
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn advertised_address(local: SocketAddr) -> SocketAddr {
    if local.ip().is_unspecified() {
        if let Ok(IpAddr::V4(ip)) = local_ip_address::local_ip() {
            return SocketAddr::new(IpAddr::V4(ip), local.port());
        }
    }
    local
}

/// A bound WebTransport (HTTP/3) listener for the browser client.
///
/// It carries the same channels as [`QuicRuntime`] but a separate ECDSA P-256
/// certificate with a 14-day validity, because browsers only accept short-lived
/// certificates through `serverCertificateHashes`. Clients pin
/// [`Self::fingerprint`] (or the DER from [`Self::certificate_der`]).
#[cfg(feature = "webtransport")]
pub struct WebTransportRuntime {
    server: WebTransportServer,
    advertised: SocketAddr,
    session_url: String,
    certificate_der: Vec<u8>,
    fingerprint: String,
}

#[cfg(feature = "webtransport")]
impl WebTransportRuntime {
    /// Bind the WebTransport listener on `port` (`0` for an ephemeral port).
    /// The default bind address is loopback; use [`Self::bind_on`] for another.
    pub fn bind(port: u16) -> Result<Self> {
        Self::bind_on(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
    }

    /// Bind on an explicit address. Tests use loopback with port 0.
    pub fn bind_on(bind_addr: SocketAddr) -> Result<Self> {
        // Resolve the address a LAN browser will dial *before* binding so the
        // certificate's SANs cover it; the port comes from the bound socket.
        let advertised_ip = if bind_addr.ip().is_unspecified() {
            local_ip_address::local_ip().unwrap_or(bind_addr.ip())
        } else {
            bind_addr.ip()
        };
        let mut config = WebTransportConfig::default();
        for address in [advertised_ip, bind_addr.ip()] {
            let name = address.to_string();
            if !config.certificate_names.contains(&name) {
                config.certificate_names.push(name);
            }
        }
        let server =
            WebTransportServer::bind_with_config(bind_addr, config, ChannelMap::default_session())
                .context("binding WebTransport listener")?;
        let advertised = SocketAddr::new(advertised_ip, server.local_addr().port());
        let session_url = webtransport_url(advertised, "/session");
        let certificate_der = server.certificate_der().to_vec();
        let fingerprint = server.fingerprint().to_string();
        tracing::debug!(
            local = %server.local_addr(),
            advertised = %advertised,
            url = %session_url,
            "WebTransport listener bound"
        );
        Ok(Self {
            server,
            advertised,
            session_url,
            certificate_der,
            fingerprint,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.advertised
    }

    /// The `https://host:port/session` URL advertised to browsers.
    pub fn endpoint(&self) -> String {
        self.session_url.clone()
    }

    /// The same value as [`Self::endpoint`], for symmetry with the API field.
    pub fn session_url(&self) -> &str {
        &self.session_url
    }

    pub fn certificate_der(&self) -> &[u8] {
        &self.certificate_der
    }

    /// Raw SHA-256 of the DER certificate, for `WebTransportClient` pinning.
    pub fn certificate_sha256(&self) -> [u8; 32] {
        self.server.certificate_sha256()
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}

#[cfg(feature = "webtransport")]
fn webtransport_url(address: SocketAddr, path: &str) -> String {
    let host = match address.ip() {
        IpAddr::V6(ip) => format!("[{ip}]"),
        IpAddr::V4(ip) => ip.to_string(),
    };
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    format!("https://{host}:{}{path}", address.port())
}

fn hex_sha256(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_micros().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Accept QUIC sessions until a listener fails. Each accepted connection runs
/// in its own task; a bad client cannot stop the listener.
pub async fn run(runtime: QuicRuntime, backend: Arc<SessionBackend>) -> Result<()> {
    let QuicRuntime { server, relay, .. } = runtime;
    match relay {
        Some(relay) => {
            info!(
                endpoint = %server.local_addr().map(|addr| addr.to_string()).unwrap_or_default(),
                relay = %relay.server.relay_addr().map(|addr| addr.to_string()).unwrap_or_default(),
                "Native QUIC session listeners ready"
            );
            tokio::select! {
                result = accept_loop(server, backend.clone(), SetupListener::Direct) => result,
                result = accept_loop(relay.server, backend, SetupListener::Relay) => result,
            }
        }
        None => accept_loop(server, backend, SetupListener::Direct).await,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SetupListener {
    Direct,
    Offline,
    Relay,
    #[cfg(feature = "webtransport")]
    Browser,
}

pub async fn run_offline(runtime: QuicRuntime, backend: Arc<SessionBackend>) -> Result<()> {
    accept_loop(runtime.server, backend, SetupListener::Offline).await
}

async fn accept_loop(
    server: QuicServer,
    backend: Arc<SessionBackend>,
    listener: SetupListener,
) -> Result<()> {
    loop {
        match server.accept().await {
            Ok(transport) => {
                let peer_address =
                    (listener == SetupListener::Offline).then(|| transport.remote_address().ip());
                let backend = backend.clone();
                tokio::spawn(async move {
                    if let Err(error) =
                        handle_connection_on(Box::new(transport), backend, listener, peer_address)
                            .await
                    {
                        debug!(error = %error, "QUIC session ended with error");
                    }
                });
            }
            Err(error) => {
                // `accept` uses the handshake timeout while waiting for a
                // client; an idle period is not a listener failure.
                if error.message.contains("closed") {
                    warn!(error = %error, "QUIC listener closed");
                    return Err(error.into());
                }
                debug!(error = %error, "no QUIC client yet; continuing to listen");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// Accept WebTransport sessions until the listener fails. Each accepted
/// connection runs the same [`handle_connection`] path as raw QUIC.
#[cfg(feature = "webtransport")]
pub async fn run_webtransport(
    runtime: WebTransportRuntime,
    backend: Arc<SessionBackend>,
) -> Result<()> {
    info!(
        endpoint = %runtime.endpoint(),
        fingerprint = %runtime.fingerprint(),
        "WebTransport session listener ready"
    );
    loop {
        match runtime.server.accept().await {
            Ok(transport) => {
                let backend = backend.clone();
                tokio::spawn(async move {
                    if let Err(error) = handle_connection_on(
                        Box::new(transport),
                        backend,
                        SetupListener::Browser,
                        None,
                    )
                    .await
                    {
                        debug!(error = %error, "WebTransport session ended with error");
                    }
                });
            }
            Err(error) => {
                // `accept` uses the handshake timeout while waiting for a
                // browser; an idle period is not a listener failure.
                if error.message.contains("closed") {
                    warn!(error = %error, "WebTransport listener closed");
                    return Err(error.into());
                }
                debug!(error = %error, "no WebTransport client yet; continuing to listen");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

#[cfg(test)]
async fn handle_connection(
    transport: Box<dyn SessionTransport>,
    backend: Arc<SessionBackend>,
) -> Result<()> {
    handle_connection_on(transport, backend, SetupListener::Direct, None).await
}

async fn handle_connection_on(
    transport: Box<dyn SessionTransport>,
    backend: Arc<SessionBackend>,
    listener: SetupListener,
    peer_address: Option<std::net::IpAddr>,
) -> Result<()> {
    let mut transport = transport;
    let (hello_session_id, hello_token, display, client_wire_formats, client_protocol) =
        timeout(Duration::from_secs(10), read_hello(&mut *transport))
            .await
            .context("timed out waiting for session Hello")??;

    // A peer that predates version negotiation omits the field; it spoke the
    // legacy minor of the current major. A different major cannot be served.
    let protocol = match client_protocol {
        Some(remote) => match ProtocolVersion::negotiate(CURRENT_PROTOCOL_VERSION, remote) {
            Ok(protocol) => protocol,
            Err(error) => {
                let _ = send_control(
                    &transport,
                    WireFormat::Json,
                    &ControlMessage::Error { error },
                )
                .await;
                let _ = transport
                    .close_with_reason(CloseReason::ProtocolError)
                    .await;
                return Ok(());
            }
        },
        None => ProtocolVersion::legacy(),
    };

    // Protobuf is preferred when both peers support it. A client that predates
    // negotiation sends no formats, so the JSON compatibility path is selected.
    let wire_format = WireFormat::negotiate(
        &[WireFormat::Protobuf, WireFormat::Json],
        &client_wire_formats,
    )
    .unwrap_or(WireFormat::Json);

    let claims = match backend.verify_token(&hello_token) {
        Ok(claims) => claims,
        Err(error) => {
            let _ = send_control(
                &transport,
                WireFormat::Json,
                &ControlMessage::Error { error },
            )
            .await;
            let _ = transport
                .close_with_reason(CloseReason::ProtocolError)
                .await;
            return Ok(());
        }
    };

    let session = match backend.manager().get(&claims.session_id) {
        Ok(session) => session,
        Err(error) => {
            let _ = send_control(
                &transport,
                WireFormat::Json,
                &ControlMessage::Error { error },
            )
            .await;
            let _ = transport
                .close_with_reason(CloseReason::ProtocolError)
                .await;
            return Ok(());
        }
    };

    // The token must name the session in this Hello and the client that owns
    // that session. Node binding was already checked by `verify_token`.
    if let Err(error) = claims
        .ensure_session_binding(&hello_session_id, &session.spec.client_id)
        .and_then(|()| backend.check_offline_attachment(&hello_session_id, peer_address))
    {
        let _ = send_control(
            &transport,
            WireFormat::Json,
            &ControlMessage::Error { error },
        )
        .await;
        let _ = transport
            .close_with_reason(CloseReason::ProtocolError)
            .await;
        return Ok(());
    }
    let setup = backend.manager().setup_admission(&session.id);
    let expected_listener = setup.as_ref().map(|setup| {
        if setup.uses_browser() {
            #[cfg(feature = "webtransport")]
            return Some(SetupListener::Browser);
            #[cfg(not(feature = "webtransport"))]
            return None;
        }
        Some(SetupListener::Direct)
    });
    if expected_listener.is_some_and(|expected| expected != Some(listener)) {
        let error = ApiError::new(
            ozma_protocol::codes::CONFLICT,
            "Connection does not use the approved Setup route",
        );
        let _ = send_control(
            &transport,
            WireFormat::Json,
            &ControlMessage::Error { error },
        )
        .await;
        return Ok(());
    }
    if !claims.permissions.contains(Permission::View)
        || !backend
            .manager()
            .allows_video(&session.id, &claims.client_id)
        || (setup.is_some() && session.started_at.is_none())
    {
        let _ = send_control(
            &transport,
            WireFormat::Json,
            &ControlMessage::Error {
                error: ozma_protocol::ApiError::new(
                    ozma_protocol::error::codes::SESSION_NOT_READY,
                    "The session is not ready for a media connection",
                ),
            },
        )
        .await;
        let _ = transport
            .close_with_reason(CloseReason::ProtocolError)
            .await;
        return Ok(());
    }

    let session_id = claims.session_id.clone();
    let client_id = claims.client_id.clone();
    let replacement = setup
        .as_ref()
        .is_some_and(|setup| setup.expected_input_owner.is_some());
    let _setup_connection = if setup.is_some() {
        match backend.attach_setup(&session, replacement) {
            Ok(connection) => Some(connection),
            Err(error) => {
                let _ = send_control(
                    &transport,
                    WireFormat::Json,
                    &ControlMessage::Error { error },
                )
                .await;
                return Ok(());
            }
        }
    } else {
        None
    };
    let mut events = backend.manager().subscribe();
    let selected_display = display.as_ref().filter(|_| setup.is_none()).map(|caps| {
        if peer_address.is_some() {
            DisplayProfile::Video
        } else {
            caps.select(ChannelId::VIDEO.raw())
        }
    });
    let scene = matches!(selected_display, Some(DisplayProfile::Scene { .. }));
    let can_control = session.permissions.contains(Permission::Control)
        && claims.permissions.contains(Permission::Control);
    let input_connection = if can_control {
        match backend.attach_native_input(&session_id, &client_id, setup.as_ref(), scene) {
            Ok(connection) => Some(connection),
            Err(error) => {
                let _ = send_control(
                    &transport,
                    WireFormat::Json,
                    &ControlMessage::Error { error },
                )
                .await;
                return Ok(());
            }
        }
    } else {
        if !session.permissions.contains(Permission::Control) {
            backend.manager().join(&session_id, &client_id)?;
        }
        None
    };

    let session = backend
        .manager()
        .get(&session_id)
        .unwrap_or_else(|_| session.clone());
    if session.state.is_terminal() {
        return Ok(());
    }
    let hello_ack = send_control(
        &transport,
        WireFormat::Json,
        &ControlMessage::HelloAck {
            session: session.clone(),
            wire_format,
            protocol: Some(protocol),
            display: selected_display.clone(),
        },
    )
    .await;
    if let Err(error) = hello_ack {
        drop(input_connection);
        if !session.permissions.contains(Permission::Control) {
            let _ = backend
                .manager()
                .on_client_disconnect(&session_id, &client_id);
        }
        if setup.is_some() {
            let _ = backend
                .manager()
                .stop(&session_id, EndReason::TransportLost);
        }
        return Err(error.into());
    }

    let (mut pipeline, prepared_video) = match shared::open(
        &backend,
        &session,
        listener == SetupListener::Direct && !scene,
    )
    .await
    {
        Ok(pipeline) => pipeline,
        Err(error) => {
            debug!(session_id = %session_id, error = %error, "Session media preparation failed");
            drop(input_connection);
            if !session.permissions.contains(Permission::Control) {
                let _ = backend
                    .manager()
                    .on_client_disconnect(&session_id, &client_id);
            }
            if setup.is_some() {
                let _ = backend.manager().stop(&session_id, EndReason::Failed);
            }
            let _ = send_control(&transport, wire_format, &ControlMessage::Error { error }).await;
            let _ = transport
                .close_with_reason(CloseReason::TransportError)
                .await;
            return Ok(());
        }
    };

    let mut audio = if session.spec.audio.enabled {
        Some(AudioRuntime::start().await)
    } else {
        None
    };

    // Resolve browser uplink channels from the negotiated map rather than
    // assuming the conventional id layout.
    let channels = transport.channel_map();
    let camera_channel = channels
        .channel_for_kind(ChannelKind::Camera)
        .filter(|_| setup.is_none() && peer_address.is_none());
    let mic_channel = channels
        .channel_for_kind(ChannelKind::Mic)
        .filter(|_| setup.is_none() && peer_address.is_none());
    let display_channel = channels.channel_for_kind(ChannelKind::Display);
    let capture = backend.client_capture(&session_id);
    // Shared with control handling so an input-latency ack can name the most
    // recent encoded frame without blocking the media loop. This tracks the
    // encoded frame sequence sent to the client, not display scanout.
    let latest_frame_sequence = AtomicU64::new(0);
    let result = session_loop(
        &mut transport,
        &backend,
        &session_id,
        &client_id,
        input_connection.as_ref(),
        prepared_video,
        wire_format,
        &mut pipeline,
        &mut audio,
        &mut events,
        &latest_frame_sequence,
        &capture,
        camera_channel,
        mic_channel,
        scene.then(|| SceneStream {
            session: &session,
            wire_format,
            display_channel,
            last_revision: 0,
            initialized: false,
            poll: interval(Duration::from_millis(50)),
        }),
    )
    .await;

    if camera_channel.is_some() || mic_channel.is_some() {
        capture.stop(camera_channel.is_some(), mic_channel.is_some());
    }
    drop(input_connection);
    if !session.permissions.contains(Permission::Control) {
        let _ = backend
            .manager()
            .on_client_disconnect(&session_id, &client_id);
    }
    if let Some(mut audio) = audio {
        audio.stop();
    }
    pipeline.stop().await;
    if setup.is_some() {
        let _ = backend
            .manager()
            .stop(&session_id, EndReason::ClientDisconnected);
    }
    let _ = transport.close_with_reason(CloseReason::Normal).await;

    result
}

async fn start_media(
    backend: &Arc<SessionBackend>,
    session: &ozma_protocol::Session,
    shared_source: Option<Box<dyn CaptureSource>>,
    conversion: Option<Arc<ozma_encode::software::SharedI420>>,
    last_extra: Option<Arc<AtomicU64>>,
) -> Result<(RunningPipeline, bool), ozma_protocol::ApiError> {
    let source_id = session
        .spec
        .tracks
        .first()
        .and_then(|track| track.source_id.as_deref());
    let setup = backend.manager().setup_admission(&session.id);
    let shared = shared_source.is_some();
    let opened = if let Some(admission) = &setup {
        let backend = backend.clone();
        let admission = admission.clone();
        let source_id = source_id.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            backend.recheck_setup_binding(&admission)?;
            backend.open_capture(source_id.as_deref())
        })
        .await
        .map_err(|error| ozma_protocol::ApiError::internal(error.to_string()))?
    } else if let Some(source) = shared_source {
        Ok(source)
    } else {
        backend.open_capture(source_id)
    };
    let capture_opened = opened.is_ok();
    let requires_capture = shared || setup.is_some() || backend.is_offline_session(&session.id);
    let mut source = match opened {
        Ok(real) => {
            tracing::info!(source = ?source_id, "Using named capture provider for session");
            SessionSource::Real(real)
        }
        Err(error) if requires_capture => return Err(error),
        Err(error) => {
            tracing::debug!(error = %error, "No real capture available; using fake source");
            SessionSource::Fake(
                FakeCapture::default()
                    .with_id(format!("fake:{}", session.id))
                    .with_fps(30),
            )
        }
    };
    let effective_max_fps = backend.effective_max_fps(&session.spec);
    let (effective_max_bitrate_kbps, _) = backend.effective_max_bitrate_kbps(&session.spec);
    // Some providers (including QMP) learn geometry from the first frame.
    // Prime those before constructing an encoder for the reviewed capture.
    let first = if setup.is_some() && (source.format().width == 0 || source.format().height == 0) {
        Some(
            timeout(Duration::from_secs(5), source.next_frame())
                .await
                .map_err(|_| {
                    ApiError::new(
                        ozma_protocol::codes::CAPTURE_UNAVAILABLE,
                        "The approved capture did not deliver a first frame",
                    )
                })??,
        )
    } else {
        None
    };
    let input = first
        .as_ref()
        .map_or_else(|| source.format(), Frame::format);
    let explicit = backend
        .shared_avc
        .as_ref()
        .filter(|_| shared && setup.is_none())
        .and_then(|p| p.provider.as_ref());
    let selected = if let Some(provider) = explicit {
        provider.build(
            input,
            ozma_protocol::MediaFormat::new(
                ozma_protocol::Codec::H264,
                input.width,
                input.height,
                effective_max_fps,
                effective_max_bitrate_kbps,
            ),
        )
    } else {
        backend.build_encoder(input, effective_max_fps, effective_max_bitrate_kbps)
    };
    let mut encoder = match selected {
        Ok(ozma_encode::SelectedEncoder::Fake(_)) if requires_capture => {
            return Err(ApiError::new(
                ozma_protocol::codes::UNSUPPORTED,
                "The approved capture has no usable H.264 encoder",
            ));
        }
        Ok(encoder) => {
            tracing::info!(
                input = %input,
                encoder = ozma_media::Encoder::id(&encoder),
                "Using selected H.264 encoder"
            );
            encoder
        }
        Err(error) if requires_capture => return Err(error),
        Err(error) => {
            tracing::warn!(error = %error, "No real H.264 encoder available; using fake encoder");
            SessionBackend::fake_fallback_encoder(input, effective_max_bitrate_kbps)
        }
    };
    if shared
        && backend
            .shared_avc
            .as_ref()
            .is_some_and(|pool| pool.parallel_start)
    {
        if let ozma_encode::SelectedEncoder::Software(software) = &mut encoder {
            software.enable_parallel_start();
        }
    }
    if let Some(pool) = backend
        .shared_avc
        .as_ref()
        .filter(|p| shared && setup.is_none() && conversion.is_none() && p.overlap_capture)
    {
        if let ozma_encode::SelectedEncoder::Software(software) = &mut encoder {
            software.overlap_first_capture(pool.overlap_count.clone());
        }
    }
    if let Some((budget, events)) = backend
        .shared_avc
        .as_ref()
        .filter(|_| shared && setup.is_none() && conversion.is_none())
        .and_then(|p| p.incremental.as_ref())
    {
        if let ozma_encode::SelectedEncoder::Software(software) = &mut encoder {
            software.enable_incremental(*budget, events.clone());
        }
    }
    if let Some(cache) = conversion {
        match &mut encoder {
            ozma_encode::SelectedEncoder::Software(software) => software.share_i420(cache),
            ozma_encode::SelectedEncoder::Vaapi(hardware)
            | ozma_encode::SelectedEncoder::Nvenc(hardware) => hardware.share_i420(cache),
            ozma_encode::SelectedEncoder::Fake(_) => {
                unreachable!("shared capture requires a real encoder")
            }
        }
    }
    let mut source = FrameRateLimitedCapture::new(source, effective_max_fps);
    source.startup_jitter = shared && effective_max_fps == 60;
    source.extended_hold =
        source.startup_jitter && backend.shared_avc.as_ref().is_some_and(|p| p.extended_hold);
    if shared {
        source.stages = backend.shared_avc.as_ref().map(|p| p.stages.clone());
    }
    if effective_max_fps == 30 {
        source.last_extra = last_extra;
    }
    source.first = first;
    let prepared = capture_opened && !matches!(&encoder, ozma_encode::SelectedEncoder::Fake(_));
    #[cfg(feature = "resident-nvenc")]
    if let Some((ordinal, events)) = backend
        .shared_avc
        .as_ref()
        .filter(|_| shared && setup.is_none())
        .and_then(|p| p.auto.as_ref())
    {
        if matches!(encoder, ozma_encode::SelectedEncoder::Software(_))
            && input == FrameFormat::rgb24(1920, 1080)
            && effective_max_fps == 60
            && effective_max_bitrate_kbps == 2000
        {
            let mut adaptive = adaptive_avc::Adaptive::new(encoder, *ordinal, events.clone());
            adaptive.fault = backend.shared_avc.as_ref().and_then(|p| p.fault);
            return Ok((
                Pipeline::start(source, adaptive, PipelineConfig::default())?,
                prepared,
            ));
        }
    }
    if let Some(pool) = backend
        .shared_avc
        .as_ref()
        .filter(|p| shared && setup.is_none() && p.isolate_cpu)
    {
        if let ozma_encode::SelectedEncoder::Software(cpu) = encoder {
            let worker = cpu_avc::Worker::start(cpu, pool.cpu_live.clone())?;
            pool.cpu_starts.fetch_add(1, Ordering::Relaxed);
            return Ok((
                Pipeline::start(source, worker, PipelineConfig::default())?,
                prepared,
            ));
        }
    }
    Ok((
        Pipeline::start(source, encoder, PipelineConfig::default())?,
        prepared,
    ))
}

/// The transport can use a real V4L2 source when one is present and the fake
/// source otherwise, without making `Pipeline` generic over a boxed trait.
enum SessionSource {
    Real(Box<dyn CaptureSource>),
    Fake(FakeCapture),
}

impl SessionSource {
    fn format(&self) -> FrameFormat {
        match self {
            SessionSource::Real(source) => source.format(),
            SessionSource::Fake(source) => source.format(),
        }
    }
}

/// Enforce the admitted maximum on outgoing media even when a capture device
/// or the fake fallback produces frames faster than the selected encoder rate.
struct FrameRateLimitedCapture {
    extended_hold: bool,
    stages: Option<Arc<shared::Stages>>,
    startup_jitter: bool,
    last_extra: Option<Arc<AtomicU64>>,
    source: SessionSource,
    interval: Duration,
    next_frame_at: Option<Instant>,
    first: Option<Frame>,
}

impl FrameRateLimitedCapture {
    fn new(source: SessionSource, max_fps: u32) -> Self {
        Self {
            startup_jitter: false,
            extended_hold: false,
            stages: None,
            source,
            interval: Duration::from_secs_f64(1.0 / f64::from(max_fps.max(1))),
            last_extra: None,
            next_frame_at: None,
            first: None,
        }
    }

    // A delayed X11 read can compress the next pair of completion times. Hold
    // one slightly early picture until the existing admission window opens.
    fn hold_until(&self, now: Instant, seq: u64) -> Option<Instant> {
        // At 60 Hz the normal tolerance is only 2 ms. A slightly slower
        // previous read can otherwise discard a fresh picture and leave a
        // 33 ms gap. Hold at most one picture, never a whole extra slot.
        if self.interval == Duration::from_secs_f64(1.0 / 60.0) {
            let due = self.next_frame_at?.checked_sub(self.interval / 8)?;
            let wait = due.checked_duration_since(now)?;
            // Initial X11 reads can take ~12 ms before settling near 3 ms.
            // Keep the original cadence deadline when completion times converge.
            let bound = if self.extended_hold || (self.startup_jitter && seq < 6) {
                9
            } else {
                4
            };
            return (!wait.is_zero() && wait <= Duration::from_millis(bound)).then_some(due);
        }
        // Only compensate for jitter from a real extra read. Never penalize
        // scheduled delivery when the optional work was declined.
        let distance = seq.checked_sub(self.last_extra.as_ref()?.load(Ordering::Acquire))?;
        // Keep the limiter stable across a short burst of joins. Expiring
        // after only three reads dropped frames during cadence recovery.
        if !(1..=30).contains(&distance) {
            return None;
        }
        let deadline = self.next_frame_at?;
        let early = deadline.saturating_duration_since(now);
        let tolerance = self.interval / 8;
        if early > tolerance && early <= tolerance + Duration::from_millis(8) {
            deadline.checked_sub(tolerance)
        } else {
            None
        }
    }

    fn admit_frame(&mut self, now: Instant) -> bool {
        // Allow a small phase correction for capture jitter, but keep the
        // deadline on the admitted cadence rather than resetting it on each
        // frame. After a stall, rebase so unused slots cannot accumulate.
        let tolerance = self.interval / 8;
        let deadline = self.next_frame_at.unwrap_or(now);
        if deadline.saturating_duration_since(now) > tolerance {
            return false;
        }
        let earliest_schedule = now.checked_sub(tolerance).unwrap_or(now);
        self.next_frame_at = Some(deadline.max(earliest_schedule) + self.interval);
        true
    }
}

#[async_trait]
impl CaptureSource for FrameRateLimitedCapture {
    fn id(&self) -> &str {
        self.source.id()
    }

    fn format(&self) -> FrameFormat {
        self.source.format()
    }

    async fn next_frame(&mut self) -> Result<Frame, MediaError> {
        loop {
            let frame = match self.first.take() {
                Some(frame) => frame,
                None => self.source.next_frame().await?,
            };
            if let Some(s) = &self.stages {
                s.received.fetch_add(1, Ordering::Relaxed);
            }
            if let Some(due) = self.hold_until(Instant::now(), frame.sequence()) {
                if let Some(s) = &self.stages {
                    s.held.fetch_add(1, Ordering::Relaxed);
                }
                tracing::debug!(target:"ozma_video::phase",held_seq=frame.sequence());
                tokio::time::sleep_until(due.into()).await;
            }
            if self.admit_frame(Instant::now()) {
                return Ok(frame);
            }
            if let Some(s) = &self.stages {
                s.rejected.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    async fn stop(&mut self) -> Result<(), MediaError> {
        self.source.stop().await
    }
}

#[async_trait]
impl CaptureSource for SessionSource {
    fn id(&self) -> &str {
        match self {
            SessionSource::Real(source) => source.id(),
            SessionSource::Fake(source) => source.id(),
        }
    }

    fn format(&self) -> FrameFormat {
        SessionSource::format(self)
    }

    async fn next_frame(&mut self) -> Result<Frame, MediaError> {
        match self {
            SessionSource::Real(source) => source.next_frame().await,
            SessionSource::Fake(source) => source.next_frame().await,
        }
    }

    async fn stop(&mut self) -> Result<(), MediaError> {
        match self {
            SessionSource::Real(source) => source.stop().await,
            SessionSource::Fake(source) => source.stop().await,
        }
    }
}

/// QUIC datagrams are MTU-bound, so a video access unit is split into
/// fragments with the protocol's reassembly header.
const VIDEO_FRAGMENT_PAYLOAD: usize = 1_100;
const MAX_VIDEO_FRAGMENTS: usize = u16::MAX as usize;

fn video_fragment_count(len: usize) -> Result<u16, ozma_protocol::ApiError> {
    let count = len.div_ceil(VIDEO_FRAGMENT_PAYLOAD).max(1);
    u16::try_from(count).map_err(|_| {
        ozma_protocol::ApiError::invalid(format!(
            "encoded video frame requires {count} fragments, above the {MAX_VIDEO_FRAGMENTS}-fragment limit"
        ))
    })
}

#[cfg(test)]
mod regional;

async fn send_video_frame(
    transport: &dyn SessionTransport,
    frame: &ozma_media::EncodedFrame,
    authorized: impl Fn() -> bool,
) -> Result<(), ozma_protocol::ApiError> {
    use ozma_protocol::media::VideoFragmentHeader;
    let data = frame.data();
    let count = video_fragment_count(data.len())?;
    for (index, chunk) in data.chunks(VIDEO_FRAGMENT_PAYLOAD).enumerate() {
        // The previous fragment's send may have yielded during revocation.
        if !authorized() {
            return Err(ApiError::new(
                ozma_protocol::codes::FORBIDDEN,
                "Video session ended",
            ));
        }
        let header = VideoFragmentHeader::new(
            frame.is_keyframe(),
            0,
            frame.sequence(),
            u16::try_from(index).expect("fragment index is bounded by fragment count"),
            count,
        );
        transport
            .send(ChannelId::VIDEO, Bytes::from(header.encode_into(chunk)))
            .await?;
    }
    Ok(())
}

async fn send_initial_scene(
    transport: &dyn SessionTransport,
    backend: &SessionBackend,
    session: &ozma_protocol::Session,
    wire_format: WireFormat,
    display_channel: Option<ChannelId>,
) -> Result<u64, ozma_protocol::ApiError> {
    let mut last_revision = 0;
    send_scene_updates(
        transport,
        backend.scene_updates(session),
        &mut last_revision,
        wire_format,
        display_channel,
    )
    .await?;
    Ok(last_revision)
}

async fn send_scene_updates(
    transport: &dyn SessionTransport,
    updates: Vec<crate::backend::SceneUpdate>,
    last_revision: &mut u64,
    wire_format: WireFormat,
    display_channel: Option<ChannelId>,
) -> Result<(), ozma_protocol::ApiError> {
    for update in updates {
        if let Some(resource) = update.resource {
            timeout(
                Duration::from_secs(2),
                transport.send_resource(Bytes::from(resource)),
            )
            .await
            .map_err(|_| {
                ozma_protocol::ApiError::new(
                    ozma_protocol::codes::TRANSPORT_UNAVAILABLE,
                    "Scene resource upload timed out",
                )
            })??;
        }
        let revision = update.commit.revision;
        if wire_format == WireFormat::Protobuf {
            if let Some(channel) = display_channel {
                let snapshot =
                    scene_convert::scene_commit_to_proto(&update.commit, ChannelId::VIDEO.raw())
                        .map_err(|error| {
                            ozma_protocol::ApiError::new(
                                ozma_protocol::codes::INVALID_REQUEST,
                                format!("Could not encode the scene commit as protobuf: {error}"),
                            )
                        })?;
                let frame = DisplayMessage::SceneSnapshot(snapshot)
                    .encode()
                    .map_err(|error| {
                        ozma_protocol::ApiError::new(
                            ozma_protocol::codes::INVALID_REQUEST,
                            format!("Could not encode the scene snapshot: {error}"),
                        )
                    })?;
                transport.send(channel, Bytes::from(frame)).await?;
                *last_revision = revision;
                continue;
            }
        }
        send_control(
            transport,
            wire_format,
            &ControlMessage::SceneCommit {
                commit: update.commit,
            },
        )
        .await?;
        *last_revision = revision;
    }
    Ok(())
}

/// Reassemble one browser camera datagram and hand complete access units to
/// the capture hub. Reassembly failures are counted and never end the session.
fn feed_camera(capture: &ClientCaptureHub, assembler: &mut VideoAssembler, payload: &[u8]) {
    match assembler.push(payload) {
        Ok(Some(frame)) => {
            let sequence = frame.sequence;
            let keyframe = frame.keyframe;
            if let Err(error) = capture.push_video(sequence, keyframe, Bytes::from(frame.data)) {
                debug!(error = %error, "rejecting browser camera access unit");
            }
        }
        Ok(None) => {}
        Err(error) => {
            capture.record_rejected();
            capture.record_error(ApiError::new(
                "capture.reassembly_failed",
                format!("The browser camera fragment could not be reassembled: {error}"),
            ));
            // Drop the partial access unit so one bad datagram does not poison
            // the next frame.
            assembler.reset();
            debug!(error = %error, "browser camera fragment rejected");
        }
    }
}

struct SceneStream<'a> {
    session: &'a ozma_protocol::Session,
    wire_format: WireFormat,
    display_channel: Option<ChannelId>,
    last_revision: u64,
    initialized: bool,
    poll: Interval,
}

#[allow(clippy::too_many_arguments)]
async fn session_loop(
    transport: &mut dyn SessionTransport,
    backend: &Arc<SessionBackend>,
    session_id: &SessionId,
    client_id: &ClientId,
    input_connection: Option<&crate::backend::NativeInputConnection<'_>>,
    prepared_video: bool,
    wire_format: WireFormat,
    pipeline: &mut VideoFeed,
    audio: &mut Option<AudioRuntime>,
    events: &mut broadcast::Receiver<SessionEvent>,
    latest_frame_sequence: &AtomicU64,
    capture: &ClientCaptureHub,
    camera_channel: Option<ChannelId>,
    mic_channel: Option<ChannelId>,
    mut scene_stream: Option<SceneStream<'_>>,
) -> Result<()> {
    let mut camera_assembler = VideoAssembler::new(MAX_CAMERA_ACCESS_UNIT, 4);
    let telemetry = transport
        .channel_map()
        .channel_for_kind(ChannelKind::Telemetry);
    let planned = backend.manager().is_setup_session(session_id);
    let offline = backend.is_offline_session(session_id);
    let mut first_frame = true;
    let mut pending: Option<tokio::sync::mpsc::Receiver<(std::time::SystemTime, Vec<u8>)>> = None;
    loop {
        tokio::select! {
            response = async { pending.as_mut().unwrap().recv().await }, if pending.is_some() => {
                if response.is_none() { pending = None; }
                if let (Some((expiry, payload)),Some(channel)) = (response,telemetry) {
                    if payload.starts_with(b"OVO1") && payload.len() <= 4096
                        && std::time::SystemTime::now() < expiry
                        && backend.manager().allows_video(session_id,client_id) {
                        transport.send(channel,Bytes::from(payload)).await?;
                    }
                }
            }
            event = transport.recv() => {
                match event {
                    TransportEvent::Payload { channel, payload }
                    | TransportEvent::Datagram { channel, payload } => {
                        if channel == ChannelId::CONTROL {
                            if let Err(error) = handle_control(
                                backend,
                                session_id,
                                client_id,
                                input_connection.is_some(),
                                latest_frame_sequence,
                                capture,
                                pipeline,
                                &*transport,
                                wire_format,
                                &payload,
                            )
                            .await
                            {
                                let _ = send_control(&*transport, wire_format, &ControlMessage::Error { error }).await;
                            }
                        } else if Some(channel) == telemetry && !planned && !offline {
                            if let (Some(tx), Some(body)) = (&backend.video_reports, payload.strip_prefix(b"OVR1")) {
                                if body.len() <= 1024 && backend.manager().allows_video(session_id, client_id) {
                                    let (reply,wait)=tokio::sync::mpsc::channel(2);
                                    pending=None;
                                    if tx.try_send(crate::backend::VideoObservation{session:session_id.clone(),body:body.to_vec(),reply}).is_ok(){pending=Some(wait);}
                                }
                            }
                        } else if Some(channel) == camera_channel {
                            feed_camera(capture, &mut camera_assembler, &payload);
                        } else if Some(channel) == mic_channel {
                            if let Err(error) = capture.push_audio(payload) {
                                debug!(error = %error, "rejecting browser microphone packet");
                            }
                        }
                    }
                    TransportEvent::Closed { .. } => break,
                    TransportEvent::Error { error } => {
                        let _ = send_control(&*transport, wire_format, &ControlMessage::Error { error }).await;
                        break;
                    }
                }
            }
            frame = pipeline.recv() => {
                match frame {
                    Some(frame) => {
                        if planned && first_frame
                            && backend.manager().mark_streaming(session_id).is_err() {
                                break;
                            }
                        // Capture and encoding may outlive the grant. Do not
                        // wait for the control event before stopping video.
                        if let Err(error) = send_video_frame(&*transport, &frame, || {
                            backend.manager().allows_video(session_id, client_id)
                        }).await {
                            debug!(error = %error, "sending video frame failed");
                            break;
                        }
                        if first_frame {
                            if let Some(connection) = input_connection.filter(|_| prepared_video) {
                                connection.prepared_video_sent();
                            }
                            first_frame = false;
                        }
                        latest_frame_sequence.store(frame.sequence(), Ordering::Relaxed);
                        if let Some(scene) = scene_stream.as_mut().filter(|scene| !scene.initialized) {
                            match send_initial_scene(
                                &*transport,
                                backend,
                                scene.session,
                                scene.wire_format,
                                scene.display_channel,
                            )
                            .await
                            {
                                Ok(revision) => {
                                    scene.last_revision = revision;
                                    scene.initialized = true;
                                }
                                Err(error) => {
                                debug!(error = %error, "initial scene update incomplete");
                                }
                            }
                        }
                    }
                    None => {
                        if planned {
                            let _ = backend.manager().stop(session_id, EndReason::CaptureLost);
                        }
                        break;
                    }
                }
            }
            audio_packet = async {
                match audio.as_mut() {
                    Some(runtime) => runtime.recv().await,
                    None => std::future::pending::<Option<ozma_audio::EncodedAudio>>().await,
                }
            } => {
                if let Some(packet) = audio_packet {
                    if let Err(error) = transport.send(ChannelId::AUDIO, Bytes::from(packet.data)).await {
                        debug!(error = %error, "sending audio packet failed");
                        break;
                    }
                }
            }
            event = events.recv() => {
                match event {
                    Ok(event) => {
                        // The manager broadcasts across the node. Each media
                        // connection observes only its own session lifecycle.
                        if event.session_id() != session_id {
                            continue;
                        }
                        let ended = matches!(&event, SessionEvent::Ended { .. });
                        let _ = send_control(transport, wire_format, &ControlMessage::Event { event }).await;
                        if ended {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if backend.manager().get(session_id).is_ok_and(|session| session.state.is_terminal()) {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _tick = async {
                match scene_stream.as_mut() {
                    Some(scene) => {
                        scene.poll.tick().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {
                if let Some(scene) = scene_stream.as_mut().filter(|scene| scene.initialized) {
                    let updates = backend.scene_updates_since(scene.session, scene.last_revision);
                    let wire_format = scene.wire_format;
                    let display_channel = scene.display_channel;
                    if let Err(error) = send_scene_updates(
                        &*transport,
                        updates,
                        &mut scene.last_revision,
                        wire_format,
                        display_channel,
                    ).await {
                        debug!(error = %error, "scene update failed");
                    }
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_control(
    backend: &Arc<SessionBackend>,
    session_id: &SessionId,
    client_id: &ClientId,
    can_control: bool,
    latest_frame_sequence: &AtomicU64,
    capture: &ClientCaptureHub,
    pipeline: &VideoFeed,
    transport: &dyn SessionTransport,
    wire_format: WireFormat,
    payload: &[u8],
) -> Result<(), ozma_protocol::ApiError> {
    // Capture receive time before parsing so the ack measures the node's
    // handling path rather than the codec's cost.
    let server_received_micros = now_micros();
    let message = ozma_protocol_convert::decode(wire_format, payload).map_err(|error| {
        ozma_protocol::ApiError::new(
            ozma_protocol::error::codes::INVALID_REQUEST,
            format!("invalid control message: {}", error.message),
        )
    })?;
    if !can_control
        && matches!(
            &message,
            ControlMessage::Input { .. } | ControlMessage::InputLatency { .. }
        )
    {
        return Err(ApiError::new(
            ozma_protocol::codes::FORBIDDEN,
            "The connection does not have a control grant",
        ));
    }
    let planned = backend.manager().is_setup_session(session_id);
    if planned
        && matches!(
            &message,
            ControlMessage::CaptureStart { .. }
                | ControlMessage::CaptureStop { .. }
                | ControlMessage::CaptureState { .. }
        )
    {
        return Err(ApiError::new(
            ozma_protocol::codes::FORBIDDEN,
            "Capture uplink is outside this Setup plan",
        ));
    }
    match message {
        ControlMessage::Input { event } => {
            if let Err(error) = backend.submit_native_input(session_id, client_id, &event) {
                send_control(transport, wire_format, &ControlMessage::Error { error }).await?;
            }
        }
        ControlMessage::InputLatency {
            event,
            client_sent_micros,
            nonce,
        } => {
            // The same authorization and sink path as ordinary input; only a
            // successful submission produces an ack. Unauthorized probes use
            // the existing structured Error, so a view-only client cannot tell
            // whether the event would have been accepted.
            match authorize_latency_event(
                backend,
                session_id,
                client_id,
                &event,
                nonce,
                client_sent_micros,
                server_received_micros,
                latest_frame_sequence.load(Ordering::Relaxed),
            ) {
                Ok(ack) => send_control(transport, wire_format, &ack).await?,
                Err(error) => {
                    send_control(transport, wire_format, &ControlMessage::Error { error }).await?
                }
            }
        }
        ControlMessage::Ping { nonce } => {
            send_control(transport, wire_format, &ControlMessage::Pong { nonce }).await?;
        }
        ControlMessage::Bye { reason } => {
            let _ = backend.manager().stop(session_id, reason);
        }
        ControlMessage::CaptureStart { video, audio } => {
            capture.start(video, audio)?;
            info!(video, audio, "Browser camera/microphone capture started");
        }
        ControlMessage::CaptureStop { video, audio } => {
            capture.stop(video, audio);
            info!(video, audio, "Browser camera/microphone capture stopped");
        }
        ControlMessage::CaptureState {
            video,
            audio,
            video_codec,
            width,
            height,
            error,
        } => {
            capture.apply_state(video, audio, video_codec.as_deref(), width, height);
            if let Some(error) = error {
                warn!(
                    code = %error.code,
                    message = %error.message,
                    "Browser capture reported an error"
                );
                capture.record_error(error);
            }
        }
        ControlMessage::KeyframeRequest { track } => {
            pipeline.request_keyframe();
            info!(?track, "Forcing the next encoded frame to be a keyframe");
        }
        ControlMessage::Hello { .. }
        | ControlMessage::HelloAck { .. }
        | ControlMessage::SceneCommit { .. } => {}
        ControlMessage::Pong { .. } => {}
        ControlMessage::InputLatencyAck { .. } => {}
        ControlMessage::Event { .. } => {}
        ControlMessage::Error { .. } => {}
    }
    Ok(())
}

/// Authorize and apply one latency-probe event, then build the ack. Split out
/// from the transport loop so the authorization/ack contract is unit-testable
/// without a QUIC connection.
#[allow(clippy::too_many_arguments)]
fn authorize_latency_event(
    backend: &SessionBackend,
    session_id: &SessionId,
    client_id: &ClientId,
    event: &InputEvent,
    nonce: u64,
    client_sent_micros: u64,
    server_received_micros: u64,
    latest_frame_sequence: u64,
) -> Result<ControlMessage, ApiError> {
    backend.submit_native_input(session_id, client_id, event)?;
    Ok(ControlMessage::InputLatencyAck {
        nonce,
        client_sent_micros,
        server_received_micros,
        latest_frame_sequence,
    })
}

async fn read_hello(
    transport: &mut dyn SessionTransport,
) -> Result<
    (
        SessionId,
        String,
        Option<DisplayCapabilities>,
        Vec<WireFormat>,
        Option<ProtocolVersion>,
    ),
    ozma_protocol::ApiError,
> {
    loop {
        match transport.recv().await {
            TransportEvent::Payload { channel, payload } if channel == ChannelId::CONTROL => {
                let message: ControlMessage =
                    serde_json::from_slice(&payload).map_err(|error| {
                        ozma_protocol::ApiError::new(
                            ozma_protocol::error::codes::INVALID_REQUEST,
                            format!("invalid control message: {error}"),
                        )
                    })?;
                match message {
                    ControlMessage::Hello {
                        session_id,
                        token,
                        wire_formats,
                        protocol,
                        display,
                    } => {
                        return Ok((session_id, token, display, wire_formats, protocol));
                    }
                    _ => {
                        return Err(ozma_protocol::ApiError::new(
                            ozma_protocol::error::codes::UNAUTHORIZED,
                            "The first control message must be Hello",
                        ))
                    }
                }
            }
            TransportEvent::Payload { .. } | TransportEvent::Datagram { .. } => continue,
            TransportEvent::Closed { .. } => {
                return Err(ozma_protocol::ApiError::new(
                    ozma_protocol::error::codes::TRANSPORT_UNAVAILABLE,
                    "The client disconnected before Hello",
                ));
            }
            TransportEvent::Error { error } => return Err(error),
        }
    }
}

async fn send_control(
    transport: &dyn SessionTransport,
    wire_format: WireFormat,
    message: &ControlMessage,
) -> Result<(), ozma_protocol::ApiError> {
    let payload = ozma_protocol_convert::encode(wire_format, message).map_err(|error| {
        ozma_protocol::ApiError::internal(format!(
            "encoding {} control message: {}",
            wire_format.wire_name(),
            error.message
        ))
    })?;
    transport
        .send(ChannelId::CONTROL, Bytes::from(payload))
        .await
}

/// A client-side helper used by tests and the native client crate.
pub async fn send_input(
    transport: &dyn SessionTransport,
    wire_format: WireFormat,
    event: &InputEvent,
) -> Result<(), ozma_protocol::ApiError> {
    let message = ControlMessage::Input {
        event: event.clone(),
    };
    send_control(transport, wire_format, &message).await
}

/// A client-side helper to send a display/edge update. Display ids are carried
/// in the input event; this keeps the server's accepted set explicit.
pub fn input_display(event: &InputEvent) -> Option<&DisplayId> {
    match event {
        InputEvent::PointerAbsolute { display_id, .. }
        | InputEvent::Touch { display_id, .. }
        | InputEvent::Pen { display_id, .. } => display_id.as_ref(),
        _ => None,
    }
}

/// Keep the control task handle type visible to future extensions.
pub type ControlTask = JoinHandle<()>;

#[cfg(test)]
mod latency_tests {
    use super::*;
    use ozma_auth::{ConsentPolicy, MachineClass};
    use ozma_protocol::{ClientId, NodeCapabilities, Permission, PermissionSet, SessionSpec};

    fn fixture(permissions: PermissionSet) -> (Arc<SessionBackend>, SessionId, ClientId) {
        let backend = Arc::new(SessionBackend::new(
            NodeCapabilities::fake("latency-test"),
            ConsentPolicy::for_machine(MachineClass::Server),
        ));
        let client_id = ClientId::new("client-1");
        let spec = SessionSpec {
            client_id: client_id.clone(),
            principal: "alice".into(),
            tracks: Vec::new(),
            audio: Default::default(),
            input: Default::default(),
            privacy: Default::default(),
            transport: Default::default(),
            quality: None,
            ttl_seconds: 60,
        };
        let now = now_micros() / 1_000_000;
        let session = backend
            .manager()
            .create(spec, permissions.clone(), now)
            .unwrap();
        backend.manager().start(&session.id).unwrap();
        backend.manager().mark_streaming(&session.id).unwrap();
        backend.manager().join(&session.id, &client_id).unwrap();
        (backend, session.id, client_id)
    }

    #[test]
    fn input_latency_applies_the_event_and_acks_with_timing_and_frame_sequence() {
        let permissions = PermissionSet::from_iter([Permission::View, Permission::Control]);
        let (backend, session_id, client_id) = fixture(permissions);
        let _connection = backend
            .attach_native_input(&session_id, &client_id, None, false)
            .unwrap();
        let latest = AtomicU64::new(37);
        let event = InputEvent::Key {
            code: 0x04,
            down: true,
            modifiers: Default::default(),
        };

        let ack = authorize_latency_event(
            &backend,
            &session_id,
            &client_id,
            &event,
            99,
            1_700_000_000_000_123,
            1_700_000_000_000_456,
            latest.load(Ordering::Relaxed),
        )
        .unwrap();

        match ack {
            ControlMessage::InputLatencyAck {
                nonce,
                client_sent_micros,
                server_received_micros,
                latest_frame_sequence,
            } => {
                assert_eq!(nonce, 99);
                assert_eq!(client_sent_micros, 1_700_000_000_000_123);
                assert_eq!(server_received_micros, 1_700_000_000_000_456);
                assert_eq!(latest_frame_sequence, 37);
            }
            other => panic!("expected InputLatencyAck, got {other:?}"),
        }
        assert!(
            backend.input_sink().held().has_key(0x04),
            "the probe event must reach the same input sink as ordinary input"
        );
    }

    #[test]
    fn unauthorized_input_latency_returns_the_existing_error_instead_of_an_ack() {
        let permissions = PermissionSet::from_iter([Permission::View]);
        let (backend, session_id, client_id) = fixture(permissions);
        let event = InputEvent::Button {
            button: ozma_protocol::PointerButton::Left,
            down: true,
        };

        let error =
            authorize_latency_event(&backend, &session_id, &client_id, &event, 1, 10, 20, 0)
                .unwrap_err();

        assert_eq!(error.code, ozma_protocol::codes::FORBIDDEN);
        assert!(
            backend.input_sink().held().is_empty(),
            "an unauthorized probe must not reach the input sink"
        );
    }
}

#[cfg(test)]
mod video_fragment_tests {
    use super::*;

    #[test]
    fn bounded_hold_preserves_admission_window() {
        let mut capture =
            FrameRateLimitedCapture::new(SessionSource::Fake(FakeCapture::default()), 30);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(capture.admit_frame(start));
        assert!(capture.hold_until(at(25), 5).is_none());
        let last = Arc::new(AtomicU64::new(u64::MAX));
        capture.last_extra = Some(last.clone());
        assert!(capture.hold_until(at(25), 5).is_none());
        last.store(4, Ordering::Release);
        assert!(capture.hold_until(at(25), 34).is_some());
        assert!(capture.hold_until(at(25), 35).is_none());
        assert!(capture.hold_until(at(15), 5).is_none());
        assert!(capture.hold_until(at(32), 5).is_none());
        let due = capture.hold_until(at(25), 5).unwrap();
        assert!(due - at(25) <= Duration::from_millis(8));
        assert!(!capture.admit_frame(at(25)));
        assert!(capture.admit_frame(due));
        assert!(!capture.admit_frame(at(35)));
        assert!(capture.admit_frame(at(67)));
    }

    #[test]
    fn sixty_fps_holds_only_minor_jitter_and_limits_faster_sources() {
        let mut capture =
            FrameRateLimitedCapture::new(SessionSource::Fake(FakeCapture::default()), 60);
        let start = Instant::now();
        assert!(capture.admit_frame(start));
        assert!(capture
            .hold_until(start + Duration::from_millis(8), 1)
            .is_none());
        capture.startup_jitter = true;
        assert!(capture
            .hold_until(start + Duration::from_millis(4), 1)
            .is_none());
        assert!(capture
            .hold_until(start + Duration::from_millis(8), 1)
            .is_some());
        assert!(capture
            .hold_until(start + Duration::from_millis(8), 6)
            .is_none());
        capture.extended_hold = true;
        assert_eq!(
            capture.hold_until(start + Duration::from_millis(8), 600),
            capture.hold_until(start + Duration::from_millis(8), 1)
        );
        assert!(capture
            .hold_until(start + Duration::from_millis(4), 600)
            .is_none());
        assert!(!capture.admit_frame(start + Duration::from_millis(8)));
        let early = start + Duration::from_millis(12);
        let due = capture.hold_until(early, 2).unwrap();
        assert!(due - early <= Duration::from_millis(4));
        assert!(!capture.admit_frame(early));
        assert!(capture.admit_frame(due));
        assert!(capture
            .hold_until(start + Duration::from_millis(34), 3)
            .is_none());
        let mut capture =
            FrameRateLimitedCapture::new(SessionSource::Fake(FakeCapture::default()), 60);
        let count = (0..120)
            .filter(|n| capture.admit_frame(start + Duration::from_nanos(n * 1_000_000_000 / 120)))
            .count();
        assert_eq!(count, 60);
    }

    #[test]
    fn capture_cadence_accepts_jitter_without_banking_frames() {
        let start = Instant::now();
        let mut capture =
            FrameRateLimitedCapture::new(SessionSource::Fake(FakeCapture::default()), 30);
        let at = |ms| start + Duration::from_millis(ms);
        assert!(capture.admit_frame(at(0)));
        assert!(capture.admit_frame(at(32)));
        assert!(!capture.admit_frame(at(62)));
        assert!(capture.admit_frame(at(66)));
        assert!(capture.admit_frame(at(1000)));
        assert!(!capture.admit_frame(at(1001)));
        assert!(capture.admit_frame(at(1034)));

        // A 60 fps source still delivers at most 30 frames in a second.
        let mut capture =
            FrameRateLimitedCapture::new(SessionSource::Fake(FakeCapture::default()), 30);
        let admitted = (0..60)
            .filter(|index| {
                capture.admit_frame(start + Duration::from_nanos(index * 1_000_000_000 / 60))
            })
            .count();
        assert_eq!(admitted, 30);
    }

    #[test]
    fn video_fragment_count_rejects_u16_wraparound() {
        let maximum = MAX_VIDEO_FRAGMENTS * VIDEO_FRAGMENT_PAYLOAD;
        assert_eq!(video_fragment_count(0).unwrap(), 1);
        assert_eq!(video_fragment_count(maximum).unwrap(), u16::MAX);
        assert!(video_fragment_count(maximum + 1).is_err());
    }
}

#[cfg(test)]
mod protocol_tests {
    use super::*;
    use ozma_auth::{ConsentPolicy, MachineClass};
    use ozma_protocol::{NodeCapabilities, ProtocolVersion};
    use ozma_transport::LoopbackTransport;

    #[tokio::test]
    async fn video_revocation_between_fragments_stops_delivery() {
        let (server, mut client) = LoopbackTransport::pair(8);
        let frame = ozma_media::EncodedFrame::new(
            ozma_protocol::MediaFormat::new(ozma_protocol::Codec::H264, 640, 480, 30, 1000),
            0,
            0,
            true,
            vec![1; VIDEO_FRAGMENT_PAYLOAD * 3],
        )
        .unwrap();
        let checks = AtomicU64::new(0);
        let error = send_video_frame(&server, &frame, || {
            checks.fetch_add(1, Ordering::Relaxed) == 0
        })
        .await
        .unwrap_err();
        assert_eq!(error.code, ozma_protocol::codes::FORBIDDEN);
        assert_eq!(checks.load(Ordering::Relaxed), 2);
        assert!(matches!(
            client.recv().await,
            TransportEvent::Datagram {
                channel: ChannelId::VIDEO,
                ..
            } | TransportEvent::Payload {
                channel: ChannelId::VIDEO,
                ..
            }
        ));
        assert!(timeout(Duration::from_millis(20), client.recv())
            .await
            .is_err());
    }

    /// The typed error must reach the peer before the connection closes. The
    /// loopback adapter drains queued payloads first, so this pins the contract
    /// the QUIC close path can otherwise race.
    #[tokio::test]
    async fn a_major_mismatch_returns_a_typed_error_before_the_close() {
        let backend = Arc::new(SessionBackend::new(
            NodeCapabilities::fake("protocol-test"),
            ConsentPolicy::for_machine(MachineClass::Server),
        ));
        let (server, mut client) = LoopbackTransport::pair(8);
        let task = tokio::spawn(handle_connection(Box::new(server), backend));

        let hello = ControlMessage::Hello {
            session_id: SessionId::new("session-test"),
            token: "token-test".into(),
            wire_formats: vec![WireFormat::Json],
            protocol: Some(ProtocolVersion::new(2, 0)),
            display: None,
        };
        client
            .send(
                ChannelId::CONTROL,
                Bytes::from(serde_json::to_vec(&hello).unwrap()),
            )
            .await
            .unwrap();

        let TransportEvent::Payload { channel, payload } = client.recv().await else {
            panic!("expected the node to answer the rejected Hello");
        };
        assert_eq!(channel, ChannelId::CONTROL);
        match serde_json::from_slice::<ControlMessage>(&payload).unwrap() {
            ControlMessage::Error { error } => {
                assert_eq!(error.code, ozma_protocol::codes::UNSUPPORTED_PROTOCOL)
            }
            other => panic!("expected a typed protocol error, got {other:?}"),
        }
        assert!(matches!(
            client.recv().await,
            TransportEvent::Closed {
                reason: CloseReason::ProtocolError
            }
        ));
        task.await.unwrap().unwrap();
    }
}
