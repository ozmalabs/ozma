// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Native playback session: controller selection -> HLS/direct -> exclusive
//! playback lease -> shared intent binding -> authenticated loopback proxy ->
//! mpv IPC -> observations, progress persistence, and lease-safe teardown.

use crate::api::{
    ApiClient, ApiError, Offer, OfferSelection, ProgressRecord,
};
use crate::intent::{
    Binding, IntentClient, IntentError, OP_OBSERVED_ENDED, OP_OBSERVED_FAILED,
    OP_OBSERVED_PAUSED, OP_OBSERVED_PLAYING, OP_OBSERVED_SEEKED, OP_REQUEST_PAUSE,
    OP_REQUEST_PLAY, OP_REQUEST_SEEK, OP_REQUEST_STOP,
};
use crate::lease::{LeaseConfig, LeaseError, LeaseManager, LeaseState};
use crate::mpv::{MpvBackend, MpvConfig, MpvSnapshot};
use crate::progress::{
    persist_progress, LocalProgressStore, OwnedProgressTarget, ProgressIdentity,
};
use crate::proxy::AuthProxy;
use crate::util::default_state_dir;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const DEFAULT_PROGRESS_INTERVAL: Duration = Duration::from_secs(5);
pub const DEFAULT_MONITOR_TICK: Duration = Duration::from_millis(50);
pub const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub owner_id: String,
    pub destination_id: String,
    pub hls: bool,
    pub audio_stream_index: Option<i64>,
    pub subtitle_stream_index: Option<i64>,
    pub start_position_ms: Option<u64>,
    pub mpv: MpvConfig,
    pub lease: LeaseConfig,
    pub progress_interval: Duration,
    pub monitor_tick: Duration,
    pub startup_timeout: Duration,
    pub state_dir: PathBuf,
    /// Optional exact edition that the selected offer must match.
    pub expected_edition_id: Option<String>,
    /// Optional shared intent reducer kept across playback sessions by a
    /// long-lived client. A fresh reducer is used when absent.
    pub intent: Option<Arc<Mutex<IntentClient>>>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            owner_id: String::new(),
            destination_id: "local".into(),
            hls: false,
            audio_stream_index: None,
            subtitle_stream_index: None,
            start_position_ms: None,
            mpv: MpvConfig::default(),
            lease: LeaseConfig::default(),
            progress_interval: DEFAULT_PROGRESS_INTERVAL,
            monitor_tick: DEFAULT_MONITOR_TICK,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            state_dir: default_state_dir(),
            expected_edition_id: None,
            intent: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Playing,
    Paused,
    Ended,
    Failed,
    Closed,
    Lost,
}

impl SessionState {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionState::Playing => "playing",
            SessionState::Paused => "paused",
            SessionState::Ended => "ended",
            SessionState::Failed => "failed",
            SessionState::Closed => "closed",
            SessionState::Lost => "lost",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    Playing { position_ms: u64 },
    Paused { position_ms: u64 },
    Seeked { position_ms: u64 },
    Ended { position_ms: u64 },
    Failed { message: String },
    Lost,
    Closed { position_ms: u64 },
}

#[derive(Debug)]
pub enum SessionError {
    Api(ApiError),
    Lease(LeaseError),
    Intent(IntentError),
    Mpv(String),
    Config(String),
    LeaseConflict(String),
    Destination(String),
    PlaybackFailed(String),
    NotPlaying(SessionState),
    Io(std::io::Error),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::Api(err) => write!(f, "{err}"),
            SessionError::Lease(err) => write!(f, "{err}"),
            SessionError::Intent(err) => write!(f, "{err}"),
            SessionError::Mpv(msg) => write!(f, "mpv error: {msg}"),
            SessionError::Config(msg) => write!(f, "configuration error: {msg}"),
            SessionError::LeaseConflict(detail) => {
                if detail.is_empty() {
                    f.write_str("playback lease conflict: another owner session is active")
                } else {
                    write!(f, "playback lease conflict: {detail}")
                }
            }
            SessionError::Destination(msg) => write!(f, "destination error: {msg}"),
            SessionError::PlaybackFailed(msg) => write!(f, "playback failed: {msg}"),
            SessionError::NotPlaying(state) => {
                write!(f, "no active playback session (state: {})", state.as_str())
            }
            SessionError::Io(err) => write!(f, "local state error: {err}"),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<ApiError> for SessionError {
    fn from(err: ApiError) -> Self {
        SessionError::Api(err)
    }
}

impl From<LeaseError> for SessionError {
    fn from(err: LeaseError) -> Self {
        match err {
            LeaseError::Api(api) => match api {
                ApiError::Http { status: 409, detail } => SessionError::LeaseConflict(detail),
                other => SessionError::Api(other),
            },
            other => SessionError::Lease(other),
        }
    }
}

impl From<IntentError> for SessionError {
    fn from(err: IntentError) -> Self {
        SessionError::Intent(err)
    }
}

impl From<std::io::Error> for SessionError {
    fn from(err: std::io::Error) -> Self {
        SessionError::Io(err)
    }
}

#[derive(Debug, Clone)]
pub struct SessionStatus {
    pub state: SessionState,
    pub offer_id: String,
    pub work_id: String,
    pub edition_id: String,
    pub provider_item_id: String,
    pub encoder_id: String,
    pub destination_id: String,
    pub owner_id: String,
    pub lease_session_id: String,
    pub lease_generation: u64,
    pub lease_state: LeaseState,
    pub lease_next_sequence: u64,
    pub lease_server_state: Option<String>,
    pub lease_error: Option<String>,
    pub intent_generation: u32,
    pub intent_sequence: u32,
    pub intent_state: u32,
    pub intent_state_name: &'static str,
    pub intent_bound: bool,
    pub hls_session_id: Option<String>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub playing: bool,
    pub paused: bool,
    pub ended: bool,
    pub failed: bool,
    pub mpv_last_error: Option<String>,
    pub mpv_audio_device: Option<String>,
    pub mpv_pid: u32,
    pub warnings: Vec<String>,
}

struct Monitor {
    stop: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
    invalidated: Arc<Mutex<Option<String>>>,
    handle: Option<JoinHandle<()>>,
}

struct MonitorContext {
    lease: Arc<LeaseManager>,
    mpv: Arc<MpvBackend>,
    api: Arc<ApiClient>,
    store: Arc<LocalProgressStore>,
    identity: ProgressIdentity,
    target: OwnedProgressTarget,
    expected_audio_device: Option<String>,
    heartbeat_interval: Duration,
    progress_interval: Duration,
    tick: Duration,
    stop: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
    invalidated: Arc<Mutex<Option<String>>>,
}

fn mpv_invalidation_reason(
    snap: &MpvSnapshot,
    expected_audio_device: Option<&str>,
) -> Option<String> {
    if snap.feedback_lost {
        return Some(
            snap.last_error
                .clone()
                .unwrap_or_else(|| "mpv IPC feedback was lost".into()),
        );
    }
    if let Some(expected) = expected_audio_device {
        match snap.audio_device.as_deref() {
            Some(actual) if actual == expected => {}
            Some(actual) => {
                return Some(format!(
                    "mpv audio device changed from '{expected}' to '{actual}'"
                ));
            }
            None => {
                return Some(format!(
                    "mpv audio device feedback was lost (expected '{expected}')"
                ));
            }
        }
    }
    None
}

pub struct PlaybackSession {
    api: Arc<ApiClient>,
    offer: Offer,
    identity: ProgressIdentity,
    target: OwnedProgressTarget,
    encoder_id: String,
    destination_id: String,
    selected_audio_device: Option<String>,
    expected_audio_device: Option<String>,
    owner_id: String,
    hls_session_id: Option<String>,
    hls_closed: bool,
    proxy: Option<AuthProxy>,
    mpv: Arc<MpvBackend>,
    lease: Arc<LeaseManager>,
    intent: Arc<Mutex<IntentClient>>,
    store: Arc<LocalProgressStore>,
    monitor: Option<Monitor>,
    state: SessionState,
    reported_paused: bool,
    ended_reported: bool,
    failed_reported: bool,
    lease_lost_notified: bool,
    teardown_done: bool,
    warnings: Vec<String>,
}

fn cleanup_pre_session(
    api: &ApiClient,
    lease: Option<&Arc<LeaseManager>>,
    intent: &Arc<Mutex<IntentClient>>,
    mpv: Option<&Arc<MpvBackend>>,
    hls_id: Option<&str>,
    position_ms: u64,
) {
    if let Some(mpv) = mpv {
        let _ = mpv.stop();
        mpv.shutdown();
    }
    let _ = intent.lock().unwrap_or_else(|e| e.into_inner()).loss();
    if let Some(lease) = lease {
        let _ = lease.close(position_ms);
    }
    if let Some(id) = hls_id {
        let _ = api.close_hls_session(id);
    }
}

/// Active runtime I2 gate invocation. Builds the exact UTF-8 JSON input from
/// the live intent binding, confirmed receipt sequence, healthy lease, mpv IPC
/// and output device confirmation, then asks the shared intent core.
#[allow(clippy::too_many_arguments)]
fn admit_playback_gate(
    intent: &Arc<Mutex<IntentClient>>,
    lease: &Arc<LeaseManager>,
    mpv: &Arc<MpvBackend>,
    owner_id: &str,
    encoder_id: &str,
    destination_id: &str,
    selected_audio_device: Option<&str>,
    expected_audio_device: Option<&str>,
    operation: &str,
) -> Result<(), IntentError> {
    let snap = mpv.snapshot();
    let lease_healthy = lease.is_active() && !lease.check_ttl();
    let expected_output = expected_audio_device.or(selected_audio_device);
    let output_healthy = mpv_invalidation_reason(&snap, expected_output).is_none();
    let mpv_healthy = !mpv.is_shutdown() && !snap.feedback_lost && !snap.failed;
    let writer_count = if lease_healthy { 1u64 } else { 0u64 };
    let stop_reachable = mpv.stop_path_available();
    // Terminal presentation has observed mpv status only while the IPC reader
    // is alive and has delivered actual status events; this makes no claim of
    // physical audio/video perception.
    let status_available = !mpv.is_shutdown() && !snap.feedback_lost && snap.status_observed;
    let live_session_id = lease.session_id();

    let client = intent.lock().unwrap_or_else(|e| e.into_inner());
    let bound = client.is_bound();
    let binding = client.binding();
    let state = client.state_known().unwrap_or("unknown");
    let generation = client.generation();
    let sequence = client.confirmed_sequence();
    let binding_encoder_id = binding
        .map(|value| value.encoder_id.as_str())
        .unwrap_or(encoder_id);
    let binding_destination_id = binding
        .map(|value| value.destination_id.as_str())
        .unwrap_or(destination_id);
    let session_id = binding
        .map(|value| value.session_id.clone())
        .unwrap_or_else(|| live_session_id.clone());
    let binding_matches_live = binding
        .map(|value| {
            value.session_id == live_session_id
                && value.encoder_id == encoder_id
                && value.destination_id == destination_id
        })
        .unwrap_or(false);
    let feedback = bound
        && binding_matches_live
        && client.state() != 0
        && lease_healthy
        && mpv_healthy
        && output_healthy;
    let input = serde_json::json!({
        "owner_id": owner_id,
        "encoder_id": binding_encoder_id,
        "destination_id": binding_destination_id,
        "session_id": session_id,
        "generation": generation,
        "sequence": sequence,
        "feedback": feedback,
        "writer_count": writer_count,
        "stop_reachable": stop_reachable,
        "status_available": status_available,
        "operation": operation,
        "state": state,
    });
    let bytes = serde_json::to_vec(&input)
        .map_err(|_| IntentError::GateRefused { operation: operation.to_string() })?;
    let admitted = ozma_media_intent::admit_playback(&bytes);
    drop(client);
    if admitted {
        Ok(())
    } else {
        Err(IntentError::GateRefused {
            operation: operation.to_string(),
        })
    }
}

impl PlaybackSession {
    pub fn start(
        api: Arc<ApiClient>,
        selection: OfferSelection,
        config: SessionConfig,
    ) -> Result<Self, SessionError> {
        if config.owner_id.trim().is_empty() {
            return Err(SessionError::Config(
                "owner_id must be non-empty for a playback lease".into(),
            ));
        }
        if config.destination_id.trim().is_empty() {
            return Err(SessionError::Config(
                "destination_id must be non-empty".into(),
            ));
        }
        let offer = selection.offer.clone();
        if offer.offer_id.trim().is_empty() {
            return Err(SessionError::Config("offer_id is missing".into()));
        }
        if let Some(expected) = &config.expected_edition_id {
            if offer.edition_id != *expected {
                return Err(SessionError::Config(format!(
                    "controller selected edition '{}' but '{}' was requested",
                    offer.edition_id, expected
                )));
            }
        }
        let store = Arc::new(LocalProgressStore::open(&config.state_dir)?);
        let identity = ProgressIdentity::scoped(
            offer.work_id.clone(),
            offer.edition_id.clone(),
            Some(offer.provider_item_id.clone()),
            api.origin(),
            offer.principal_scope.clone(),
        );

        let mut hls_session_id: Option<String> = None;
        let intent: Arc<Mutex<IntentClient>> = config
            .intent
            .clone()
            .unwrap_or_else(|| Arc::new(Mutex::new(IntentClient::default())));

        let setup = (|| -> Result<(OwnedProgressTarget, String, String), SessionError> {
            if config.hls {
                let session = api.create_hls_session(
                    &offer.offer_id,
                    config.audio_stream_index,
                    config.subtitle_stream_index,
                )?;
                let id = session.session_id.clone();
                let encoder_id = id.clone();
                let target = OwnedProgressTarget::Hls {
                    session_id: id.clone(),
                };
                hls_session_id = Some(id);
                Ok((target, encoder_id, session.master_url))
            } else {
                Ok((
                    OwnedProgressTarget::Direct {
                        offer_id: offer.offer_id.clone(),
                    },
                    "direct".to_string(),
                    selection.content_url.clone(),
                ))
            }
        })();
        let (target, encoder_id, media_url) = match setup {
            Ok(value) => value,
            Err(err) => {
                if let Some(id) = hls_session_id.take() {
                    let _ = api.close_hls_session(&id);
                }
                return Err(err);
            }
        };
        // Validate the media URL before opening a lease or creating mpv.
        if let Err(err) = api.media_path_only(&media_url) {
            if let Some(id) = hls_session_id.take() {
                let _ = api.close_hls_session(&id);
            }
            return Err(SessionError::Api(err));
        }

        // Start mpv and validate/select the destination audio device before
        // opening any service-owner lease. A non-default destination must be
        // an actual mpv audio device that mpv confirms by readback.
        let mpv = match MpvBackend::start(&config.mpv) {
            Ok(mpv) => mpv,
            Err(err) => {
                if let Some(id) = hls_session_id.take() {
                    let _ = api.close_hls_session(&id);
                }
                return Err(SessionError::Mpv(err));
            }
        };
        let selected_audio_device = match mpv.select_audio_device(&config.destination_id) {
            Ok(device) => device,
            Err(err) => {
                mpv.shutdown();
                if let Some(id) = hls_session_id.take() {
                    let _ = api.close_hls_session(&id);
                }
                return Err(SessionError::Destination(err));
            }
        };

        let proxy = match AuthProxy::start(api.clone()) {
            Ok(proxy) => proxy,
            Err(err) => {
                mpv.shutdown();
                if let Some(id) = hls_session_id.take() {
                    let _ = api.close_hls_session(&id);
                }
                return Err(err.into());
            }
        };
        let local_url = match proxy.url_for_media_path(&media_url, &api) {
            Ok(url) => url,
            Err(err) => {
                mpv.shutdown();
                if let Some(id) = hls_session_id.take() {
                    let _ = api.close_hls_session(&id);
                }
                return Err(err.into());
            }
        };

        let lease = match LeaseManager::open(
            api.clone(),
            config.lease.clone(),
            &offer.offer_id,
            &config.owner_id,
            &encoder_id,
            &config.destination_id,
        ) {
            Ok(lease) => lease,
            Err(err) => {
                mpv.shutdown();
                if let Some(id) = hls_session_id.take() {
                    let _ = api.close_hls_session(&id);
                }
                return Err(err.into());
            }
        };

        let binding = Binding::new(
            offer.offer_id.clone(),
            lease.session_id(),
            encoder_id.clone(),
            config.destination_id.clone(),
        );
        let bind_result = intent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bind(binding);
        if let Err(err) = bind_result {
            cleanup_pre_session(
                &api,
                Some(&lease),
                &intent,
                Some(&mpv),
                hls_session_id.as_deref(),
                0,
            );
            return Err(err.into());
        }
        let startup = (|| -> Result<(u64, u64, String), SessionError> {
            // Gate the initial request and load against confirmed intent,
            // healthy lease, mpv IPC and confirmed output.
            admit_playback_gate(
                &intent,
                &lease,
                &mpv,
                &config.owner_id,
                &encoder_id,
                &config.destination_id,
                selected_audio_device.as_deref(),
                None,
                "play",
            )?;
            intent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .request(OP_REQUEST_PLAY)?;
            let resume_ms = config.start_position_ms.unwrap_or(0);
            if resume_ms > 0 {
                mpv.set_pause(true).map_err(SessionError::Mpv)?;
            }
            mpv.loadfile(&local_url).map_err(SessionError::Mpv)?;
            if !mpv.wait_until(
                |s| s.loaded || s.failed || s.ended,
                config.startup_timeout,
            ) {
                return Err(SessionError::PlaybackFailed(
                    "timed out waiting for mpv to load the stream".into(),
                ));
            }
            let snap = mpv.snapshot();
            if snap.failed {
                return Err(SessionError::PlaybackFailed(
                    snap.last_error
                        .unwrap_or_else(|| "mpv could not load the stream".into()),
                ));
            }
            if snap.ended {
                return Err(SessionError::PlaybackFailed(
                    "stream ended before playback started".into(),
                ));
            }
            let mut seek_position = 0u64;
            if resume_ms > 0 {
                // The player starts paused for a resumed session; confirm
                // that observation before gating the seek/resume effects.
                mpv.set_pause(true).map_err(SessionError::Mpv)?;
                intent
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .observe(OP_OBSERVED_PAUSED)?;
                let paused_position = mpv.snapshot().position_ms();
                lease.send_event("paused", paused_position)?;
                let duration = snap.duration_ms();
                if duration == 0 || resume_ms < duration {
                    admit_playback_gate(
                        &intent,
                        &lease,
                        &mpv,
                        &config.owner_id,
                        &encoder_id,
                        &config.destination_id,
                        selected_audio_device.as_deref(),
                        None,
                        "seek",
                    )?;
                    intent
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .request(OP_REQUEST_SEEK)?;
                    mpv.seek_absolute(resume_ms as f64 / 1000.0)
                        .map_err(SessionError::Mpv)?;
                    let after = mpv.snapshot();
                    if after.failed {
                        return Err(SessionError::PlaybackFailed(
                            after
                                .last_error
                                .unwrap_or_else(|| "mpv failed while seeking".into()),
                        ));
                    }
                    seek_position = after.position_ms().max(resume_ms);
                    intent
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .observe(OP_OBSERVED_SEEKED)?;
                    lease.send_event("seeked", seek_position)?;
                }
                admit_playback_gate(
                    &intent,
                    &lease,
                    &mpv,
                    &config.owner_id,
                    &encoder_id,
                    &config.destination_id,
                    selected_audio_device.as_deref(),
                    None,
                    "resume",
                )?;
                intent
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .request(OP_REQUEST_PLAY)?;
                mpv.set_pause(false).map_err(SessionError::Mpv)?;
            }
            if !mpv.wait_playing(config.startup_timeout) {
                let snap = mpv.snapshot();
                if snap.failed {
                    return Err(SessionError::PlaybackFailed(
                        snap.last_error
                            .unwrap_or_else(|| "mpv playback failed".into()),
                    ));
                }
                if snap.ended {
                    return Err(SessionError::PlaybackFailed(
                        "stream ended before playback was confirmed".into(),
                    ));
                }
                return Err(SessionError::PlaybackFailed(
                    "timed out waiting for mpv playback".into(),
                ));
            }
            let expected_audio_device = if let Some(device) = &selected_audio_device {
                mpv.confirm_audio_device(device)
                    .map_err(SessionError::Destination)?;
                device.clone()
            } else {
                mpv.current_audio_device()
                    .map_err(SessionError::Destination)?
            };
            Ok((seek_position, mpv.snapshot().position_ms(), expected_audio_device))
        })();

        let (_seek_position, start_position, expected_audio_device) = match startup {
            Ok(value) => value,
            Err(err) => {
                // Tell the owner observation channel what happened before
                // releasing the lease and HLS session.
                let _ = intent
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .observe(OP_OBSERVED_FAILED);
                let _ = lease.send_event("failed", mpv.snapshot().position_ms());
                cleanup_pre_session(
                    &api,
                    Some(&lease),
                    &intent,
                    Some(&mpv),
                    hls_session_id.as_deref(),
                    0,
                );
                return Err(err);
            }
        };

        let playing_observation = intent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .observe(OP_OBSERVED_PLAYING);
        if let Err(err) = playing_observation {
            cleanup_pre_session(
                &api,
                Some(&lease),
                &intent,
                Some(&mpv),
                hls_session_id.as_deref(),
                start_position,
            );
            return Err(err.into());
        }
        if let Err(err) = lease.send_event("playing", start_position) {
            cleanup_pre_session(
                &api,
                Some(&lease),
                &intent,
                Some(&mpv),
                hls_session_id.as_deref(),
                start_position,
            );
            return Err(err.into());
        }

        let stop = Arc::new(AtomicBool::new(false));
        let lost = Arc::new(AtomicBool::new(false));
        let invalidated = Arc::new(Mutex::new(None));
        let ctx = MonitorContext {
            lease: lease.clone(),
            mpv: mpv.clone(),
            api: api.clone(),
            store: store.clone(),
            identity: identity.clone(),
            target: target.clone(),
            expected_audio_device: Some(expected_audio_device.clone()),
            heartbeat_interval: config.lease.heartbeat_interval,
            progress_interval: config.progress_interval,
            tick: config.monitor_tick,
            stop: stop.clone(),
            lost: lost.clone(),
            invalidated: invalidated.clone(),
        };
        let handle = thread::Builder::new()
            .name("ozma-media-monitor".into())
            .spawn(move || monitor_loop(ctx))
            .map_err(|e| SessionError::Config(format!("cannot start lease monitor: {e}")))?;
        Ok(Self {
            api,
            offer,
            identity,
            target,
            encoder_id,
            destination_id: config.destination_id,
            selected_audio_device,
            expected_audio_device: Some(expected_audio_device),
            owner_id: config.owner_id,
            hls_session_id,
            hls_closed: false,
            proxy: Some(proxy),
            mpv,
            lease,
            intent,
            store,
            monitor: Some(Monitor {
                stop,
                lost,
                invalidated,
                handle: Some(handle),
            }),
            state: SessionState::Playing,
            reported_paused: false,
            ended_reported: false,
            failed_reported: false,
            lease_lost_notified: false,
            teardown_done: false,
            warnings: Vec::new(),
        })
    }

    pub fn offer(&self) -> &Offer {
        &self.offer
    }

    pub fn identity(&self) -> &ProgressIdentity {
        &self.identity
    }

    pub fn encoder_id(&self) -> &str {
        &self.encoder_id
    }

    pub fn destination_id(&self) -> &str {
        &self.destination_id
    }

    pub fn owner_id(&self) -> &str {
        &self.owner_id
    }

    pub fn hls_session_id(&self) -> Option<&str> {
        self.hls_session_id.as_deref()
    }

    pub fn proxy_url_base(&self) -> Option<&str> {
        self.proxy.as_ref().map(|proxy| proxy.base_url())
    }

    pub fn mpv(&self) -> &Arc<MpvBackend> {
        &self.mpv
    }

    pub fn lease(&self) -> &Arc<LeaseManager> {
        &self.lease
    }

    pub fn intent_client(&self) -> Arc<Mutex<IntentClient>> {
        self.intent.clone()
    }

    fn intent_bound(&self) -> bool {
        self.intent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_bound()
    }

    fn intent_request(&self, op: u32) -> Result<u32, IntentError> {
        self.intent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .request(op)
    }

    fn intent_observe(&self, op: u32) -> Result<u32, IntentError> {
        self.intent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .observe(op)
    }

    fn intent_loss(&self) -> Result<Option<u32>, IntentError> {
        self.intent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .loss()
    }

    fn admit_operation(&self, operation: &str) -> Result<(), IntentError> {
        admit_playback_gate(
            &self.intent,
            &self.lease,
            &self.mpv,
            &self.owner_id,
            &self.encoder_id,
            &self.destination_id,
            self.selected_audio_device.as_deref(),
            self.expected_audio_device.as_deref(),
            operation,
        )
    }

    pub fn state(&self) -> SessionState {
        self.state
    }

    pub fn is_active(&self) -> bool {
        matches!(self.state, SessionState::Playing | SessionState::Paused)
    }

    pub fn is_lease_lost(&self) -> bool {
        if self.lease.check_ttl() {
            return true;
        }
        self.monitor
            .as_ref()
            .map(|m| {
                m.lost.load(Ordering::SeqCst)
                    || m.invalidated
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_some()
            })
            .unwrap_or(false)
    }

    pub fn position_ms(&self) -> u64 {
        self.mpv.snapshot().position_ms()
    }

    pub fn duration_ms(&self) -> u64 {
        self.mpv.snapshot().duration_ms()
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn add_warning(&mut self, warning: impl Into<String>) {
        self.warnings.push(warning.into());
    }

    pub fn status(&self) -> SessionStatus {
        let snap = self.mpv.snapshot();
        let intent = self.intent.lock().unwrap_or_else(|e| e.into_inner());
        SessionStatus {
            state: self.state,
            offer_id: self.offer.offer_id.clone(),
            work_id: self.offer.work_id.clone(),
            edition_id: self.offer.edition_id.clone(),
            provider_item_id: self.offer.provider_item_id.clone(),
            encoder_id: self.encoder_id.clone(),
            destination_id: self.destination_id.clone(),
            owner_id: self.owner_id.clone(),
            lease_session_id: self.lease.session_id(),
            lease_generation: self.lease.generation(),
            lease_state: self.lease.state(),
            lease_next_sequence: self.lease.next_sequence(),
            lease_server_state: self.lease.last_server_state(),
            lease_error: self.lease.last_error(),
            intent_generation: intent.generation(),
            intent_sequence: intent.sequence(),
            intent_state: intent.state(),
            intent_state_name: intent.state_known().unwrap_or("unknown"),
            intent_bound: intent.is_bound(),
            hls_session_id: self.hls_session_id.clone(),
            position_ms: snap.position_ms(),
            duration_ms: snap.duration_ms(),
            playing: snap.is_playing(),
            paused: snap.pause,
            ended: snap.ended,
            failed: snap.failed,
            mpv_last_error: snap.last_error.clone(),
            mpv_audio_device: self.selected_audio_device.clone(),
            mpv_pid: self.mpv.pid(),
            warnings: self.warnings.clone(),
        }
    }

    fn stop_monitor(&mut self) {
        if let Some(mut monitor) = self.monitor.take() {
            monitor.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = monitor.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn delete_hls_once(&mut self) {
        if self.hls_closed {
            return;
        }
        self.hls_closed = true;
        if let Some(id) = &self.hls_session_id {
            if let Err(err) = self.api.close_hls_session(id) {
                // Closing an expired/absent HLS session is not fatal.
                if !matches!(err.status(), Some(404)) {
                    self.warnings
                        .push(format!("could not close HLS session: {err}"));
                }
            }
        }
    }

    /// Attempt to confirm lease release after a terminal event. Returns true
    /// only when the controller-confirmed lease state is Closed. Unconfirmed
    /// or lost releases return false so callers skip final progress saves.
    fn confirm_release(&mut self, terminal_confirmed: bool, position_ms: u64) -> bool {
        if !terminal_confirmed && self.lease.is_active() {
            if let Err(err) = self.lease.close(position_ms) {
                if !self.lease.is_lost() {
                    self.warnings
                        .push(format!("lease close was not confirmed: {err}"));
                }
            }
        }
        !self.lease.is_lost() && self.lease.state() == LeaseState::Closed
    }

    /// Persist the final progress only after lease release is confirmed.
    /// Failures are recorded as warnings and returned for explicit callers.
    fn save_final_progress(&mut self, position_ms: u64, duration_ms: u64) -> Result<(), ApiError> {
        match persist_progress(
            &self.api,
            &self.store,
            &self.identity,
            &self.target,
            position_ms,
            duration_ms,
        ) {
            Ok(_) => Ok(()),
            Err(err) => {
                self.warnings
                    .push(format!("final progress save failed: {err}"));
                Err(err)
            }
        }
    }

    /// Finish teardown after final progress has been saved (or after loss,
    /// where no save is allowed): close HLS only after the final save, then
    /// shut down mpv/proxy and unbind intent.
    fn cleanup_after_release(&mut self) {
        self.delete_hls_once();
        self.mpv.shutdown();
        self.proxy.take();
        if self.intent_bound() {
            let _ = self.intent_loss();
        }
        self.teardown_done = true;
    }

    fn note_lost(&mut self, events: &mut Vec<SessionEvent>, reason: impl Into<String>) {
        if self.lease_lost_notified {
            return;
        }
        self.lease_lost_notified = true;
        let reason = reason.into();
        let position = self.position_ms();
        self.stop_monitor();
        if self.lease.is_active() {
            self.lease.report_lost(position);
        }
        self.lease.mark_lost(reason);
        let _ = self.mpv.stop();
        let _ = self.intent_loss();
        // Never persist a stale final snapshot after losing the lease: a newer
        // owner session may already have advanced controller/local progress.
        self.state = SessionState::Lost;
        self.mpv.shutdown();
        self.proxy.take();
        self.delete_hls_once();
        self.teardown_done = true;
        events.push(SessionEvent::Lost);
    }

    /// Observe mpv and lease state, emit lease events + intent observations,
    /// and release resources when playback ends or fails.
    pub fn reconcile(&mut self) -> Result<Vec<SessionEvent>, SessionError> {
        let mut events = Vec::new();
        if self.teardown_done {
            return Ok(events);
        }
        let snap = self.mpv.snapshot();
        let monitor_invalidated = self
            .monitor
            .as_ref()
            .and_then(|m| {
                m.invalidated
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            });
        if let Some(reason) = monitor_invalidated
            .or_else(|| mpv_invalidation_reason(&snap, self.expected_audio_device.as_deref()))
        {
            self.note_lost(&mut events, reason);
            return Ok(events);
        }
        let monitor_lost = self
            .monitor
            .as_ref()
            .map(|m| m.lost.load(Ordering::SeqCst))
            .unwrap_or(false);
        if monitor_lost || self.lease.check_ttl() {
            let reason = self
                .lease
                .last_error()
                .unwrap_or_else(|| "playback lease was lost or expired".into());
            self.note_lost(&mut events, reason);
            return Ok(events);
        }

        if snap.failed && !self.failed_reported {
            self.failed_reported = true;
            let message = snap
                .last_error
                .clone()
                .unwrap_or_else(|| "mpv playback failed".into());
            // Stop the monitor first so no background save can race the final
            // release/save ordering.
            self.stop_monitor();
            let _ = self.intent_observe(OP_OBSERVED_FAILED);
            let mut terminal_confirmed = false;
            match self.lease.send_event("failed", snap.position_ms()) {
                Ok(_) => terminal_confirmed = true,
                Err(LeaseError::Lost(reason)) => {
                    self.note_lost(&mut events, reason);
                    return Ok(events);
                }
                Err(err) => self.warnings.push(format!("failed event: {err}")),
            }
            if !self.confirm_release(terminal_confirmed, snap.position_ms()) {
                let reason = self
                    .lease
                    .last_error()
                    .unwrap_or_else(|| "playback lease release was not confirmed".into());
                self.note_lost(&mut events, reason);
                return Ok(events);
            }
            // Confirmed release: save before deleting the HLS session.
            let _ = self.save_final_progress(snap.position_ms(), snap.duration_ms());
            self.cleanup_after_release();
            self.state = SessionState::Failed;
            events.push(SessionEvent::Failed { message });
            return Ok(events);
        }

        if snap.ended && !self.ended_reported {
            self.ended_reported = true;
            let position = snap.position_ms().max(snap.duration_ms());
            self.stop_monitor();
            let _ = self.intent_observe(OP_OBSERVED_ENDED);
            let mut terminal_confirmed = false;
            match self.lease.send_event("ended", position) {
                Ok(_) => terminal_confirmed = true,
                Err(LeaseError::Lost(reason)) => {
                    self.note_lost(&mut events, reason);
                    return Ok(events);
                }
                Err(err) => self.warnings.push(format!("ended event: {err}")),
            }
            if !self.confirm_release(terminal_confirmed, position) {
                let reason = self
                    .lease
                    .last_error()
                    .unwrap_or_else(|| "playback lease release was not confirmed".into());
                self.note_lost(&mut events, reason);
                return Ok(events);
            }
            // Confirmed release: save before deleting the HLS session.
            let _ = self.save_final_progress(position, snap.duration_ms());
            self.cleanup_after_release();
            self.state = SessionState::Ended;
            events.push(SessionEvent::Ended {
                position_ms: position,
            });
            return Ok(events);
        }

        if snap.loaded && !snap.failed && !snap.ended && snap.pause != self.reported_paused {
            let position = snap.position_ms();
            if snap.pause {
                let _ = self.intent_observe(OP_OBSERVED_PAUSED);
                match self.lease.send_event("paused", position) {
                    Ok(_) => {}
                    Err(LeaseError::Lost(reason)) => {
                        self.note_lost(&mut events, reason);
                        return Ok(events);
                    }
                    Err(err) => self.warnings.push(format!("paused event: {err}")),
                }
                self.reported_paused = true;
                self.state = SessionState::Paused;
                events.push(SessionEvent::Paused {
                    position_ms: position,
                });
            } else {
                let _ = self.intent_observe(OP_OBSERVED_PLAYING);
                match self.lease.send_event("playing", position) {
                    Ok(_) => {}
                    Err(LeaseError::Lost(reason)) => {
                        self.note_lost(&mut events, reason);
                        return Ok(events);
                    }
                    Err(err) => self.warnings.push(format!("playing event: {err}")),
                }
                self.reported_paused = false;
                self.state = SessionState::Playing;
                events.push(SessionEvent::Playing {
                    position_ms: position,
                });
            }
        }
        Ok(events)
    }

    fn ensure_usable(&mut self) -> Result<(), SessionError> {
        let _ = self.reconcile()?;
        if self.state == SessionState::Lost || self.lease_lost_notified {
            return Err(SessionError::Lease(LeaseError::Lost(
                self.lease
                    .last_error()
                    .unwrap_or_else(|| "playback lease lost".into()),
            )));
        }
        if !self.is_active() {
            return Err(SessionError::NotPlaying(self.state));
        }
        if !self.lease.is_active() {
            return Err(SessionError::Lease(LeaseError::Lost(
                "playback lease is no longer active".into(),
            )));
        }
        Ok(())
    }

    pub fn pause(&mut self) -> Result<u64, SessionError> {
        self.ensure_usable()?;
        if self.state == SessionState::Paused {
            return Ok(self.position_ms());
        }
        self.admit_operation("pause")?;
        self.intent_request(OP_REQUEST_PAUSE)?;
        self.mpv.set_pause(true).map_err(SessionError::Mpv)?;
        let position = self.position_ms();
        if !self.lease.is_active() {
            let mut events = Vec::new();
            self.note_lost(&mut events, "playback lease lost before pause confirmation");
            return Err(SessionError::Lease(LeaseError::Lost(
                "playback lease lost before pause confirmation".into(),
            )));
        }
        match self.lease.send_event("paused", position) {
            Ok(_) => {}
            Err(LeaseError::Lost(reason)) => {
                let mut events = Vec::new();
                self.note_lost(&mut events, reason.clone());
                return Err(SessionError::Lease(LeaseError::Lost(reason)));
            }
            Err(err) => return Err(err.into()),
        }
        self.intent_observe(OP_OBSERVED_PAUSED)?;
        self.reported_paused = true;
        self.state = SessionState::Paused;
        Ok(self.position_ms())
    }

    pub fn resume_playback(&mut self) -> Result<u64, SessionError> {
        self.ensure_usable()?;
        if self.state == SessionState::Playing {
            return Ok(self.position_ms());
        }
        self.admit_operation("resume")?;
        self.intent_request(OP_REQUEST_PLAY)?;
        self.mpv.set_pause(false).map_err(SessionError::Mpv)?;
        let _ = self.mpv.wait_playing(Duration::from_secs(3));
        let position = self.position_ms();
        if !self.lease.is_active() {
            let mut events = Vec::new();
            self.note_lost(&mut events, "playback lease lost before resume confirmation");
            return Err(SessionError::Lease(LeaseError::Lost(
                "playback lease lost before resume confirmation".into(),
            )));
        }
        match self.lease.send_event("playing", position) {
            Ok(_) => {}
            Err(LeaseError::Lost(reason)) => {
                let mut events = Vec::new();
                self.note_lost(&mut events, reason.clone());
                return Err(SessionError::Lease(LeaseError::Lost(reason)));
            }
            Err(err) => return Err(err.into()),
        }
        self.intent_observe(OP_OBSERVED_PLAYING)?;
        self.reported_paused = false;
        self.state = SessionState::Playing;
        Ok(self.position_ms())
    }

    pub fn seek(&mut self, position_ms: u64) -> Result<u64, SessionError> {
        self.ensure_usable()?;
        self.admit_operation("seek")?;
        self.intent_request(OP_REQUEST_SEEK)?;
        let target_seconds = position_ms as f64 / 1000.0;
        self.mpv
            .seek_absolute(target_seconds)
            .map_err(SessionError::Mpv)?;
        let snap = self.mpv.snapshot();
        if snap.failed {
            let message = snap
                .last_error
                .unwrap_or_else(|| "mpv failed while seeking".into());
            let mut events = Vec::new();
            self.note_lost(&mut events, format!("seek failed: {message}"));
            return Err(SessionError::PlaybackFailed(message));
        }
        let actual = snap.position_ms();
        if !self.lease.is_active() {
            let mut events = Vec::new();
            self.note_lost(&mut events, "playback lease lost before seek confirmation");
            return Err(SessionError::Lease(LeaseError::Lost(
                "playback lease lost before seek confirmation".into(),
            )));
        }
        match self.lease.send_event("seeked", actual) {
            Ok(_) => {}
            Err(LeaseError::Lost(reason)) => {
                let mut events = Vec::new();
                self.note_lost(&mut events, reason.clone());
                return Err(SessionError::Lease(LeaseError::Lost(reason)));
            }
            Err(err) => return Err(err.into()),
        }
        self.intent_observe(OP_OBSERVED_SEEKED)?;
        Ok(actual)
    }

    /// Stop playback, release the lease, persist final progress, close the
    /// HLS session, and shut down mpv/proxy. Progress is not persisted if the
    /// lease was lost or expired before teardown was confirmed.
    pub fn stop(&mut self) -> Result<u64, SessionError> {
        if self.teardown_done {
            return Ok(self.position_ms());
        }
        let _ = self.reconcile()?;
        if self.teardown_done || self.state == SessionState::Lost {
            return Ok(self.position_ms());
        }
        let snap = self.mpv.snapshot();
        let position = snap.position_ms();
        let duration = snap.duration_ms();

        let _ = self.admit_operation("stop");
        if self.intent_bound() {
            if let Err(err) = self.intent_request(OP_REQUEST_STOP) {
                self.warnings.push(format!("intent stop: {err}"));
            }
        }
        self.stop_monitor();
        let _ = self.mpv.stop();
        let snap_after = self.mpv.snapshot();
        let final_position = position.max(snap_after.position_ms());

        let mut lost_reason: Option<String> = None;
        if self.lease.check_ttl() {
            lost_reason = Some(
                self.lease
                    .last_error()
                    .unwrap_or_else(|| "playback lease was lost or expired".into()),
            );
        } else if self.lease.is_active() {
            match self.lease.close(final_position) {
                Ok(()) => {}
                Err(LeaseError::Lost(reason)) => lost_reason = Some(reason),
                Err(err) => {
                    self.warnings.push(format!("closed event: {err}"));
                    if self.lease.is_lost() {
                        lost_reason = Some(
                            self.lease
                                .last_error()
                                .unwrap_or_else(|| "playback lease was lost".into()),
                        );
                    }
                }
            }
        } else if self.lease.is_lost() {
            lost_reason = Some(
                self.lease
                    .last_error()
                    .unwrap_or_else(|| "playback lease was lost".into()),
            );
        }
        if lost_reason.is_none() && self.lease.state() != LeaseState::Closed {
            lost_reason = Some(
                self.lease
                    .last_error()
                    .unwrap_or_else(|| "playback lease close was not confirmed".into()),
            );
        }
        if let Some(reason) = lost_reason {
            self.note_lost(&mut Vec::new(), reason.clone());
            return Err(SessionError::Lease(LeaseError::Lost(reason)));
        }

        if self.intent_bound() {
            let _ = self.intent_observe(OP_OBSERVED_ENDED);
        }
        // Confirmed release: serialize the final save before closing HLS.
        let save_result = self.save_final_progress(final_position, duration);
        self.cleanup_after_release();
        self.state = SessionState::Closed;
        match save_result {
            Ok(()) => Ok(final_position),
            Err(err) => Err(SessionError::Api(err)),
        }
    }

    /// Best-effort teardown used on quit/drop: release the lease, save final
    /// progress only if the lease was not lost, stop mpv, and remove the HLS
    /// session.
    pub fn teardown(&mut self) {
        if self.teardown_done {
            return;
        }
        let _ = self.reconcile();
        if self.teardown_done {
            return;
        }
        let snap = self.mpv.snapshot();
        let position = snap.position_ms();
        let duration = snap.duration_ms();
        let _ = self.admit_operation("stop");
        if self.intent_bound() {
            let _ = self.intent_request(OP_REQUEST_STOP);
        }
        self.stop_monitor();
        let _ = self.mpv.stop();

        let mut lost_reason: Option<String> = None;
        if self.lease.check_ttl() {
            lost_reason = Some(
                self.lease
                    .last_error()
                    .unwrap_or_else(|| "playback lease was lost or expired".into()),
            );
        } else if self.lease.is_active() {
            match self.lease.close(position) {
                Ok(()) => {}
                Err(LeaseError::Lost(reason)) => lost_reason = Some(reason),
                Err(err) => {
                    self.warnings.push(format!("lease close: {err}"));
                    if self.lease.is_lost() {
                        lost_reason = Some(
                            self.lease
                                .last_error()
                                .unwrap_or_else(|| "playback lease was lost".into()),
                        );
                    }
                }
            }
        } else if self.lease.is_lost() {
            lost_reason = Some(
                self.lease
                    .last_error()
                    .unwrap_or_else(|| "playback lease was lost".into()),
            );
        }
        if lost_reason.is_none() && self.lease.state() != LeaseState::Closed {
            lost_reason = Some(
                self.lease
                    .last_error()
                    .unwrap_or_else(|| "playback lease close was not confirmed".into()),
            );
        }
        if let Some(reason) = lost_reason {
            self.note_lost(&mut Vec::new(), reason);
            return;
        }

        if self.intent_bound() {
            let _ = self.intent_observe(OP_OBSERVED_ENDED);
        }
        // Confirmed release: serialize the final save before closing HLS.
        let _ = self.save_final_progress(position, duration);
        self.cleanup_after_release();
        self.state = SessionState::Closed;
    }

    pub fn final_progress(&self) -> Option<ProgressRecord> {
        let snap = self.mpv.snapshot();
        Some(ProgressRecord {
            position_ms: snap.position_ms(),
            duration_ms: snap.duration_ms(),
            watched: None,
            updated_at: None,
            source: Some("session".into()),
            work_id: Some(self.identity.work_id.clone()),
            edition_id: Some(self.identity.edition_id.clone()),
            principal_scope: None,
        })
    }

    /// Poll reconcile until a state predicate is true or the timeout elapses.
    pub fn wait_for<F: Fn(&SessionStatus) -> bool>(
        &mut self,
        predicate: F,
        timeout: Duration,
    ) -> Result<bool, SessionError> {
        let deadline = Instant::now() + timeout;
        loop {
            let _ = self.reconcile()?;
            if predicate(&self.status()) {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for PlaybackSession {
    fn drop(&mut self) {
        if !self.teardown_done {
            self.teardown();
        }
    }
}

fn monitor_loop(ctx: MonitorContext) {
    let mut last_progress = Instant::now();
    let mut last_saved_position = u64::MAX;
    let mut stopped_for_loss = false;
    while !ctx.stop.load(Ordering::SeqCst) {
        let snap = ctx.mpv.snapshot();
        let position = snap.position_ms();
        let duration = snap.duration_ms();
        if let Some(reason) = mpv_invalidation_reason(&snap, ctx.expected_audio_device.as_deref())
        {
            {
                let mut slot = ctx.invalidated.lock().unwrap_or_else(|e| e.into_inner());
                if slot.is_none() {
                    *slot = Some(reason);
                }
            }
            if !stopped_for_loss {
                let _ = ctx.mpv.stop();
            }
            break;
        }
        if !ctx.lease.is_active() {
            if ctx.lease.is_lost() && !stopped_for_loss {
                stopped_for_loss = true;
                ctx.lost.store(true, Ordering::SeqCst);
                let _ = ctx.mpv.stop();
            }
        } else if ctx.lease.check_ttl() {
            if !stopped_for_loss {
                stopped_for_loss = true;
                ctx.lost.store(true, Ordering::SeqCst);
                let _ = ctx.mpv.stop();
            }
        } else {
            if ctx.lease.since_last_heartbeat_attempt() >= ctx.heartbeat_interval {
                match ctx.lease.heartbeat(position) {
                    Ok(_) => {}
                    Err(LeaseError::Lost(_)) => {
                        if !stopped_for_loss {
                            stopped_for_loss = true;
                            ctx.lost.store(true, Ordering::SeqCst);
                            let _ = ctx.mpv.stop();
                        }
                    }
                    Err(_) => {}
                }
            }
            if ctx.lease.check_ttl() {
                if !stopped_for_loss {
                    stopped_for_loss = true;
                    ctx.lost.store(true, Ordering::SeqCst);
                    let _ = ctx.mpv.stop();
                }
            } else if ctx.lease.is_active()
                && snap.is_playing()
                && last_progress.elapsed() >= ctx.progress_interval
                && position != last_saved_position
                && position > 0
            {
                let untouched = ctx
                    .invalidated
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_none();
                if untouched && ctx.lease.is_active() && !ctx.lease.check_ttl() {
                    let _ = persist_progress(
                        &ctx.api,
                        &ctx.store,
                        &ctx.identity,
                        &ctx.target,
                        position,
                        duration,
                    );
                }
                last_saved_position = position;
                last_progress = Instant::now();
            }
        }
        // Sleep in short slices so teardown joins promptly.
        let sleep_until = Instant::now() + ctx.tick;
        while Instant::now() < sleep_until {
            if ctx.stop.load(Ordering::SeqCst) {
                return;
            }
            thread::sleep(Duration::from_millis(5).min(ctx.tick));
        }
    }
}
