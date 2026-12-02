// SPDX-License-Identifier: AGPL-3.0-only
//! Session state wrapper and live QUIC transport driver around
//! `ozma-client-core` for the Android FFI layer.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use bytes::Bytes;
use ozma_client_core::{
    channel_for_kind, encode_control, VideoAssembler, VideoAssemblyError, VideoFrame,
};
use ozma_protocol::input::InputEvent;
use ozma_protocol::{
    ChannelKind, ControlMessage, EndReason, ProtocolVersion, SessionId, WireFormat,
    CURRENT_PROTOCOL_VERSION,
};
use ozma_transport::{
    ChannelId, ChannelMap, CloseReason, QuicClient, QuicConfig, QuicSender, QuicTransport,
    SessionTransport, TransportEvent,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::input::{BiosMacro, InputTranslator, MobileKeyEvent, MobileTouchEvent, PointerMode};

/// Lifecycle phase of an Android Ozma KVM/display session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    Idle,
    Connecting,
    Active,
    Closed,
    Failed,
}

impl SessionPhase {
    /// Stable lowercase state name reported to [`SessionObserver::on_state_changed`].
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Connecting => "connecting",
            Self::Active => "active",
            Self::Closed => "closed",
            Self::Failed => "failed",
        }
    }
}

/// Configuration used to initialize an [`AndroidSession`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidSessionConfig {
    pub endpoint: String,
    pub target_width: u32,
    pub target_height: u32,
    #[serde(default)]
    pub pointer_mode: PointerMode,
    #[serde(default)]
    pub display_id: Option<String>,
    #[serde(default)]
    pub server_name: Option<String>,
    #[serde(default)]
    pub certificate_der: Vec<u8>,
    #[serde(default)]
    pub certificate_der_base64: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
}

impl AndroidSessionConfig {
    /// Resolves the pinned DER certificate bytes from either `certificate_der`
    /// or `certificate_der_base64`.
    pub fn resolve_certificate_der(&self) -> Result<Vec<u8>, String> {
        if !self.certificate_der.is_empty() {
            return Ok(self.certificate_der.clone());
        }
        if let Some(ref encoded) = self.certificate_der_base64 {
            let trimmed = encoded.trim();
            if trimmed.is_empty() {
                return Err("certificate_der_base64 must not be empty".to_string());
            }
            return BASE64_STANDARD
                .decode(trimmed)
                .map_err(|err| format!("invalid certificate_der_base64: {err}"));
        }
        Err("missing QUIC certificate_der or certificate_der_base64".to_string())
    }

    /// Resolves the TLS SNI server name for QUIC certificate verification.
    pub fn resolve_server_name(&self) -> String {
        if let Some(ref name) = self.server_name {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if let Some(host) = extract_host(&self.endpoint) {
            if host.parse::<IpAddr>().is_err() {
                return host.to_string();
            }
        }
        "localhost".to_string()
    }
}

fn extract_host(endpoint: &str) -> Option<&str> {
    let trimmed = endpoint.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        return rest.split(']').next();
    }
    trimmed.rsplit_once(':').map(|(host, _)| host)
}

/// Serializable status snapshot exposed to Kotlin/UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub endpoint: String,
    pub phase: SessionPhase,
    pub pointer_mode: PointerMode,
    pub target_width: u32,
    pub target_height: u32,
    pub frames_assembled: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Callback interface receiving live media frames and lifecycle transitions
/// from a connected [`AndroidSession`].
pub trait SessionObserver: Send + Sync + 'static {
    /// Called when a complete encoded video access unit has been reassembled.
    fn on_video_access_unit(&self, data: &[u8], sequence: u64, keyframe: bool);
    /// Called when an audio packet arrives on the session's audio channel.
    fn on_audio_pcm(&self, data: &[u8]);
    /// Called whenever the session phase changes.
    fn on_state_changed(&self, state: &str);
}

/// Stateful session wrapper combining `ozma-client-core` media reassembly
/// and mobile input translation.
pub struct AndroidSession {
    config: AndroidSessionConfig,
    phase: SessionPhase,
    translator: InputTranslator,
    video_assembler: VideoAssembler,
    frames_assembled: u64,
    last_error: Option<String>,
    close_reason: Option<CloseReason>,
}

impl AndroidSession {
    /// Creates a new idle [`AndroidSession`] from the given configuration.
    pub fn new(config: AndroidSessionConfig) -> Self {
        let mut translator = InputTranslator::new(
            config.pointer_mode,
            config.target_width,
            config.target_height,
        );
        if let Some(ref display_id) = config.display_id {
            translator = translator.with_display_id(display_id.clone());
        }

        Self {
            config,
            phase: SessionPhase::Idle,
            translator,
            video_assembler: VideoAssembler::default(),
            frames_assembled: 0,
            last_error: None,
            close_reason: None,
        }
    }

    pub fn phase(&self) -> SessionPhase {
        self.phase
    }

    pub fn close_reason(&self) -> Option<&CloseReason> {
        self.close_reason.as_ref()
    }

    pub fn set_pointer_mode(&mut self, mode: PointerMode) {
        self.config.pointer_mode = mode;
        self.translator.mode = mode;
    }

    pub fn set_display_dimensions(&mut self, width: u32, height: u32) {
        self.config.target_width = width;
        self.config.target_height = height;
        self.translator.target_width = width;
        self.translator.target_height = height;
    }

    pub fn mark_connecting(&mut self) {
        self.phase = SessionPhase::Connecting;
        self.last_error = None;
    }

    pub fn mark_active(&mut self) {
        self.phase = SessionPhase::Active;
        self.last_error = None;
    }

    pub fn mark_closed(&mut self, reason: CloseReason) {
        self.phase = SessionPhase::Closed;
        self.close_reason = Some(reason);
    }

    pub fn mark_failed(&mut self, error: impl Into<String>) {
        self.phase = SessionPhase::Failed;
        self.last_error = Some(error.into());
    }

    pub fn record_error(&mut self, error: impl Into<String>) {
        self.last_error = Some(error.into());
    }

    pub fn record_assembled_frame(&mut self) {
        self.frames_assembled = self.frames_assembled.saturating_add(1);
    }

    pub fn translate_touch(&self, event: &MobileTouchEvent) -> Vec<InputEvent> {
        if self.phase == SessionPhase::Closed || self.phase == SessionPhase::Failed {
            return Vec::new();
        }
        self.translator.translate_touch(event)
    }

    pub fn translate_key(&mut self, event: &MobileKeyEvent) -> Option<InputEvent> {
        if self.phase == SessionPhase::Closed || self.phase == SessionPhase::Failed {
            return None;
        }
        self.translator.translate_key(event)
    }

    pub fn translate_macro(&self, macro_kind: BiosMacro) -> Vec<InputEvent> {
        if self.phase == SessionPhase::Closed || self.phase == SessionPhase::Failed {
            return Vec::new();
        }
        self.translator.translate_macro(macro_kind)
    }

    /// Feeds one unreliable video datagram into `ozma_client_core::VideoAssembler`.
    pub fn push_video_datagram(
        &mut self,
        datagram: &[u8],
    ) -> Result<Option<VideoFrame>, VideoAssemblyError> {
        let frame = self.video_assembler.push(datagram)?;
        if frame.is_some() {
            self.frames_assembled = self.frames_assembled.saturating_add(1);
        }
        Ok(frame)
    }

    pub fn frames_assembled(&self) -> u64 {
        self.frames_assembled
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            endpoint: self.config.endpoint.clone(),
            phase: self.phase,
            pointer_mode: self.config.pointer_mode,
            target_width: self.config.target_width,
            target_height: self.config.target_height,
            frames_assembled: self.frames_assembled,
            last_error: self.last_error.clone(),
        }
    }
}

struct SessionEntry {
    state: Mutex<AndroidSession>,
    observer: Arc<dyn SessionObserver>,
    input_tx: Mutex<Option<mpsc::UnboundedSender<Vec<InputEvent>>>>,
    shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
}

/// Thread-safe registry of active Android Ozma sessions keyed by opaque `u64`
/// handles (`>= 1`).
pub struct SessionRegistry {
    next_handle: AtomicU64,
    runtime: Arc<tokio::runtime::Runtime>,
    sessions: Mutex<HashMap<u64, Arc<SessionEntry>>>,
}

impl SessionRegistry {
    /// Creates a new [`SessionRegistry`] backed by a multi-threaded Tokio runtime.
    pub fn new() -> std::io::Result<Self> {
        Ok(Self::with_runtime(Arc::new(build_tokio_runtime()?)))
    }

    /// Creates a new [`SessionRegistry`] using an existing Tokio runtime.
    pub fn with_runtime(runtime: Arc<tokio::runtime::Runtime>) -> Self {
        Self {
            next_handle: AtomicU64::new(1),
            runtime,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Returns the Tokio runtime driving this registry's sessions.
    pub fn runtime(&self) -> &Arc<tokio::runtime::Runtime> {
        &self.runtime
    }

    /// Returns the number of currently registered session handles.
    pub fn active_count(&self) -> usize {
        self.sessions.lock().map(|s| s.len()).unwrap_or(0)
    }

    /// Validates `config`, registers a new session handle, and spawns the
    /// asynchronous QUIC connection + `ozma-client-core` session loop.
    pub fn connect_session(
        &self,
        config: AndroidSessionConfig,
        observer: Arc<dyn SessionObserver>,
    ) -> Result<u64, String> {
        if config.endpoint.trim().is_empty() {
            return Err("endpoint must not be empty".to_string());
        }
        if config.target_width == 0 || config.target_height == 0 {
            return Err("target_width and target_height must be positive".to_string());
        }
        let cert_der = config.resolve_certificate_der()?;

        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        let mut session = AndroidSession::new(config.clone());
        session.mark_connecting();

        let entry = Arc::new(SessionEntry {
            state: Mutex::new(session),
            observer: Arc::clone(&observer),
            input_tx: Mutex::new(Some(input_tx)),
            shutdown_tx: Mutex::new(Some(shutdown_tx)),
        });

        {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| "session registry lock poisoned".to_string())?;
            guard.insert(handle, Arc::clone(&entry));
        }

        observer.on_state_changed(SessionPhase::Connecting.as_str());

        self.runtime.spawn(run_session_task(
            entry,
            config,
            cert_der,
            input_rx,
            shutdown_rx,
        ));

        Ok(handle)
    }

    /// Queues canonical [`InputEvent`]s for transmission on the session's
    /// reliable control channel. Returns the number of queued events.
    pub fn send_input_events(&self, handle: u64, events: Vec<InputEvent>) -> Result<usize, String> {
        let entry = self.lookup(handle)?;
        let phase = {
            let guard = entry
                .state
                .lock()
                .map_err(|_| "session state lock poisoned".to_string())?;
            guard.phase()
        };

        match phase {
            SessionPhase::Active => {}
            SessionPhase::Idle | SessionPhase::Connecting => {
                return Err("session is not active yet".to_string());
            }
            SessionPhase::Closed | SessionPhase::Failed => {
                return Err(format!("session is {}", phase.as_str()));
            }
        }

        let count = events.len();
        if count == 0 {
            return Ok(0);
        }

        let tx_guard = entry
            .input_tx
            .lock()
            .map_err(|_| "session input lock poisoned".to_string())?;
        let tx = tx_guard
            .as_ref()
            .ok_or_else(|| "session input channel is closed".to_string())?;
        tx.send(events)
            .map_err(|_| "session input channel is closed".to_string())?;

        Ok(count)
    }

    /// Parses a JSON array of [`InputEvent`]s and queues them on `handle`.
    pub fn send_input_events_json(&self, handle: u64, events_json: &str) -> Result<usize, String> {
        let events = Self::parse_input_events_json(events_json)?;
        self.send_input_events(handle, events)
    }

    /// Parses and validates a JSON array of canonical [`InputEvent`]s.
    pub fn parse_input_events_json(raw: &str) -> Result<Vec<InputEvent>, String> {
        if raw.trim().is_empty() {
            return Err("input events JSON must not be empty".to_string());
        }
        serde_json::from_str::<Vec<InputEvent>>(raw)
            .map_err(|err| format!("invalid input events JSON: {err}"))
    }

    /// Disconnects and removes `handle` from the registry. Returns `true` if
    /// the handle existed and was disconnected, or `false` if unknown.
    pub fn disconnect_session(&self, handle: u64) -> bool {
        let entry = {
            let Ok(mut guard) = self.sessions.lock() else {
                return false;
            };
            guard.remove(&handle)
        };

        let Some(entry) = entry else {
            return false;
        };

        if let Ok(mut tx_guard) = entry.input_tx.lock() {
            tx_guard.take();
        }
        if let Ok(mut shutdown_guard) = entry.shutdown_tx.lock() {
            if let Some(tx) = shutdown_guard.take() {
                let _ = tx.send(());
            }
        }
        mark_entry_closed(&entry, CloseReason::LocalShutdown);
        true
    }

    /// Returns a [`SessionSnapshot`] for an active/registered `handle`.
    pub fn get_session_snapshot(&self, handle: u64) -> Result<SessionSnapshot, String> {
        let entry = self.lookup(handle)?;
        let guard = entry
            .state
            .lock()
            .map_err(|_| "session state lock poisoned".to_string())?;
        Ok(guard.snapshot())
    }

    fn lookup(&self, handle: u64) -> Result<Arc<SessionEntry>, String> {
        let guard = self
            .sessions
            .lock()
            .map_err(|_| "session registry lock poisoned".to_string())?;
        guard
            .get(&handle)
            .cloned()
            .ok_or_else(|| format!("unknown session handle {handle}"))
    }
}

static GLOBAL_REGISTRY: OnceLock<SessionRegistry> = OnceLock::new();

/// Returns the process-wide [`SessionRegistry`] used by C-ABI and JNI entrypoints.
pub fn global_registry() -> &'static SessionRegistry {
    GLOBAL_REGISTRY.get_or_init(|| {
        SessionRegistry::new().expect("failed to initialize Android FFI Tokio runtime")
    })
}

async fn resolve_endpoint(endpoint: &str) -> Result<SocketAddr, String> {
    if let Ok(addr) = endpoint.parse::<SocketAddr>() {
        return Ok(addr);
    }
    let mut addrs = tokio::net::lookup_host(endpoint)
        .await
        .map_err(|err| format!("failed to resolve endpoint `{endpoint}`: {err}"))?;
    addrs
        .next()
        .ok_or_else(|| format!("endpoint `{endpoint}` resolved to no socket addresses"))
}

async fn connect_and_handshake(
    config: &AndroidSessionConfig,
    cert_der: &[u8],
) -> Result<
    (
        QuicTransport,
        QuicSender,
        ChannelMap,
        ChannelId,
        Vec<TransportEvent>,
    ),
    String,
> {
    let address = resolve_endpoint(&config.endpoint).await?;
    let server_name = config.resolve_server_name();
    let channels = ChannelMap::default_session();

    let mut transport = QuicClient::connect_with_config(
        address,
        &server_name,
        cert_der,
        QuicConfig::default(),
        channels.clone(),
    )
    .await
    .map_err(|err| err.to_string())?;

    let sender = transport.sender();
    let control_channel =
        channel_for_kind(&channels, ChannelKind::Control).map_err(|err| err.to_string())?;

    let hello = encode_control(&ControlMessage::Hello {
        session_id: SessionId::new(
            config
                .session_id
                .clone()
                .unwrap_or_else(|| "android-session".to_string()),
        ),
        token: config.token.clone().unwrap_or_default(),
        // The Android control path still encodes with the JSON helper, so it
        // must not negotiate a format it cannot honour.
        wire_formats: vec![WireFormat::Json],
        protocol: Some(CURRENT_PROTOCOL_VERSION),
        display: None,
    })
    .map_err(|err| err.to_string())?;

    transport
        .send(control_channel, Bytes::from(hello))
        .await
        .map_err(|err| err.to_string())?;

    let mut early_events = Vec::new();
    loop {
        match transport.recv().await {
            TransportEvent::Payload { channel, payload } if channel == control_channel => {
                let msg: ControlMessage = serde_json::from_slice(&payload)
                    .map_err(|err| format!("invalid control JSON from node: {err}"))?;
                match msg {
                    ControlMessage::HelloAck { protocol, .. } => {
                        ProtocolVersion::negotiate(
                            CURRENT_PROTOCOL_VERSION,
                            protocol.unwrap_or_else(ProtocolVersion::legacy),
                        )
                        .map_err(|err| err.to_string())?;
                        return Ok((transport, sender, channels, control_channel, early_events));
                    }
                    ControlMessage::Error { error } => {
                        return Err(error.to_string());
                    }
                    _ => {}
                }
            }
            TransportEvent::Error { error } => return Err(error.to_string()),
            TransportEvent::Closed { reason } => {
                return Err(format!(
                    "transport closed during handshake: {}",
                    reason.as_str()
                ));
            }
            other @ (TransportEvent::Payload { .. } | TransportEvent::Datagram { .. }) => {
                early_events.push(other);
            }
        }
    }
}

async fn close_transport(transport: &QuicTransport, control_channel: ChannelId) {
    if let Ok(bye) = encode_control(&ControlMessage::Bye {
        reason: EndReason::ClientDisconnected,
    }) {
        let _ = transport.send(control_channel, Bytes::from(bye)).await;
    }
    let _ = transport
        .close_with_reason(CloseReason::LocalShutdown)
        .await;
}

async fn run_session_task(
    entry: Arc<SessionEntry>,
    config: AndroidSessionConfig,
    cert_der: Vec<u8>,
    mut input_rx: mpsc::UnboundedReceiver<Vec<InputEvent>>,
    mut shutdown_rx: oneshot::Receiver<()>,
) {
    let handshake = tokio::select! {
        _ = &mut shutdown_rx => {
            mark_entry_closed(&entry, CloseReason::LocalShutdown);
            return;
        }
        res = connect_and_handshake(&config, &cert_der) => res,
    };

    let (mut transport, sender, channels, control_channel, early_events) = match handshake {
        Ok(parts) => parts,
        Err(err) => {
            mark_entry_failed(&entry, err);
            return;
        }
    };

    let writer_task = tokio::spawn(async move {
        while let Some(events) = input_rx.recv().await {
            for event in events {
                let Ok(payload) = encode_control(&ControlMessage::Input { event }) else {
                    continue;
                };
                if sender
                    .send(control_channel, Bytes::from(payload))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
    });

    let already_closed = {
        if let Ok(mut guard) = entry.state.lock() {
            if guard.phase() == SessionPhase::Closed {
                true
            } else {
                guard.mark_active();
                false
            }
        } else {
            true
        }
    };
    if already_closed {
        writer_task.abort();
        close_transport(&transport, control_channel).await;
        return;
    }

    entry
        .observer
        .on_state_changed(SessionPhase::Active.as_str());

    for event in early_events {
        if let TransportEvent::Payload { channel, payload }
        | TransportEvent::Datagram { channel, payload } = event
        {
            dispatch_media_event(&entry, &channels, channel, &payload);
        }
    }

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => {
                close_transport(&transport, control_channel).await;
                mark_entry_closed(&entry, CloseReason::LocalShutdown);
                break;
            }
            event = transport.recv() => {
                match event {
                    TransportEvent::Payload { channel, payload } if channel == control_channel => {
                        match serde_json::from_slice::<ControlMessage>(&payload) {
                            Ok(ControlMessage::Bye { .. }) => {
                                let _ = transport.close_with_reason(CloseReason::PeerClosed).await;
                                mark_entry_closed(&entry, CloseReason::PeerClosed);
                                break;
                            }
                            Ok(ControlMessage::Error { error }) => {
                                if let Ok(mut guard) = entry.state.lock() {
                                    guard.record_error(error.to_string());
                                }
                            }
                            Ok(_) => {}
                            Err(err) => {
                                if let Ok(mut guard) = entry.state.lock() {
                                    guard.record_error(format!("invalid control JSON: {err}"));
                                }
                            }
                        }
                    }
                    TransportEvent::Payload { channel, payload }
                    | TransportEvent::Datagram { channel, payload } => {
                        dispatch_media_event(&entry, &channels, channel, &payload);
                    }
                    TransportEvent::Closed { reason } => {
                        mark_entry_closed(&entry, reason);
                        break;
                    }
                    TransportEvent::Error { error } => {
                        if let Ok(mut guard) = entry.state.lock() {
                            guard.record_error(error.to_string());
                        }
                    }
                }
            }
        }
    }

    writer_task.abort();
}

fn dispatch_media_event(
    entry: &SessionEntry,
    channels: &ChannelMap,
    channel: ChannelId,
    payload: &[u8],
) {
    let Some(desc) = channels.get(channel) else {
        return;
    };
    if desc.kind == ChannelKind::Video {
        let assembled = if let Ok(mut guard) = entry.state.lock() {
            match guard.push_video_datagram(payload) {
                Ok(frame) => frame,
                Err(err) => {
                    guard.video_assembler.reset();
                    guard.record_error(err.to_string());
                    None
                }
            }
        } else {
            None
        };
        if let Some(frame) = assembled {
            entry
                .observer
                .on_video_access_unit(&frame.data, frame.sequence, frame.keyframe);
        }
    } else if desc.kind == ChannelKind::Audio {
        entry.observer.on_audio_pcm(payload);
    }
}

fn mark_entry_closed(entry: &SessionEntry, reason: CloseReason) {
    let should_notify = if let Ok(mut guard) = entry.state.lock() {
        if guard.phase() == SessionPhase::Closed {
            false
        } else {
            guard.mark_closed(reason);
            true
        }
    } else {
        false
    };
    if should_notify {
        entry
            .observer
            .on_state_changed(SessionPhase::Closed.as_str());
    }
}

fn mark_entry_failed(entry: &SessionEntry, error: String) {
    let should_notify = if let Ok(mut guard) = entry.state.lock() {
        if guard.phase() == SessionPhase::Closed || guard.phase() == SessionPhase::Failed {
            false
        } else {
            guard.mark_failed(error);
            true
        }
    } else {
        false
    };
    if should_notify {
        entry
            .observer
            .on_state_changed(SessionPhase::Failed.as_str());
    }
}

/// Builds a multi-threaded Tokio runtime suitable for driving `ozma-transport`
/// QUIC sessions on Android.
pub fn build_tokio_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("ozma-android-net")
        .build()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ozma_protocol::media::VideoFragmentHeader;
    use ozma_protocol::{
        ClientId, Participant, ParticipantRole, Permission, PermissionSet, Session, SessionId,
        SessionSpec, SessionState, WireFormat,
    };
    use ozma_transport::QuicServer;

    use super::*;
    use crate::input::TouchAction;

    struct RecordingObserver {
        videos: Mutex<Vec<(Vec<u8>, u64, bool)>>,
        audios: Mutex<Vec<Vec<u8>>>,
        states: Mutex<Vec<String>>,
        notify: tokio::sync::Notify,
    }

    impl RecordingObserver {
        fn new() -> Self {
            Self {
                videos: Mutex::new(Vec::new()),
                audios: Mutex::new(Vec::new()),
                states: Mutex::new(Vec::new()),
                notify: tokio::sync::Notify::new(),
            }
        }
    }

    impl SessionObserver for RecordingObserver {
        fn on_video_access_unit(&self, data: &[u8], sequence: u64, keyframe: bool) {
            self.videos
                .lock()
                .unwrap()
                .push((data.to_vec(), sequence, keyframe));
            self.notify.notify_one();
        }

        fn on_audio_pcm(&self, data: &[u8]) {
            self.audios.lock().unwrap().push(data.to_vec());
            self.notify.notify_one();
        }

        fn on_state_changed(&self, state: &str) {
            self.states.lock().unwrap().push(state.to_string());
            self.notify.notify_one();
        }
    }

    fn base_config(endpoint: &str, cert_der: Vec<u8>) -> AndroidSessionConfig {
        AndroidSessionConfig {
            endpoint: endpoint.to_string(),
            target_width: 1920,
            target_height: 1080,
            pointer_mode: PointerMode::DirectTouch,
            display_id: Some("main".to_string()),
            server_name: None,
            certificate_der: cert_der,
            certificate_der_base64: None,
            session_id: Some("sess-test".to_string()),
            token: Some("tok-test".to_string()),
        }
    }

    #[test]
    fn session_lifecycle_and_mode_switching() {
        let mut session = AndroidSession::new(AndroidSessionConfig {
            endpoint: "10.200.1.5:7443".to_string(),
            target_width: 1920,
            target_height: 1080,
            pointer_mode: PointerMode::DirectTouch,
            display_id: Some("main".to_string()),
            server_name: None,
            certificate_der: Vec::new(),
            certificate_der_base64: None,
            session_id: None,
            token: None,
        });

        assert_eq!(session.phase(), SessionPhase::Idle);
        session.mark_connecting();
        assert_eq!(session.phase(), SessionPhase::Connecting);
        session.mark_active();
        assert_eq!(session.phase(), SessionPhase::Active);

        let touch = MobileTouchEvent {
            action: TouchAction::Down,
            x: 0.5,
            y: 0.5,
            pointer_count: 1,
            button: None,
        };
        assert_eq!(session.translate_touch(&touch).len(), 2);

        session.set_pointer_mode(PointerMode::ViewOnly);
        assert!(session.translate_touch(&touch).is_empty());

        session.mark_closed(CloseReason::LocalShutdown);
        assert_eq!(session.phase(), SessionPhase::Closed);
        assert_eq!(session.snapshot().frames_assembled, 0);
    }

    #[test]
    fn registry_validates_config_and_handles_lifecycle() {
        let registry = SessionRegistry::new().unwrap();
        let observer = Arc::new(RecordingObserver::new());

        // Missing certificate is rejected.
        let bad_cfg = base_config("127.0.0.1:7443", Vec::new());
        assert!(registry.connect_session(bad_cfg, observer.clone()).is_err());
        assert_eq!(registry.active_count(), 0);

        // Unknown handle errors cleanly.
        assert!(registry.get_session_snapshot(999).is_err());
        assert!(!registry.disconnect_session(999));

        // Base64 certificate decodes and registers a connecting session.
        let mut cfg = base_config("127.0.0.1:1", Vec::new());
        cfg.certificate_der_base64 = Some(BASE64_STANDARD.encode([1u8, 2, 3, 4]));
        let handle = registry.connect_session(cfg, observer.clone()).unwrap();
        assert!(handle >= 1);
        assert_eq!(registry.active_count(), 1);

        let snap = registry.get_session_snapshot(handle).unwrap();
        assert_eq!(snap.endpoint, "127.0.0.1:1");

        // Disconnecting removes the handle and is idempotent.
        assert!(registry.disconnect_session(handle));
        assert!(!registry.disconnect_session(handle));
        assert_eq!(registry.active_count(), 0);
        assert!(registry.get_session_snapshot(handle).is_err());
    }

    #[test]
    fn send_input_events_serialization_and_validation() {
        let empty = SessionRegistry::parse_input_events_json("   ");
        assert!(empty.is_err());

        let invalid = SessionRegistry::parse_input_events_json(r#"{"not":"an array"}"#);
        assert!(invalid.is_err());

        let valid_json = r#"[
            {"type":"pointer_absolute","data":{"x":960,"y":540,"display_id":"main"}},
            {"type":"button","data":{"button":"left","down":true}}
        ]"#;
        let parsed = SessionRegistry::parse_input_events_json(valid_json).unwrap();
        assert_eq!(parsed.len(), 2);

        let registry = SessionRegistry::new().unwrap();
        let err = registry.send_input_events_json(42, valid_json).unwrap_err();
        assert!(err.contains("unknown session handle"));
    }

    #[test]
    fn loopback_quic_server_and_android_session_roundtrip() {
        let registry = SessionRegistry::new().unwrap();
        let rt = registry.runtime().clone();
        let (addr, cert_der, server_task) = rt.block_on(async {
            let server = QuicServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
            let addr = server.local_addr().unwrap();
            let cert_der = server.certificate_der().to_vec();

            let server_task = tokio::spawn(async move {
                let mut transport = server.accept().await.unwrap();
                let control_ch = transport
                    .channel_map()
                    .channel_for_kind(ChannelKind::Control)
                    .unwrap();
                let video_ch = transport
                    .channel_map()
                    .channel_for_kind(ChannelKind::Video)
                    .unwrap();
                let audio_ch = transport
                    .channel_map()
                    .channel_for_kind(ChannelKind::Audio)
                    .unwrap();

                // 1. Expect Hello on control channel.
                let hello_bytes = match transport.recv().await {
                    TransportEvent::Payload { channel, payload } if channel == control_ch => {
                        payload
                    }
                    other => panic!("expected Hello payload, got {other:?}"),
                };
                let hello: ControlMessage = serde_json::from_slice(&hello_bytes).unwrap();
                assert!(matches!(hello, ControlMessage::Hello { .. }));

                // 2. Send HelloAck.
                let spec = SessionSpec {
                    client_id: ClientId::new("android-client"),
                    principal: "android-test".to_string(),
                    tracks: Vec::new(),
                    audio: Default::default(),
                    input: Default::default(),
                    privacy: Default::default(),
                    transport: Default::default(),
                    quality: None,
                    ttl_seconds: 60,
                };
                let permissions = PermissionSet::from_iter([Permission::View, Permission::Control]);
                let mut session = Session::new(SessionId::new("sess-test"), spec, permissions, 1);
                session.state = SessionState::Streaming;
                session.participants.push(Participant {
                    client_id: ClientId::new("android-client"),
                    role: ParticipantRole::Controller,
                    connected: true,
                    last_seen: 1,
                });
                let ack = encode_control(&ControlMessage::HelloAck {
                    session,
                    wire_format: WireFormat::Json,
                    protocol: Some(CURRENT_PROTOCOL_VERSION),
                    display: None,
                })
                .unwrap();
                transport.send(control_ch, Bytes::from(ack)).await.unwrap();

                // 3. Send a fragmented video access unit (2 fragments) and an audio packet.
                let pkt0 = VideoFragmentHeader::new(true, 0, 7, 0, 2).encode_into(b"hello-");
                transport.send(video_ch, Bytes::from(pkt0)).await.unwrap();

                let pkt1 = VideoFragmentHeader::new(true, 0, 7, 1, 2).encode_into(b"video");
                transport.send(video_ch, Bytes::from(pkt1)).await.unwrap();

                transport
                    .send(audio_ch, Bytes::from_static(b"opus-pcm-frame"))
                    .await
                    .unwrap();

                // 4. Receive the InputEvent dispatched by the Android session.
                let input_bytes = match transport.recv().await {
                    TransportEvent::Payload { channel, payload } if channel == control_ch => {
                        payload
                    }
                    other => panic!("expected Input payload, got {other:?}"),
                };
                let input_msg: ControlMessage = serde_json::from_slice(&input_bytes).unwrap();
                match input_msg {
                    ControlMessage::Input {
                        event: InputEvent::ReleaseAll,
                    } => {}
                    other => panic!("unexpected control message: {other:?}"),
                }

                let _ = transport.close().await;
            });

            (addr, cert_der, server_task)
        });

        let observer = Arc::new(RecordingObserver::new());
        let handle = registry
            .connect_session(base_config(&addr.to_string(), cert_der), observer.clone())
            .unwrap();

        // Wait for session to become Active and receive video + audio frames.
        let wait_res = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let snap = registry.get_session_snapshot(handle).unwrap();
                    if snap.phase == SessionPhase::Failed {
                        panic!("session failed: {:?}", snap.last_error);
                    }
                    let active = snap.phase == SessionPhase::Active;
                    let has_video = !observer.videos.lock().unwrap().is_empty();
                    let has_audio = !observer.audios.lock().unwrap().is_empty();
                    if active && has_video && has_audio {
                        break;
                    }
                    observer.notify.notified().await;
                }
            })
            .await
        });
        if wait_res.is_err() {
            panic!(
                "timed out: snap={:?}, videos={}, audios={}, states={:?}",
                registry.get_session_snapshot(handle),
                observer.videos.lock().unwrap().len(),
                observer.audios.lock().unwrap().len(),
                observer.states.lock().unwrap()
            );
        }

        let videos = observer.videos.lock().unwrap().clone();
        assert_eq!(videos.len(), 1);
        assert_eq!(videos[0].0, b"hello-video");
        assert_eq!(videos[0].1, 7);
        assert!(videos[0].2);

        let audios = observer.audios.lock().unwrap().clone();
        assert_eq!(audios.len(), 1);
        assert_eq!(audios[0], b"opus-pcm-frame");

        let snap = registry.get_session_snapshot(handle).unwrap();
        assert_eq!(snap.phase, SessionPhase::Active);
        assert_eq!(snap.frames_assembled, 1);

        // Dispatch an input event over the live QUIC control channel.
        let sent = registry
            .send_input_events_json(handle, r#"[{"type":"release_all"}]"#)
            .unwrap();
        assert_eq!(sent, 1);

        rt.block_on(server_task).unwrap();
        assert!(registry.disconnect_session(handle));
        let states = observer.states.lock().unwrap().clone();
        assert!(states.contains(&"connecting".to_string()));
        assert!(states.contains(&"active".to_string()));
        assert!(states.contains(&"closed".to_string()));
    }
}
