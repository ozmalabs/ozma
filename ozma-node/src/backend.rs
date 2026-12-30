// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Adapter from the real session manager to the API backend contract.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use ozma_aperture::{evaluate_with_policy_version, Aperture, Dimension, Frame, Provenance, Value};
use ozma_api::state::{CaptureReport, ClientCaptureSink};
use ozma_api::NodeBackend;
use ozma_auth::offline_grant::OfflineGrantStore;
use ozma_auth::{
    ConsentPolicy, TokenClaims, TokenIssuer, TokenVerifier, DEFAULT_REPLAY_CACHE_MAX_ENTRIES,
    DEFAULT_REPLAY_CACHE_TTL_SECONDS,
};
use ozma_capture::CaptureRegistry;
use ozma_display::{FakeVirtualDisplayProvider, VirtualDisplayProvider};
use ozma_encode::{EncoderRegistry, SelectedEncoder};
use ozma_input::{FakeInputSink, InputSink, SharedSink};
use ozma_protocol::scene::SceneCommit;
use ozma_protocol::{
    transport::TransportInfo, ApiError, CheckStatus, ClientId, ConsentRequirement, DiagnosticCheck,
    DiagnosticReport, DisplayId, DisplayMode, DisplayTopology, DpmsState, EncoderBackend,
    EndReason, InputEvent, NodeCapabilities, NodeId, Permission, PermissionSet, PointerMode,
    RuntimeMetrics, Session, SessionEvent, SessionId, SessionOffer, SessionSpec, SessionState,
    TrackKind, TransportMode, TransportPreference, VirtualDisplaySpec,
};
use ozma_session::{experimental_plan::*, SessionManager, SetupAdmission};
use ozma_transport::candidate::{CandidateConfig, CandidateGatherer, CandidateSet, RelayPolicy};
use ozma_transport::offer::{SessionOfferBuilder, TransportDescriptorBuilder};
use ozma_transport::ChannelMap;
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

const DEFAULT_VIDEO_MAX_FPS: u32 = 30;
const DEFAULT_VIDEO_MAX_BITRATE_KBPS: u32 = 2_000;
const PRODUCT_MAX_VIDEO_BITRATE_KBPS: u32 = 4_000;

use crate::client_capture::ClientCaptureHub;

fn endpoint_port(endpoint: &str) -> Option<u16> {
    let endpoint = endpoint.trim().trim_end_matches('/');
    let authority = endpoint
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(endpoint);
    let authority = authority.split('/').next().unwrap_or(authority);
    authority.rsplit(':').next()?.parse().ok()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn offline_disabled() -> ApiError {
    ApiError::new(
        ozma_protocol::codes::FORBIDDEN,
        "Offline admission is disabled",
    )
}

#[derive(Clone, Debug)]
struct TransportOffer {
    endpoint: String,
    certificate_fingerprint: String,
    certificate_der_base64: String,
    /// A relay path whose listener is already allocated. Present only after a
    /// successful TURN allocation.
    relay: Option<ozma_protocol::TransportCandidate>,
}

/// The browser-facing WebTransport listener's public details.
///
/// `GET /api/v1/webtransport` returns this shape. It is additive to
/// [`TransportInfo`], whose schema is owned by `ozma-protocol` and still
/// describes the raw QUIC listener.
#[derive(Clone, Debug, serde::Serialize)]
pub struct WebTransportInfo {
    /// `https://host:port/session`, exactly as advertised in the session offer.
    pub endpoint: String,
    /// Lowercase hex SHA-256 of the DER certificate the listener presents.
    pub fingerprint: String,
    /// Base64 DER certificate for `serverCertificateHashes` and diagnostics.
    pub certificate_der_base64: String,
}

/// An optional new resource and the placement commit that references it. Producers
/// are intentionally synchronous at this boundary. Browser and compositor
/// integrations can prepare updates off-thread and expose a snapshot here.
pub struct SceneUpdate {
    pub resource: Option<Vec<u8>>,
    pub commit: SceneCommit,
}

pub trait SceneProducer: Send + Sync {
    fn updates(&self, session: &Session) -> Vec<SceneUpdate>;

    /// Return updates newer than the last revision sent on a connection.
    /// Producers that have a live queue can override this without rebuilding
    /// the complete snapshot on every poll.
    fn updates_since(&self, session: &Session, revision: u64) -> Vec<SceneUpdate> {
        self.updates(session)
            .into_iter()
            .filter(|update| update.commit.revision > revision)
            .collect()
    }
}

struct CachedCandidates {
    port: u16,
    refresh_at: Instant,
    set: CandidateSet,
}

/// Optional, connection-scoped response to a resource observation.
pub struct VideoObservation {
    pub session: SessionId,
    pub body: Vec<u8>,
    pub reply: tokio::sync::mpsc::Sender<(std::time::SystemTime, Vec<u8>)>,
}

/// The node's production backend: the session manager plus display state and
/// capability/diagnostic reporting.
pub struct SessionBackend {
    pub(crate) shared_avc: Option<crate::transport::shared::Registry>,
    manager: SessionManager,
    candidate_config: CandidateConfig,
    candidate_cache: Mutex<Option<CachedCandidates>>,
    capabilities: NodeCapabilities,
    displays: FakeVirtualDisplayProvider,
    captures: CaptureRegistry,
    isolated: Mutex<Option<CaptureRegistry>>,
    isolated_input_budget: u16,
    encoders: EncoderRegistry,
    token_issuer: TokenIssuer,
    token_verifier: TokenVerifier,
    transport: Mutex<Option<TransportOffer>>,
    webtransport: Mutex<Option<TransportOffer>>,
    input: SharedSink,
    native_focus: Mutex<NativeFocus>,
    scene_producer: Option<Arc<dyn SceneProducer>>,
    client_captures: Mutex<HashMap<SessionId, ClientCaptureHub>>,
    pub(crate) video_reports: Option<tokio::sync::mpsc::Sender<VideoObservation>>,
    setup_instance: [u8; 16],
    setup_connections: Mutex<HashMap<SessionId, bool>>,
    offline: Mutex<Option<OfflineAdmission>>,
}

struct OfflineAdmission {
    grants: OfflineGrantStore,
    picker_grant: Option<String>,
    sessions: HashMap<SessionId, OfflineOwner>,
    transport: ozma_protocol::transport::TransportInfo,
}

struct OfflineOwner {
    grant: String,
    address: IpAddr,
    expires_at: u64,
    federation: Option<FederatedCapture>,
}

#[derive(Clone)]
pub(crate) struct FederatedCapture {
    sources: Vec<(String, String)>,
    pub(crate) deadline: Instant,
    pub(crate) cancelled: tokio_util::sync::CancellationToken,
}

#[derive(Default)]
struct NativeFocus {
    owner: Option<SessionId>,
    connections: HashMap<SessionId, FocusConnection>,
    release_failed: bool,
}

struct FocusConnection {
    client: ClientId,
    sent_video: bool,
    accepted_input: bool,
    scene: bool,
}

/// Minimum presentation capability of the prepared replacement.
#[derive(Clone, Copy, Debug)]
pub enum NativePresentationRequirement {
    Video,
    Scene,
}

pub(crate) struct NativeInputConnection<'a> {
    backend: &'a SessionBackend,
    session: &'a SessionId,
}

impl NativeInputConnection<'_> {
    pub(crate) fn prepared_video_sent(&self) {
        let mut focus = self.backend.native_focus.lock().expect("native focus lock");
        focus
            .connections
            .get_mut(self.session)
            .expect("attached input connection")
            .sent_video = true;
    }
}

impl Drop for NativeInputConnection<'_> {
    fn drop(&mut self) {
        let mut focus = self.backend.native_focus.lock().expect("native focus lock");
        let connection = focus
            .connections
            .remove(self.session)
            .expect("attached input connection");
        if focus.owner.as_ref() == Some(self.session) {
            focus.owner = None;
            let _ = self.backend.release_native_input(&mut focus);
        }
        let _ = self
            .backend
            .manager
            .on_client_disconnect(self.session, &connection.client);
    }
}

const SETUP_SCOPE: &str = "controller-native";
const SETUP_OBSERVER: &str = "node-native-session";
const SETUP_PLAN_SECONDS: u32 = 120;

struct SetupBinding {
    target: ResourceRef,
    observation: Evidence,
    route_id: String,
    capture_id: String,
    capture_name: String,
    interaction: Option<InteractionEndpoint>,
    browser: bool,
}

fn setup_error(code: &str, requirement: &str, reason: &str) -> ApiError {
    ApiError::new(code, reason).with_details(serde_json::json!({"residuals": [{
        "requirement": requirement,
        "reason": reason,
        "recourse": "Check the current target in Setup and review a fresh plan.",
    }]}))
}

impl SessionBackend {
    pub fn new(capabilities: NodeCapabilities, consent_policy: ConsentPolicy) -> Self {
        let mut secret = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut secret);
        let mut setup_instance = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut setup_instance);
        let displays = FakeVirtualDisplayProvider::new(capabilities.display.clone());
        let candidate_config = match CandidateConfig::from_env() {
            Ok(config) => config,
            Err(error) => {
                tracing::warn!(error = %error, "ignoring invalid TURN/STUN configuration");
                CandidateConfig::default()
            }
        };
        Self {
            manager: SessionManager::new(consent_policy),
            shared_avc: None,
            candidate_config,
            candidate_cache: Mutex::new(None),
            capabilities,
            displays,
            captures: CaptureRegistry::system_with_pipewire(),
            isolated: Mutex::new(None),
            isolated_input_budget: 0,
            encoders: EncoderRegistry::with_software_h264(),
            token_issuer: TokenIssuer::new(secret),
            token_verifier: TokenVerifier::new(secret).with_replay_cache(
                DEFAULT_REPLAY_CACHE_TTL_SECONDS,
                DEFAULT_REPLAY_CACHE_MAX_ENTRIES,
            ),
            transport: Mutex::new(None),
            webtransport: Mutex::new(None),
            input: Arc::new(FakeInputSink::default()),
            native_focus: Mutex::new(NativeFocus::default()),
            scene_producer: None,
            client_captures: Mutex::new(HashMap::new()),
            video_reports: None,
            setup_instance,
            setup_connections: Mutex::new(HashMap::new()),
            offline: Mutex::new(None),
        }
    }

    pub fn with_offline_grants(
        mut self,
        grants: OfflineGrantStore,
        runtime: &crate::transport::QuicRuntime,
    ) -> Self {
        self.offline = Mutex::new(Some(OfflineAdmission {
            grants,
            picker_grant: None,
            sessions: HashMap::new(),
            transport: ozma_protocol::transport::TransportInfo {
                endpoint: runtime.endpoint(),
                fingerprint: runtime.fingerprint().to_owned(),
                certificate_der_base64: base64::engine::general_purpose::STANDARD
                    .encode(runtime.certificate_der()),
            },
        }));
        self
    }

    pub(crate) fn offline_transport_info(&self) -> Option<ozma_protocol::transport::TransportInfo> {
        self.offline
            .lock()
            .expect("offline admission lock")
            .as_ref()
            .map(|offline| offline.transport.clone())
    }

    pub(crate) fn offline_enabled(&self) -> bool {
        self.offline
            .lock()
            .expect("offline admission lock")
            .is_some()
    }

    pub(crate) fn is_offline_session(&self, id: &SessionId) -> bool {
        self.offline
            .lock()
            .expect("offline admission lock")
            .as_ref()
            .is_some_and(|offline| offline.sessions.contains_key(id))
    }

    pub(crate) fn create_offline_session(
        &self,
        id: &str,
        secret: &str,
        peer: &NodeId,
        partner: Option<(&str, &str)>,
        address: IpAddr,
        mut spec: SessionSpec,
    ) -> Result<Session, ApiError> {
        let mut offline = self.offline.lock().expect("offline admission lock");
        let offline = offline.as_mut().ok_or_else(offline_disabled)?;
        let at = now();
        let admitted = Instant::now();
        let expires_at = if let Some(second) = partner {
            let scopes = offline
                .grants
                .authorize_pair([(id, secret), second], peer, &spec, at)?;
            if self
                .isolated_input_budget
                .max(self.capabilities.budget.max_tracks)
                < 2
                || spec.tracks.len() != 2
                || spec.tracks[0].track_id == spec.tracks[1].track_id
            {
                return Err(ApiError::invalid(
                    "Required pair needs two distinct capture tracks",
                ));
            }
            scopes[0].expires_at.min(scopes[1].expires_at)
        } else {
            offline
                .grants
                .authorize(id, secret, peer, &spec, at)?
                .expires_at
        };
        if spec.tracks.len() != 1 + usize::from(partner.is_some())
            || spec
                .tracks
                .iter()
                .any(|track| track.kind != TrackKind::Capture || track.display.is_some())
        {
            return Err(ApiError::new(
                ozma_protocol::codes::FORBIDDEN,
                "Offline admission requires one capture track per grant",
            ));
        }
        if spec.ttl_seconds == 0 {
            return Err(ApiError::invalid("Offline session TTL must be positive"));
        }
        let federation = if partner.is_some() || offline.grants.federation_binding(id).is_some() {
            let mut sources = Vec::with_capacity(spec.tracks.len());
            let grant_ids = std::iter::once(id).chain(partner.map(|p| p.0));
            for (track, grant_id) in spec.tracks.iter().zip(grant_ids) {
                let binding = offline
                    .grants
                    .federation_binding(grant_id)
                    .ok_or_else(|| ApiError::invalid("Missing federation binding"))?;
                let source = track
                    .source_id
                    .as_deref()
                    .ok_or_else(|| ApiError::invalid("Federation requires a named source"))?;
                if binding.target != self.capabilities.node_id
                    || spec.required_permissions() != PermissionSet::from_iter([Permission::View])
                    || self.isolated_registry().isolated_incarnation(source)? != binding.incarnation
                {
                    return Err(ApiError::new(
                        ozma_protocol::codes::FORBIDDEN,
                        "The view grant does not match the current isolated source",
                    ));
                }
                sources.push((source.to_owned(), binding.incarnation.clone()));
            }
            if offline.sessions.iter().any(|(session_id, owner)| {
                (owner.grant == id || partner.is_some_and(|p| owner.grant == p.0))
                    && self
                        .manager
                        .get(session_id)
                        .is_ok_and(|s| !s.state.is_terminal())
            }) {
                return Err(ApiError::new(
                    ozma_protocol::codes::CONFLICT,
                    "This federation grant already has an open session",
                ));
            }
            spec.privacy.consent = ConsentRequirement::Always;
            spec.privacy.indicate = true;
            let duration = spec.ttl_seconds.min(expires_at - at);
            Some(FederatedCapture {
                sources,
                deadline: admitted
                    .checked_add(Duration::from_secs(duration))
                    .ok_or_else(|| ApiError::invalid("Federation TTL out of range"))?,
                cancelled: tokio_util::sync::CancellationToken::new(),
            })
        } else {
            None
        };
        spec.principal = format!("offline:{peer}:{id}");
        spec.privacy.local_display = ozma_protocol::LocalDisplayAction::Unchanged;
        spec.ttl_seconds = spec.ttl_seconds.min(expires_at - at);
        let session = if federation.is_some() {
            Self::validate_quality(&spec)?;
            // Use the authorization timestamp: discovery latency cannot extend the grant.
            offline.grants.check_active(id, now())?;
            if let Some((second, _)) = partner {
                offline.grants.check_active(second, now())?;
            }
            self.manager
                .create(spec, PermissionSet::from_iter([Permission::View]), at)?
        } else {
            self.create_session(spec)?
        };
        offline.sessions.insert(
            session.id.clone(),
            OfflineOwner {
                grant: id.to_owned(),
                address,
                expires_at,
                federation,
            },
        );
        tracing::info!(grant_id = id, %peer, session_id = %session.id, "Offline session admitted");
        Ok(session)
    }

    pub(crate) fn with_offline_session(
        &self,
        credential: (&str, &str, &NodeId),
        partner: Option<(&str, &str)>,
        session: &SessionId,
        operation: impl FnOnce(Session) -> Result<Session, ApiError>,
    ) -> Result<(Session, Option<SessionOffer>), ApiError> {
        let mut offline = self.offline.lock().expect("offline admission lock");
        let offline = offline.as_mut().ok_or_else(offline_disabled)?;
        let (id, secret, peer) = credential;
        offline.grants.authenticate(id, secret, peer, now())?;
        let owner = offline
            .sessions
            .get(session)
            .filter(|owner| owner.grant == id)
            .ok_or_else(|| {
                ApiError::new(
                    ozma_protocol::codes::FORBIDDEN,
                    "Session is not owned by this offline grant",
                )
            })?;
        let existing = self.manager.get(session)?;
        if let Some(second) = partner {
            offline
                .grants
                .authorize_pair([(id, secret), second], peer, &existing.spec, now())?;
        } else if offline.grants.required_partner(id).is_some() {
            return Err(ApiError::new(
                ozma_protocol::codes::FORBIDDEN,
                "Both grants required",
            ));
        }
        if !existing.state.is_terminal() {
            self.check_federated_source(owner, session)?;
        }
        if !existing.state.is_terminal()
            && now()
                >= existing
                    .created_at
                    .saturating_add(existing.spec.ttl_seconds)
        {
            return Err(ApiError::new(
                ozma_protocol::codes::TOKEN_EXPIRED,
                "Offline session expired",
            ));
        }
        let session = operation(existing)?;
        let offer = if session.state.is_active() && session.started_at.is_some() {
            Some(self.offline_offer(&session, owner, offline)?)
        } else {
            None
        };
        if session.state.is_terminal() {
            self.expire_offline_locked(offline);
        }
        Ok((session, offer))
    }

    pub(crate) fn revoke_required_pair(
        &self,
        credentials: [(&str, &str); 2],
        peer: &NodeId,
    ) -> Result<NodeId, ApiError> {
        let mut offline = self.offline.lock().expect("offline admission lock");
        let offline = offline.as_mut().ok_or_else(offline_disabled)?;
        let target = &self.capabilities.node_id;
        let persisted = offline.grants.revoke_pair(credentials, peer, target)?;
        // Each pair session records its primary grant. Either member can be
        // primary, depending on the order of the requested capture tracks.
        let mut terminal = true;
        for (id, owner) in &offline.sessions {
            if !credentials.iter().any(|(grant, _)| owner.grant == *grant) {
                continue;
            }
            if let Some(binding) = &owner.federation {
                binding.cancelled.cancel();
            }
            // A concurrent disconnect or an earlier attempt can have ended it.
            let _ = self.manager.stop(id, EndReason::AdminTerminated);
            terminal &= self.manager.get(id).is_ok_and(|s| s.state.is_terminal());
        }
        self.release_retired_picker(offline);
        persisted.map_err(|_| ApiError::internal("Failed to persist pair revocation"))?;
        if !terminal {
            return Err(ApiError::internal(
                "Could not confirm pair session termination",
            ));
        }
        Ok(target.clone())
    }

    pub fn revoke_offline_grant(&self, id: &str) -> Result<bool, ApiError> {
        let mut offline = self.offline.lock().expect("offline admission lock");
        let offline = offline.as_mut().ok_or_else(offline_disabled)?;
        let result = offline.grants.revoke(id);
        // A post-rename durability failure can still leave the grant revoked
        // in memory. Release affected sessions even when reporting that error.
        self.expire_offline_locked(offline);
        if matches!(result, Ok(true)) {
            tracing::info!(grant_id = id, "Offline peer grant revoked");
        }
        result.map_err(|error| ApiError::internal(error.to_string()))
    }

    pub(crate) fn check_offline_attachment(
        &self,
        session: &SessionId,
        address: Option<IpAddr>,
    ) -> Result<(), ApiError> {
        let offline = self.offline.lock().expect("offline admission lock");
        if let Some(offline) = offline.as_ref() {
            if let Some(owner) = offline.sessions.get(session) {
                self.check_offline_authority(Some(offline), session)?;
                if address != Some(owner.address) {
                    return Err(ApiError::new(
                        ozma_protocol::codes::FORBIDDEN,
                        "Attachment is not from the admitted mesh peer",
                    ));
                }
                return Ok(());
            }
        }
        if address.is_some() {
            return Err(ApiError::new(
                ozma_protocol::codes::FORBIDDEN,
                "Session was not admitted by the offline listener",
            ));
        }
        Ok(())
    }

    fn check_federated_source(&self, owner: &OfflineOwner, id: &SessionId) -> Result<(), ApiError> {
        if let Some(binding) = &owner.federation {
            if binding.cancelled.is_cancelled()
                || Instant::now() >= binding.deadline
                || binding.sources.iter().any(|(source, incarnation)| {
                    self.isolated_registry()
                        .isolated_incarnation(source)
                        .as_ref()
                        .ok()
                        != Some(incarnation)
                })
            {
                binding.cancelled.cancel();
                let _ = self.manager.stop(id, EndReason::AdminTerminated);
                return Err(ApiError::new(
                    ozma_protocol::codes::FORBIDDEN,
                    "The isolated source is no longer authorized",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn federated_capture(&self, session: &SessionId) -> Option<FederatedCapture> {
        self.offline
            .lock()
            .expect("offline admission lock")
            .as_ref()?
            .sessions
            .get(session)?
            .federation
            .clone()
    }

    pub(crate) fn open_federated_capture(
        &self,
        binding: &FederatedCapture,
    ) -> Result<Box<dyn ozma_media::CaptureSource>, ApiError> {
        if binding.cancelled.is_cancelled() || Instant::now() >= binding.deadline {
            return Err(ApiError::new(
                ozma_protocol::codes::FORBIDDEN,
                "Retired capture",
            ));
        }
        let registry = self.isolated_registry();
        let open =
            |(source, incarnation): &(String, String)| registry.open_isolated(source, incarnation);
        match binding.sources.as_slice() {
            [one] => open(one),
            [left, right] => crate::required_pair::open(open(left)?, open(right)?),
            _ => Err(ApiError::invalid("Unsupported source group")),
        }
    }

    fn check_offline_authority(
        &self,
        offline: Option<&OfflineAdmission>,
        session: &SessionId,
    ) -> Result<(), ApiError> {
        if let Some(offline) = offline {
            if let Some(owner) = offline.sessions.get(session) {
                let at = now();
                offline.grants.check_active(&owner.grant, at)?;
                self.check_federated_source(owner, session)?;
                let record = self.manager.get(session)?;
                if at >= record.created_at.saturating_add(record.spec.ttl_seconds) {
                    return Err(ApiError::new(
                        ozma_protocol::codes::TOKEN_EXPIRED,
                        "Offline session expired",
                    ));
                }
            }
        }
        Ok(())
    }

    fn offline_offer(
        &self,
        session: &Session,
        owner: &OfflineOwner,
        offline: &OfflineAdmission,
    ) -> Result<SessionOffer, ApiError> {
        let at = now();
        let remaining = owner
            .expires_at
            .min(session.created_at.saturating_add(session.spec.ttl_seconds))
            .saturating_sub(at);
        if remaining == 0 {
            return Err(ApiError::new(
                ozma_protocol::codes::TOKEN_EXPIRED,
                "Offline session expired",
            ));
        }
        let (token, _) = self.token_issuer.issue_new(
            session.id.clone(),
            session.spec.client_id.clone(),
            Some(self.capabilities.node_id.clone()),
            session.permissions.clone(),
            remaining,
            at,
        )?;
        SessionOfferBuilder::new(session.id.clone())
            .token(token)
            .expires_in(at.saturating_mul(1000), remaining)
            .transport(
                TransportDescriptorBuilder::quic(offline.transport.endpoint.clone())
                    .certificate_fingerprint(offline.transport.fingerprint.clone())
                    .build(),
            )
            .build()
    }

    fn release_retired_picker(&self, offline: &mut OfflineAdmission) {
        if offline
            .picker_grant
            .as_ref()
            .is_some_and(|id| offline.grants.check_active(id, now()).is_err())
        {
            // Drop the X helper and camera identity pins even if no new offer
            // is prepared. Keep an empty dedicated slot for the next review.
            *self.isolated.lock().expect("isolated registry") = Some(CaptureRegistry::new());
            offline.picker_grant = None;
        }
    }

    fn expire_offline_locked(&self, offline: &mut OfflineAdmission) -> usize {
        self.release_retired_picker(offline);
        let mut focus = self.native_focus.lock().expect("native focus lock");
        let mut ended = 0;
        offline.sessions.retain(|id, owner| {
            let Ok(session) = self.manager.get(id) else {
                return false;
            };
            let at = now();
            let denied = offline.grants.check_active(&owner.grant, at).is_err()
                || at >= session.created_at.saturating_add(session.spec.ttl_seconds)
                || owner
                    .federation
                    .as_ref()
                    .is_some_and(|f| Instant::now() >= f.deadline);
            if let Some(binding) = &owner.federation {
                if denied || session.state.is_terminal() {
                    binding.cancelled.cancel();
                }
            }
            if (denied || session.state.is_terminal()) && focus.owner.as_ref() == Some(id) {
                focus.owner = None;
                let _ = self.release_native_input(&mut focus);
            }
            if denied && self.manager.stop(id, EndReason::AdminTerminated).is_ok() {
                ended += 1;
            }
            true
        });
        ended
    }

    pub(crate) fn attach_setup(
        &self,
        session: &Session,
        replacement: bool,
    ) -> Result<impl Drop + '_, ApiError> {
        struct Connection<'a>(&'a Mutex<HashMap<SessionId, bool>>, SessionId);
        impl Drop for Connection<'_> {
            fn drop(&mut self) {
                self.0
                    .lock()
                    .expect("Setup connections lock")
                    .remove(&self.1);
            }
        }
        let mut connections = self
            .setup_connections
            .lock()
            .expect("Setup connections lock");
        let control = session.permissions.contains(Permission::Control);
        if connections.contains_key(&session.id)
            || (control && !replacement && connections.values().any(|other| *other))
        {
            return Err(setup_error(
                ozma_protocol::codes::CONFLICT,
                "session",
                "The planned session already has a connection or the previous control connection is closing.",
            ));
        }
        connections.insert(session.id.clone(), control);
        Ok(Connection(&self.setup_connections, session.id.clone()))
    }

    pub(crate) fn recheck_setup_binding(&self, admission: &SetupAdmission) -> Result<(), ApiError> {
        if self.observe_setup(now())?.observation.revision != admission.plan.observation.revision {
            return Err(setup_error(
                ozma_protocol::codes::CONFLICT,
                "plan",
                "The planned native route changed.",
            ));
        }
        Ok(())
    }

    fn observe_setup(&self, at: u64) -> Result<SetupBinding, ApiError> {
        use ozma_protocol::{codes, CaptureKind};
        let unavailable =
            |requirement, reason| setup_error(codes::UNSUPPORTED, requirement, reason);
        let transport = self
            .transport_info()
            .ok_or_else(|| unavailable("picture", "The target has no native QUIC listener."))?;
        let webtransport = self
            .webtransport_info()
            .filter(|info| !info.certificate_der_base64.is_empty());
        let captures = self
            .captures
            .enumerate()
            .map_err(|error| setup_error(codes::CONFLICT, "picture", &error.message))?;
        let capture = captures
            .iter()
            .find(|capture| capture.kind != CaptureKind::Fake)
            .ok_or_else(|| unavailable("picture", "The target has no real capture source."))?;
        if captures
            .iter()
            .filter(|other| other.id == capture.id)
            .count()
            != 1
        {
            return Err(unavailable(
                "picture",
                "The capture source ID is ambiguous.",
            ));
        }
        if !self.capabilities.encode.iter().any(|encoder| {
            encoder.codec == ozma_protocol::Codec::H264 && encoder.backend != EncoderBackend::Fake
        }) || self.capabilities.budget.max_tracks == 0
        {
            return Err(unavailable(
                "picture",
                "The target has no native H.264 track provider.",
            ));
        }
        let target = ResourceRef {
            scope: SETUP_SCOPE.into(),
            resource_id: self.capabilities.node_id.to_string(),
        };
        let input = &self.capabilities.input;
        let interaction =
            (input.keyboard && input.mouse_absolute && input.release_all).then(|| {
                InteractionEndpoint {
                    resource: target.clone(),
                    endpoint_id: "native-input".into(),
                }
            });
        let route = if webtransport.is_some() {
            "webtransport"
        } else {
            "native-quic"
        };
        let route_id = format!("{route}:{}", capture.id);
        let facts = serde_json::json!([
            self.setup_instance,
            target,
            capture,
            transport.endpoint,
            transport.fingerprint,
            interaction,
            webtransport,
        ]);
        let revision = format!("{:x}", Sha256::digest(facts.to_string()));
        Ok(SetupBinding {
            target,
            observation: Evidence {
                source: SETUP_OBSERVER.into(),
                scope: SETUP_SCOPE.into(),
                status: EvidenceStatus::Complete,
                observed_at: chrono::DateTime::from_timestamp(at as i64, 0)
                    .expect("system timestamp"),
                max_age_seconds: SETUP_PLAN_SECONDS,
                revision: Some(revision),
            },
            route_id,
            capture_id: capture.id.clone(),
            capture_name: capture.name.clone(),
            interaction,
            browser: webtransport.is_some(),
        })
    }

    fn check_setup(
        &self,
        spec: &SessionSpec,
        admission: &SetupAdmission,
        grants: &PermissionSet,
    ) -> Result<(), ApiError> {
        let conflict = |reason| setup_error(ozma_protocol::codes::CONFLICT, "plan", reason);
        let observed = &admission.plan.observation;
        if admission.plan.plan_id.len() != 32
            || !admission
                .plan
                .plan_id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || admission.plan.valid_from != observed.observed_at
            || admission.plan.expires_at.timestamp_subsec_nanos() != 0
            || admission.plan.expires_at - admission.plan.valid_from
                > chrono::TimeDelta::seconds(SETUP_PLAN_SECONDS.into())
            || observed.max_age_seconds != SETUP_PLAN_SECONDS
            || admission.plan.alternatives.len() != 1
        {
            return Err(conflict("Invalid Setup plan identity or validity window."));
        }
        let at = now();
        let binding = self.observe_setup(at)?;
        let [track] = spec.tracks.as_slice() else {
            return Err(conflict(
                "Setup must request exactly one named capture track.",
            ));
        };
        let control = spec.input.keyboard;
        let pointer = if control {
            PointerMode::Absolute
        } else {
            PointerMode::None
        };
        if track.kind != TrackKind::Capture
            || track.track_id.as_str() != "video0"
            || track.source_id.as_deref() != Some(&binding.capture_id)
            || track.display.is_some()
            || track.format.is_some()
            || track.mode.is_some()
            || track.hdr
            || spec.audio.enabled
            || spec.audio.mic
            || spec.input.clipboard
            || spec.input.gamepad
            || spec.input.touch
            || spec.input.pen
            || !spec.input.owner_only
            || spec.input.pointer != pointer
            || spec.privacy.consent != ConsentRequirement::Always
            || !spec.privacy.indicate
            || spec.privacy.local_display != ozma_protocol::LocalDisplayAction::Unchanged
            || spec.transport != TransportPreference::Quic
            || !(1..=86_400).contains(&spec.ttl_seconds)
        {
            return Err(conflict(
                "The session spec does not match the native Setup binding.",
            ));
        }
        let mut providers = vec![("picture", binding.capture_id.as_str())];
        let interaction = binding.interaction.as_ref().filter(|_| control);
        if control {
            let endpoint = interaction.ok_or_else(|| {
                setup_error(
                    ozma_protocol::codes::UNSUPPORTED,
                    "input",
                    "The target has no keyboard and absolute pointer provider.",
                )
            })?;
            providers.push(("input", &endpoint.endpoint_id));
        }
        if !admission
            .plan
            .requirements
            .iter()
            .map(|requirement| (requirement.id.as_str(), requirement.capability.as_str()))
            .eq(providers
                .iter()
                .map(|(capability, _)| (*capability, *capability)))
        {
            return Err(conflict(
                "The plan does not describe the exact session requirements.",
            ));
        }
        let capabilities: Vec<_> = providers
            .into_iter()
            .map(|(capability, provider_id)| CapabilityObservation {
                target: binding.target.clone(),
                capability: capability.into(),
                finding: ProviderFinding::Executable {
                    provider_id: provider_id.into(),
                },
                evidence: binding.observation.clone(),
            })
            .collect();
        let residuals = admission
            .plan
            .check_candidate(
                &admission.alternative_id,
                &CandidateCheck {
                    request_id: &admission.plan.plan_id,
                    target: &binding.target,
                    route_id: &binding.route_id,
                    interaction,
                    observation: &binding.observation,
                    capabilities: &capabilities,
                    session_spec: spec,
                    grants,
                },
                binding.observation.observed_at,
            )
            .map_err(conflict)?;
        if residuals.is_empty() {
            Ok(())
        } else {
            Err(ApiError::new(
                ozma_protocol::codes::CONFLICT,
                "Setup plan must be reviewed again",
            )
            .with_details(serde_json::json!({"residuals": residuals})))
        }
    }

    /// Opt in to bounded telemetry from authenticated sessions. Reports are
    /// untrusted estimates. Consumers must recheck session authority on use.
    pub fn with_video_reports(
        mut self,
        reports: tokio::sync::mpsc::Sender<VideoObservation>,
    ) -> Self {
        self.video_reports = Some(reports);
        self
    }

    /// The browser camera/microphone hub for `session_id`, creating it on
    /// first use.
    ///
    /// The transport and the HTTP capture sink share this handle, so decoding
    /// state does not depend on which surface touches it first.
    pub fn client_capture(&self, session_id: &SessionId) -> ClientCaptureHub {
        self.client_captures
            .lock()
            .expect("client capture registry lock")
            .entry(session_id.clone())
            .or_default()
            .clone()
    }

    /// The capture counters for an existing hub, without creating one.
    pub fn client_capture_report(&self, session_id: &SessionId) -> Option<CaptureReport> {
        self.client_captures
            .lock()
            .expect("client capture registry lock")
            .get(session_id)
            .map(ClientCaptureHub::report)
    }

    /// The latest decoded camera frame for an existing hub as PPM.
    pub fn client_capture_ppm(&self, session_id: &SessionId) -> Option<Vec<u8>> {
        self.client_captures
            .lock()
            .expect("client capture registry lock")
            .get(session_id)
            .and_then(ClientCaptureHub::latest_ppm)
    }

    /// Replace the input sink. The node uses a HID gadget sink in production
    /// and a fake/recording sink in CI and local bring-up.
    pub fn with_input_sink(mut self, sink: SharedSink) -> Self {
        self.input = sink;
        self
    }

    /// Replace the capture registry.
    ///
    /// Hardware keeps the default V4L2+PipeWire registry; the VM profile passes
    /// a QMP screendump registry and must not inherit host capture devices.
    pub fn with_capture_registry(mut self, captures: CaptureRegistry) -> Self {
        self.shared_avc = None;
        self.captures = captures;
        self
    }

    /// Opt in one static, named X11 source. Never share dynamic or implicit inputs.
    pub fn with_shared_x11(mut self, source: &str) -> Result<Self, ApiError> {
        let captures = self.captures.enumerate()?;
        if source.trim().is_empty()
            || captures.len() != 1
            || captures[0].id != source
            || captures[0].kind != ozma_protocol::CaptureKind::X11
        {
            return Err(ApiError::invalid(
                "Shared AVC requires a single named X11 capture",
            ));
        }
        self.shared_avc = Some(crate::transport::shared::Registry::new(source));
        Ok(self)
    }

    /// Current shared pipeline starts and live subscriptions, for qualification.
    pub async fn shared_video_counts(&self) -> (u64, usize) {
        match &self.shared_avc {
            Some(pool) => pool.counts().await,
            None => (0, 0),
        }
    }

    /// Opt in to a bounded extra X11 read for a newly admitted encoder.
    pub fn with_immediate_x11_join(mut self) -> Self {
        if let Some(pool) = &mut self.shared_avc {
            pool.immediate_join = true;
        }
        self
    }

    /// Apply after selecting the shared X11 source. Declines only optional reads.
    pub fn with_x11_join_budget(mut self, budget: ozma_video::join::JoinBudget) -> Self {
        if let Some(pool) = &mut self.shared_avc {
            pool.immediate_join = true;
            pool.admission = Some(std::sync::Mutex::new(ozma_video::join::Admission::new(
                budget,
            )));
        }
        self
    }

    /// Also require recent process and host load measurements before extra X11 reads.
    #[cfg(target_os = "linux")]
    pub fn with_x11_headroom(
        self,
        budget: ozma_video::join::JoinBudget,
        limits: ozma_video::join::Headroom,
    ) -> Self {
        let mut backend = self.with_x11_join_budget(budget);
        if let Some(pool) = &mut backend.shared_avc {
            pool.monitor = Some(crate::transport::shared::load::Monitor::new(limits));
        }
        backend
    }

    /// Experimental overlap of first RGB conversion and software AVC initialization.
    pub fn with_parallel_avc_start(mut self) -> Self {
        if let Some(pool) = &mut self.shared_avc {
            pool.parallel_start = true;
        }
        self
    }

    /// Set retained RGB/I420 payload budget after enabling shared X11.
    pub fn with_i420_budget(mut self, bytes: u64) -> Self {
        if let Some(pool) = &mut self.shared_avc {
            pool.graph = ozma_video::operations::Graph::new(bytes);
        }
        self
    }

    pub fn shared_video_operations(&self) -> Vec<ozma_video::operations::Node> {
        self.shared_avc
            .as_ref()
            .map_or_else(Vec::new, |p| p.graph.snapshot())
    }

    /// Qualification control: use one conversion cache per encoder instead of per source.
    pub fn with_encoder_local_i420(mut self) -> Self {
        if let Some(pool) = &mut self.shared_avc {
            pool.reuse_conversion = false;
        }
        self
    }

    /// Successful host conversions and reuse across software encoders.
    pub fn i420_counts(&self) -> (u64, u64) {
        self.shared_avc
            .as_ref()
            .map_or((0, 0), |pool| pool.conversions.snapshot())
    }

    /// Includes pipelines still draining after the final viewer disconnects.
    pub fn active_shared_video_pipelines(&self) -> u64 {
        self.shared_avc.as_ref().map_or(0, |pool| pool.live())
    }

    /// Physical X11 source starts and currently live sources, independent of encoders.
    pub fn shared_capture_counts(&self) -> (u64, u64) {
        self.shared_avc
            .as_ref()
            .map_or((0, 0), |pool| pool.capture_counts())
    }

    /// Install explicitly selected providers separately from normal desktop discovery.
    /// Never fall back to system capture when this registry lacks a grant's source.
    pub fn with_isolated_registry(mut self, registry: CaptureRegistry) -> Self {
        self.isolated = Mutex::new(Some(registry));
        self
    }

    /// Two explicitly configured inputs feed a single output. Keep normal
    /// discovery and the public encoder track budget unchanged.
    #[cfg(target_os = "linux")]
    pub(crate) fn with_selected_pair(mut self, registry: CaptureRegistry) -> Self {
        self.isolated_input_budget = 2;
        self.with_isolated_registry(registry)
    }

    fn isolated_registry(&self) -> CaptureRegistry {
        self.isolated
            .lock()
            .expect("isolated registry")
            .as_ref()
            .unwrap_or(&self.captures)
            .clone()
    }

    /// Local provisioning only. Issue against the exact live provider instances
    /// installed in this backend; process-local selections do not survive restart.
    /// Call before serving peers and deliver the two secrets outside the media path.
    pub fn provision_required_pair(
        &mut self,
        members: [(&str, ozma_auth::offline_grant::OfflineGrantScope, u64); 2],
    ) -> Result<[String; 2], ApiError> {
        self.issue_selected_pair(members, None)
    }

    /// A replacement is installed only after both bindings persist. Admission
    /// takes the same offline lock before inspecting the isolated registry.
    pub(crate) fn issue_selected_pair(
        &self,
        members: [(&str, ozma_auth::offline_grant::OfflineGrantScope, u64); 2],
        replacement: Option<CaptureRegistry>,
    ) -> Result<[String; 2], ApiError> {
        let mut offline = self.offline.lock().expect("offline admission lock");
        let offline = offline.as_mut().ok_or_else(offline_disabled)?;
        let mut slot = self.isolated.lock().expect("isolated registry");
        if self
            .isolated_input_budget
            .max(self.capabilities.budget.max_tracks)
            < 2
            || slot.is_none()
        {
            return Err(ApiError::invalid(
                "Required pair needs a dedicated two-source registry and budget",
            ));
        }
        let [(a, first, ga), (b, second, gb)] = members;
        let registry = replacement
            .as_ref()
            .or(slot.as_ref())
            .expect("isolated registry");
        let (ga, gb) = if replacement.is_some() {
            let generation = offline
                .grants
                .next_federation_generation()
                .ok_or_else(|| ApiError::invalid("Federation generation exhausted"))?;
            (generation, generation)
        } else {
            (ga, gb)
        };
        let bind = |scope: &ozma_auth::offline_grant::OfflineGrantScope, generation| {
            let source = scope
                .sources
                .first()
                .filter(|_| scope.sources.len() == 1)
                .ok_or_else(|| ApiError::invalid("One isolated source required per grant"))?;
            Ok::<_, ApiError>(ozma_auth::offline_grant::FederationBinding {
                target: self.capabilities.node_id.clone(),
                incarnation: registry.isolated_incarnation(source)?,
                generation,
            })
        };
        let left = bind(&first, ga)?;
        let right = bind(&second, gb)?;
        let members = [(a, first, left), (b, second, right)];
        let secrets = if replacement.is_some() {
            offline.grants.issue_picker_pair(members, now())
        } else {
            offline.grants.issue_pair(members, now())
        }
        .map_err(|error| ApiError::internal(error.to_string()))?;
        if let Some(registry) = replacement {
            offline.picker_grant = Some(a.to_owned());
            *slot = Some(registry);
        }
        Ok(secrets)
    }

    /// Install an optional scene producer. The default node remains video-only
    /// until a browser or compositor integration supplies one.
    pub fn with_scene_producer(mut self, producer: Arc<dyn SceneProducer>) -> Self {
        self.scene_producer = Some(producer);
        self
    }

    pub fn scene_updates(&self, session: &Session) -> Vec<SceneUpdate> {
        self.scene_producer
            .as_ref()
            .map(|producer| producer.updates(session))
            .unwrap_or_default()
    }

    pub fn scene_updates_since(&self, session: &Session, revision: u64) -> Vec<SceneUpdate> {
        self.scene_producer
            .as_ref()
            .map(|producer| producer.updates_since(session, revision))
            .unwrap_or_default()
    }

    pub fn input_sink(&self) -> &dyn InputSink {
        self.input.as_ref()
    }

    pub(crate) fn attach_native_input<'a>(
        &'a self,
        session: &'a SessionId,
        client: &ClientId,
        setup: Option<&SetupAdmission>,
        scene: bool,
    ) -> Result<NativeInputConnection<'a>, ApiError> {
        let offline = self.offline.lock().expect("offline admission lock");
        self.check_offline_authority(offline.as_ref(), session)?;
        let replacement = setup.is_some_and(|setup| setup.expected_input_owner.is_some());
        let setup = setup.is_some();
        let mut focus = self.native_focus.lock().expect("native focus lock");
        if focus.connections.contains_key(session)
            || (setup && !replacement && focus.owner.is_some())
        {
            return Err(ApiError::new(
                ozma_protocol::codes::CONFLICT,
                "The input connection is busy",
            ));
        }
        if setup && focus.release_failed {
            return Err(ApiError::new(
                ozma_protocol::codes::CONFLICT,
                "The target input sink could not release held input",
            ));
        }
        self.manager.join(session, client)?;
        if !replacement
            && focus.owner.is_none()
            && !focus.release_failed
            && !self.manager.control_transferred(session)
        {
            match self.manager.claim_control(session, client) {
                Ok(_) => focus.owner = Some(session.clone()),
                Err(error) if setup => return Err(error),
                Err(error) => tracing::debug!(%error, "Native connection remains view-only"),
            }
        }
        focus.connections.insert(
            session.clone(),
            FocusConnection {
                client: client.clone(),
                sent_video: false,
                accepted_input: false,
                scene: scene && self.scene_producer.is_some(),
            },
        );
        Ok(NativeInputConnection {
            backend: self,
            session,
        })
    }

    /// Target-local fixture operation. Call only after observing that the
    /// replacement presents the same workload and satisfies its requirements.
    /// Sending video alone is not evidence of a usable presentation. Pass the
    /// exact requirements of the approved attempt; never relax them on retry.
    pub fn transfer_native_focus(
        &self,
        from: &SessionId,
        to: &SessionId,
        required: NativePresentationRequirement,
    ) -> Result<(), ApiError> {
        if self.manager.is_setup_session(from) || self.manager.is_setup_session(to) {
            return Err(ApiError::new(
                ozma_protocol::codes::CONFLICT,
                "Setup control requires the local handoff operation",
            ));
        }
        self.transfer_prepared_focus(from, to, required)
    }

    pub(crate) fn transfer_offline_focus(
        &self,
        from: &SessionId,
        to: &SessionId,
    ) -> Result<(), ApiError> {
        let offline = self.offline.lock().expect("offline admission lock");
        let offline = offline.as_ref().ok_or_else(offline_disabled)?;
        if !offline.sessions.contains_key(from) || !offline.sessions.contains_key(to) {
            return Err(ApiError::new(
                ozma_protocol::codes::FORBIDDEN,
                "Handoff requires two offline sessions",
            ));
        }
        self.transfer_prepared_focus_locked(
            from,
            to,
            NativePresentationRequirement::Video,
            Some(offline),
        )
    }

    fn transfer_prepared_focus(
        &self,
        from: &SessionId,
        to: &SessionId,
        required: NativePresentationRequirement,
    ) -> Result<(), ApiError> {
        let offline = self.offline.lock().expect("offline admission lock");
        self.transfer_prepared_focus_locked(from, to, required, offline.as_ref())
    }

    fn transfer_prepared_focus_locked(
        &self,
        from: &SessionId,
        to: &SessionId,
        required: NativePresentationRequirement,
        offline: Option<&OfflineAdmission>,
    ) -> Result<(), ApiError> {
        self.check_offline_authority(offline, from)?;
        self.check_offline_authority(offline, to)?;
        let mut focus = self.native_focus.lock().expect("native focus lock");
        let conflict = |message| ApiError::new(ozma_protocol::codes::CONFLICT, message);
        if focus.owner.as_ref() != Some(from) || focus.release_failed {
            return Err(conflict("The expected endpoint does not own target input"));
        }
        let next = focus
            .connections
            .get(to)
            .filter(|next| next.sent_video)
            .ok_or_else(|| {
                conflict("The replacement control connection has not sent prepared video")
            })?;
        if matches!(required, NativePresentationRequirement::Scene) && !next.scene {
            return Err(ApiError::new(
                ozma_protocol::codes::UNSUPPORTED,
                "The replacement cannot preserve the required scene presentation",
            ));
        }
        let current = self.manager.get(from)?;
        let replacement = self.manager.get(to)?;
        if current.spec.tracks != replacement.spec.tracks
            || current
                .spec
                .tracks
                .first()
                .and_then(|track| track.source_id.as_ref())
                .is_none()
        {
            return Err(conflict(
                "The replacement does not use the same capture tracks",
            ));
        }
        let next_client = next.client.clone();
        let previous_client = focus.connections[from].client.clone();
        self.manager
            .transfer_control(from, &previous_client, to, &next_client, || {
                self.release_native_input(&mut focus)
            })?;
        focus.owner = Some(to.clone());
        Ok(())
    }

    fn release_native_input(&self, focus: &mut NativeFocus) -> Result<(), ApiError> {
        self.input.release_all().inspect_err(|error| {
            // A sink can lose its local knowledge of held keys on failure.
            // Don't admit another owner against an unknown target state.
            focus.release_failed = true;
            tracing::warn!(%error, "Native input release failed; target focus disabled");
        })
    }

    pub(crate) fn submit_native_input(
        &self,
        session: &SessionId,
        client: &ClientId,
        event: &InputEvent,
    ) -> Result<(), ApiError> {
        let mut offline = self.offline.lock().expect("offline admission lock");
        if let Err(error) = self.check_offline_authority(offline.as_ref(), session) {
            if let Some(offline) = offline.as_mut() {
                self.expire_offline_locked(offline);
            }
            return Err(error);
        }
        let mut focus = self.native_focus.lock().expect("native focus lock");
        if focus.owner.as_ref() != Some(session) || focus.release_failed {
            return Err(ApiError::new(
                ozma_protocol::codes::FORBIDDEN,
                "The connection does not own target input",
            ));
        }
        self.manager
            .apply_input(session, client, || self.input.submit(event))?;
        // Count only the keyboard/pointer events covered by the Setup plan.
        // Cleanup such as ReleaseAll is not evidence of delivered user input.
        let keyboard_or_pointer = matches!(
            event,
            InputEvent::Key { .. }
                | InputEvent::PointerAbsolute { .. }
                | InputEvent::Button { .. }
                | InputEvent::Wheel { .. }
        );
        if let Some(connection) = focus
            .connections
            .get_mut(session)
            .filter(|_| keyboard_or_pointer)
        {
            connection.accepted_input = true;
        }
        Ok(())
    }

    /// Replace the encoder registry with one that has been probed against the
    /// host. The advertised capabilities are updated to match.
    pub fn with_encoder_registry(mut self, encoders: EncoderRegistry) -> Self {
        self.capabilities.encode = encoders.capabilities().to_vec();
        self.encoders = encoders;
        self
    }

    /// Select and construct an encoder for a raw capture format.
    pub fn build_encoder(
        &self,
        input: ozma_media::FrameFormat,
        max_fps: u32,
        max_bitrate_kbps: u32,
    ) -> Result<SelectedEncoder, ApiError> {
        let request = ozma_protocol::MediaFormat::new(
            ozma_protocol::Codec::H264,
            input.width.max(2),
            input.height.max(2),
            max_fps,
            max_bitrate_kbps,
        );
        let selection = self.encoders.select_buildable(&request)?;
        selection.build_encoder(input)
    }

    pub(crate) fn fake_fallback_encoder(
        input: ozma_media::FrameFormat,
        max_bitrate_kbps: u32,
    ) -> SelectedEncoder {
        SelectedEncoder::Fake(ozma_media::FakeEncoder::h264(input, max_bitrate_kbps))
    }

    fn requested_max_fps(spec: &SessionSpec) -> u32 {
        spec.quality
            .map_or(DEFAULT_VIDEO_MAX_FPS, |quality| quality.max_fps)
    }

    fn requested_max_bitrate_kbps(spec: &SessionSpec) -> u32 {
        spec.quality
            .map_or(DEFAULT_VIDEO_MAX_BITRATE_KBPS, |quality| {
                quality.max_bitrate_kbps
            })
    }

    fn encoder_max_fps(&self) -> u32 {
        self.encoders
            .capabilities()
            .iter()
            .filter(|encoder| {
                encoder.codec == ozma_protocol::Codec::H264
                    && matches!(
                        encoder.backend,
                        EncoderBackend::Software | EncoderBackend::Vaapi | EncoderBackend::Fake
                    )
            })
            .map(|encoder| encoder.max_fps)
            .filter(|fps| *fps > 0)
            .max()
            .unwrap_or(30)
            .min(30)
    }

    /// Resolve the requested limit against the node's currently usable H.264
    /// encoder capabilities. This same value is passed to encoder selection
    /// and the capture-frame limiter.
    pub fn effective_max_fps(&self, spec: &SessionSpec) -> u32 {
        Self::requested_max_fps(spec).min(self.encoder_max_fps())
    }

    fn max_bitrate_cap(&self) -> (u32, &'static str) {
        let budget = self.capabilities.budget.max_bitrate_kbps;
        if budget > 0 && budget < PRODUCT_MAX_VIDEO_BITRATE_KBPS {
            (budget, "node-resource-budget")
        } else {
            (PRODUCT_MAX_VIDEO_BITRATE_KBPS, "product-policy")
        }
    }

    pub(crate) fn effective_max_bitrate_kbps(&self, spec: &SessionSpec) -> (u32, &'static str) {
        let (cap, source) = self.max_bitrate_cap();
        let requested = Self::requested_max_bitrate_kbps(spec);
        if requested > cap {
            (cap, source)
        } else {
            (requested, "")
        }
    }

    fn validate_quality(spec: &SessionSpec) -> Result<(), ApiError> {
        if let Some(quality) = spec.quality {
            if !matches!(quality.max_fps, 15 | 24 | 30) {
                return Err(ApiError::invalid(
                    "The requested maximum frame rate must be 15, 24, or 30 FPS.",
                ));
            }
            if !matches!(quality.max_bitrate_kbps, 1_000 | 2_000 | 4_000) {
                return Err(ApiError::invalid(
                    "The requested maximum video bitrate must be 1000, 2000, or 4000 kbps.",
                ));
            }
        }
        Ok(())
    }

    pub fn manager(&self) -> &SessionManager {
        &self.manager
    }

    pub fn display_provider(&self) -> &dyn VirtualDisplayProvider {
        &self.displays
    }

    /// Open a capture source by id, or the first discovered source. The
    /// transport falls back to the deterministic fake source when no hardware
    /// is present.
    pub fn open_capture(
        &self,
        id: Option<&str>,
    ) -> Result<Box<dyn ozma_media::CaptureSource>, ApiError> {
        match id {
            Some(id) => self.captures.open_id(id),
            None => {
                let first = self
                    .captures
                    .enumerate()?
                    .into_iter()
                    .next()
                    .ok_or_else(|| {
                        ApiError::new(
                            ozma_protocol::error::codes::CAPTURE_UNAVAILABLE,
                            "No capture source is available",
                        )
                    })?;
                self.captures.open(&first)
            }
        }
    }

    /// Configure the native transport endpoint advertised in session offers.
    pub fn configure_transport(
        &self,
        endpoint: impl Into<String>,
        certificate_fingerprint: impl Into<String>,
    ) {
        self.configure_transport_with_certificate(endpoint, certificate_fingerprint, &[]);
    }

    /// Configure the native endpoint and publish the certificate clients pin.
    pub fn configure_transport_with_certificate(
        &self,
        endpoint: impl Into<String>,
        certificate_fingerprint: impl Into<String>,
        certificate_der: &[u8],
    ) {
        use base64::Engine as _;
        *self.transport.lock().expect("transport lock") = Some(TransportOffer {
            endpoint: endpoint.into(),
            certificate_fingerprint: certificate_fingerprint.into(),
            certificate_der_base64: base64::engine::general_purpose::STANDARD
                .encode(certificate_der),
            relay: None,
        });
    }

    /// Publish the TURN relay candidate for an already-bound relay listener.
    ///
    /// Call this only after the allocation succeeded; offers include it only
    /// while it is still live. A fresh transport configuration clears it.
    pub fn configure_relay_candidate(&self, candidate: ozma_protocol::TransportCandidate) {
        if let Some(offer) = self.transport.lock().expect("transport lock").as_mut() {
            offer.relay = Some(candidate);
        }
    }

    /// Apply controller-issued TURN credentials, overriding the development
    /// `OZMA_TURN_*` values. Expired or malformed credentials are ignored so
    /// the environment fallback remains usable.
    pub fn with_turn_credentials(
        mut self,
        credentials: Option<&crate::registration::TurnCredentialSet>,
    ) -> Self {
        if let Some(credentials) = credentials {
            if let Err(error) =
                credentials.apply_to_candidate_config(&mut self.candidate_config, SystemTime::now())
            {
                tracing::warn!(%error, "controller TURN credentials ignored; keeping environment credentials");
            }
        }
        self
    }

    /// Session relay configuration from `OZMA_TURN_SERVERS` and credentials,
    /// or from controller-issued credentials when they were injected.
    pub fn relay_config(&self) -> Option<ozma_transport::TurnRelayConfig> {
        if self.candidate_config.relay_policy == RelayPolicy::Never {
            return None;
        }
        self.candidate_config.relay_config()
    }

    /// Configure the browser-facing WebTransport endpoint advertised in session
    /// offers. The URL is the complete `https://host:port/session` address.
    pub fn configure_webtransport(
        &self,
        endpoint: impl Into<String>,
        certificate_fingerprint: impl Into<String>,
    ) {
        self.configure_webtransport_with_certificate(endpoint, certificate_fingerprint, &[]);
    }

    /// Configure the WebTransport endpoint and publish the certificate the
    /// browser pins.
    pub fn configure_webtransport_with_certificate(
        &self,
        endpoint: impl Into<String>,
        certificate_fingerprint: impl Into<String>,
        certificate_der: &[u8],
    ) {
        use base64::Engine as _;
        *self.webtransport.lock().expect("webtransport lock") = Some(TransportOffer {
            endpoint: endpoint.into(),
            certificate_fingerprint: certificate_fingerprint.into(),
            certificate_der_base64: base64::engine::general_purpose::STANDARD
                .encode(certificate_der),
            relay: None,
        });
    }

    /// The WebTransport listener's public details, if one is configured.
    pub fn webtransport_info(&self) -> Option<WebTransportInfo> {
        self.webtransport
            .lock()
            .expect("webtransport lock")
            .as_ref()
            .map(|transport| WebTransportInfo {
                endpoint: transport.endpoint.clone(),
                fingerprint: transport.certificate_fingerprint.clone(),
                certificate_der_base64: transport.certificate_der_base64.clone(),
            })
    }

    /// Verify a controller-issued session token for this node.
    ///
    /// The token must be bound to this node's id, use the expected
    /// issuer/audience/key-id/purpose policy, and not have been used before
    /// (the node enables the bounded replay cache). Session and client binding
    /// is checked by the transport call site once it has resolved the session.
    pub fn verify_token(&self, token: &str) -> Result<TokenClaims, ApiError> {
        self.token_verifier
            .verify_for_node(token, now(), &self.capabilities.node_id)
    }

    /// Expire idle sessions and consent requests. The supervisor should call
    /// this periodically.
    pub fn expire(&self) -> usize {
        let mut offline = self.offline.lock().expect("offline admission lock");
        let ended = self.manager.expire(now());
        ended
            + offline
                .as_mut()
                .map_or(0, |offline| self.expire_offline_locked(offline))
    }

    /// Gather candidate paths for one local transport endpoint.
    ///
    /// Host candidates are synchronous. STUN gathering runs on a multi-thread
    /// runtime; on other runtimes (and in unit tests) only host candidates are
    /// returned. Relay candidates are never gathered here: the bound session
    /// relay listener supplies the only usable relay path, after its allocation
    /// succeeded.
    fn session_candidates(
        &self,
        endpoint: &str,
        ttl_seconds: u64,
        certificate_fingerprint: Option<&str>,
    ) -> Vec<ozma_protocol::TransportCandidate> {
        // A listener bound to loopback cannot receive on the machine's LAN
        // interfaces. Preserve the direct candidate alongside any TURN path.
        let address = endpoint
            .strip_prefix("quic://")
            .unwrap_or(endpoint)
            .trim_end_matches('/');
        if address
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|a| a.ip().is_loopback())
        {
            return vec![ozma_protocol::TransportCandidate {
                kind: ozma_protocol::TransportCandidateKind::Host,
                mode: ozma_protocol::TransportMode::Quic,
                endpoint: address.to_owned(),
                priority: ozma_transport::HOST_PRIORITY,
                expires_at: now_ms().saturating_add(ttl_seconds.saturating_mul(1000)),
                certificate_fingerprint: certificate_fingerprint.map(str::to_owned),
                relay: None,
            }];
        }
        let Some(port) = endpoint_port(endpoint) else {
            return Vec::new();
        };
        let now = Instant::now();
        if let Some(cached) = self
            .candidate_cache
            .lock()
            .expect("candidate cache lock")
            .as_ref()
        {
            if cached.port == port && cached.refresh_at > now {
                return cached.set.active(now_ms()).into_iter().cloned().collect();
            }
        }

        let ttl = Duration::from_secs(ttl_seconds.max(60));
        let mut config = self.candidate_config.clone();
        // Session relays come from the bound TURN listener, not from a
        // throw-away gatherer allocation with no QUIC listener behind it.
        config.relay_policy = RelayPolicy::Never;
        let mut gatherer = CandidateGatherer::new(config, port);
        gatherer = gatherer.with_ttl(ttl);
        if let Some(fingerprint) = certificate_fingerprint {
            gatherer = gatherer.with_certificate_fingerprint(fingerprint);
        }
        let uses_network = !gatherer.config().stun_servers.is_empty();
        let set = if uses_network {
            match tokio::runtime::Handle::try_current() {
                Ok(handle)
                    if matches!(
                        handle.runtime_flavor(),
                        tokio::runtime::RuntimeFlavor::MultiThread
                    ) =>
                {
                    tokio::task::block_in_place(|| handle.block_on(gatherer.gather(false)))
                }
                _ => gatherer.gather_hosts(),
            }
        } else {
            gatherer.gather_hosts()
        };

        let current = now_ms();
        let candidates: Vec<_> = set.active(current).into_iter().cloned().collect();
        let next_expiry = set
            .candidates()
            .iter()
            .filter(|candidate| candidate.expires_at > current)
            .map(|candidate| candidate.expires_at)
            .min();
        let refresh_at = match next_expiry {
            Some(expiry) => {
                now + Duration::from_millis(expiry.saturating_sub(current).saturating_sub(30_000))
            }
            None => now + Duration::from_secs(5),
        };
        let refresh_at = refresh_at.max(now + Duration::from_secs(5));
        *self.candidate_cache.lock().expect("candidate cache lock") = Some(CachedCandidates {
            port,
            refresh_at,
            set,
        });
        candidates
    }
}

impl ClientCaptureSink for SessionBackend {
    fn capture_report(&self, session_id: &SessionId) -> Option<CaptureReport> {
        self.client_capture_report(session_id)
    }

    fn capture_frame_ppm(&self, session_id: &SessionId) -> Option<Vec<u8>> {
        self.client_capture_ppm(session_id)
    }
}

impl NodeBackend for SessionBackend {
    fn version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    fn capabilities(&self) -> NodeCapabilities {
        self.capabilities.clone()
    }

    fn diagnostics(&self) -> DiagnosticReport {
        let mut checks = Vec::new();
        checks.push(DiagnosticCheck::ok("protocol", "Protocol 1.0"));
        if self.capabilities.capture.is_empty() {
            checks.push(
                DiagnosticCheck::warn("capture", "No capture source is available")
                    .with_remediation(
                        "Attach an HDMI capture device or enable the video capability.",
                    ),
            );
        } else {
            checks.push(DiagnosticCheck::ok(
                "capture",
                format!("{} capture source(s)", self.capabilities.capture.len()),
            ));
        }
        if self.capabilities.encode.is_empty() {
            checks.push(
                DiagnosticCheck::fail("encoder", "No encoder is available").with_remediation(
                    "Install a hardware encoder or enable the software fallback.",
                ),
            );
        } else {
            checks.push(DiagnosticCheck::ok(
                "encoder",
                format!("{} encoder(s)", self.capabilities.encode.len()),
            ));
        }
        if self.capabilities.display.supported {
            checks.push(DiagnosticCheck::ok(
                "display",
                "Virtual displays are supported on this platform",
            ));
        } else {
            checks.push(DiagnosticCheck::skip(
                "display",
                "Virtual displays are not supported; use a labelled mirror",
            ));
        }
        let quic_backend = ozma_transport::quic::session_backend_status();
        match quic_backend.selected {
            Some(kind) => checks.push(DiagnosticCheck::ok(
                "quic-backend",
                format!("QUIC backend: {} ({})", kind.as_str(), quic_backend.detail),
            )),
            None => checks.push(
                DiagnosticCheck::fail("quic-backend", quic_backend.detail.clone())
                    .with_remediation("Set OZMA_QUIC_BACKEND=userspace or auto."),
            ),
        }
        let sessions = self.manager.list();
        let active = sessions
            .iter()
            .filter(|session| session.state.is_active())
            .count();
        checks.push(DiagnosticCheck {
            id: "sessions".to_owned(),
            status: CheckStatus::Ok,
            message: format!("{} session(s), {active} active", sessions.len()),
            remediation: None,
        });
        DiagnosticReport::new(checks, now())
    }

    fn metrics(&self) -> RuntimeMetrics {
        let sessions = self.manager.list();
        RuntimeMetrics {
            sessions: sessions.len() as u32,
            active_streams: sessions
                .iter()
                .filter(|session| {
                    matches!(
                        session.state,
                        SessionState::Streaming | SessionState::Degraded
                    )
                })
                .count() as u32,
            ..RuntimeMetrics::default()
        }
    }

    fn list_sessions(&self) -> Vec<Session> {
        self.manager.list()
    }

    fn get_session(&self, id: &SessionId) -> Option<Session> {
        self.manager.get(id).ok()
    }

    fn create_session(&self, mut spec: SessionSpec) -> Result<Session, ApiError> {
        Self::validate_quality(&spec)?;
        // Start with only the permissions implied by the user's session
        // choices. A later controller grant or local policy may narrow this
        // set further; it must never silently widen it to every permission.
        let granted = spec.required_permissions();
        // A controller cannot opt out of local approval for remote input by
        // setting privacy.consent = "never". Enforce this at the target node,
        // where the requested capabilities are known and before the session
        // is created. The consent decision itself still needs a target-local
        // authorization surface; the remote approval route is not that.
        if granted.contains(Permission::Control) {
            spec.privacy.consent = ConsentRequirement::Always;
        }
        self.manager.create(spec, granted, now())
    }

    fn setup_binding(&self) -> Result<serde_json::Value, ApiError> {
        let binding = self.observe_setup(now())?;
        Ok(serde_json::json!({
            "target": binding.target, "observation": binding.observation,
            "route_id": binding.route_id, "capture_id": binding.capture_id,
            "capture_name": binding.capture_name, "interaction": binding.interaction,
            "browser": binding.browser,
        }))
    }

    fn create_setup_session(
        &self,
        spec: SessionSpec,
        admission: SetupAdmission,
    ) -> Result<Session, ApiError> {
        Self::validate_quality(&spec)?;
        let grants = spec.required_permissions();
        self.check_setup(&spec, &admission, &grants)?;
        self.expire();
        let at = now();
        if at >= admission.plan.expires_at.timestamp() as u64 {
            return Err(setup_error(
                ozma_protocol::codes::CONFLICT,
                "plan",
                "Setup plan expired before admission.",
            ));
        }
        self.manager.create_setup(
            spec,
            grants,
            at,
            admission,
            usize::from(self.capabilities.budget.max_sessions),
        )
    }

    fn handoff_setup_input(&self, from: &SessionId, to: &SessionId) -> Result<(), ApiError> {
        let admission = self.manager.setup_admission(to).ok_or_else(|| {
            ApiError::new(
                ozma_protocol::codes::CONFLICT,
                "The replacement is not a Setup session",
            )
        })?;
        self.recheck_setup_binding(&admission)?;
        // Normal Setup negotiates flattened video. The local operator checks
        // the rendered replacement before invoking this separate operation.
        self.transfer_prepared_focus(from, to, NativePresentationRequirement::Video)
    }

    fn setup_feedback(&self, session: &Session) -> Option<serde_json::Value> {
        let admission = self.manager.setup_admission(&session.id)?;
        let policy_receipt = self
            .permission_aperture(session)
            .ok()
            .flatten()
            .and_then(|receipt| serde_json::from_value(receipt).ok());
        let (owns_input, accepted_input, previous_owns_input, handoff_available) = {
            let focus = self.native_focus.lock().expect("native focus lock");
            let owns_input = session.state.is_active()
                && !focus.release_failed
                && focus.owner.as_ref() == Some(&session.id);
            let connection = focus.connections.get(&session.id);
            let accepted_input = owns_input && connection.is_some_and(|conn| conn.accepted_input);
            let previous_owns_input = !focus.release_failed
                && admission
                    .expected_input_owner
                    .as_ref()
                    .is_some_and(|owner| focus.owner.as_ref() == Some(owner));
            let handoff_available =
                previous_owns_input && connection.is_some_and(|conn| conn.sent_video);
            (
                owns_input,
                accepted_input,
                previous_owns_input,
                handoff_available,
            )
        };
        let feedback = Feedback {
            request_id: admission.plan.request_id.clone(),
            plan_id: admission.plan.plan_id.clone(),
            alternative_id: admission.alternative_id.clone(),
            session_id: session.id.clone(),
            session_state: session.state,
            policy_receipt,
            outcomes: accepted_input
                .then(|| EffectiveOutcome {
                    requirement: "input".into(),
                    outcome: Outcome::Acknowledged,
                })
                .into_iter()
                .collect(),
        };
        let admitted_at = chrono::DateTime::from_timestamp(session.created_at as i64, 0)?;
        let observed_at = chrono::DateTime::from_timestamp(now() as i64, 0)?;
        let correlation = AdmittedCandidate {
            alternative_id: &admission.alternative_id,
            session_id: &session.id,
            admitted_at,
        };
        let mut residuals = feedback
            .verification_residuals(&admission.plan, &correlation, observed_at)
            .ok()?;
        // Native Setup has no target-trusted picture or application observer.
        // A sent frame, focus ownership, and policy receipts give no effect credit.
        for residual in &mut residuals {
            match residual.requirement.as_str() {
                "picture" => {
                    residual.reason =
                        "The node has no receiver picture observation for this session.".into();
                    residual.recourse =
                        "Check the intended picture in the connected viewer.".into();
                }
                "input" => {
                    residual.reason = if accepted_input {
                        "The target input sink accepted input; its effect on the target is unverified."
                    } else {
                        "The node has no target-observed input effect for this session."
                    }
                    .into();
                    residual.recourse =
                        "Check that an authorized action changes the intended target application."
                            .into();
                }
                _ => {}
            }
        }
        if let Some(reason) = session.end_reason {
            residuals.push(Residual {
                requirement: "session".into(),
                reason: format!("Target ended this session: {reason:?}."),
                recourse: "Review target status before approving another plan.".into(),
            });
        }
        Some(serde_json::json!({
            "feedback": feedback, "residuals": residuals, "owns_input": owns_input,
            "previous_owns_input": previous_owns_input,
            "expected_input_owner": admission.expected_input_owner, "handoff_available": handoff_available,
        }))
    }

    fn permission_aperture(
        &self,
        session: &Session,
    ) -> Result<Option<serde_json::Value>, ApiError> {
        let names = |permissions: &PermissionSet| {
            permissions
                .clone()
                .into_iter()
                .map(|permission| permission.to_string())
                .collect::<Vec<_>>()
        };
        let physiology = Aperture::new().with(
            Dimension::Permissions,
            Value::set(ozma_protocol::Permission::ALL.map(|permission| permission.to_string())),
        );
        let grant = Frame::new(
            "session-grant",
            Provenance::Forced,
            Aperture::new().with(
                Dimension::Permissions,
                Value::set(names(&session.permissions)),
            ),
        );
        let request = Aperture::new().with(
            Dimension::Permissions,
            Value::set(names(&session.spec.required_permissions())),
        );
        let evaluation =
            evaluate_with_policy_version(&physiology, &[grant], &request, "session-permissions-v1")
                .map_err(|error| {
                    ApiError::new(
                        "aperture.invalid",
                        "Unable to evaluate the session permission policy",
                    )
                    .with_details(serde_json::json!({ "reason": error.to_string() }))
                })?;
        let receipt = match evaluation {
            ozma_aperture::Evaluation::Admitted(admission) => admission.receipt,
            ozma_aperture::Evaluation::Residual(residual) => residual.receipt,
        };
        let value = serde_json::to_value(receipt).map_err(|error| {
            ApiError::internal(format!("Unable to serialize permission receipt: {error}"))
        })?;
        Ok(Some(value))
    }

    fn quality_receipt(&self, session: &Session) -> Result<Option<serde_json::Value>, ApiError> {
        let requested = Self::requested_max_fps(&session.spec);
        let requested_bitrate = Self::requested_max_bitrate_kbps(&session.spec);
        let capability_max = self.encoder_max_fps();
        let (bitrate_cap, _) = self.max_bitrate_cap();
        let physiology = Aperture::new()
            .with(Dimension::Fps, Value::number(u64::from(capability_max)))
            .with(
                Dimension::BitrateKbps,
                Value::number(u64::from(bitrate_cap)),
            );
        let request = Aperture::new()
            .with(Dimension::Fps, Value::number(u64::from(requested)))
            .with(
                Dimension::BitrateKbps,
                Value::number(u64::from(requested_bitrate)),
            );
        let requested_ceiling =
            Frame::new("session-video-ceiling", Provenance::Forced, request.clone());
        let evaluation = evaluate_with_policy_version(
            &physiology,
            &[requested_ceiling],
            &request,
            "session-video-quality-v1",
        )
        .map_err(|error| {
            ApiError::new(
                "aperture.invalid",
                "Unable to evaluate the session video quality policy",
            )
            .with_details(serde_json::json!({ "reason": error.to_string() }))
        })?;
        let effective = self.effective_max_fps(&session.spec);
        let mut limiting = Vec::new();
        if effective < requested {
            limiting.push(serde_json::json!({
                "source": "encoder-capability",
                "max_fps": effective,
            }));
        }
        let (effective_bitrate, bitrate_limit_source) =
            self.effective_max_bitrate_kbps(&session.spec);
        if effective_bitrate < requested_bitrate {
            limiting.push(serde_json::json!({
                "source": bitrate_limit_source,
                "max_bitrate_kbps": effective_bitrate,
            }));
        }
        let policy_receipt = match evaluation {
            ozma_aperture::Evaluation::Admitted(admission) => admission.receipt,
            ozma_aperture::Evaluation::Residual(residual) => residual.receipt,
        };
        Ok(Some(serde_json::json!({
            "requested": {
                "max_fps": requested,
                "max_bitrate_kbps": requested_bitrate,
            },
            "effective": {
                "max_fps": effective,
                "max_bitrate_kbps": effective_bitrate,
            },
            "limiting": limiting,
            "policy_receipt": policy_receipt,
        })))
    }

    fn start_session(&self, id: &SessionId) -> Result<Session, ApiError> {
        if let Some(admission) = self.manager.setup_admission(id) {
            self.expire();
            let session = self.manager.get(id)?;
            if session.started_at.is_none() && !session.state.is_terminal() {
                if let Err(error) =
                    self.check_setup(&session.spec, &admission, &session.permissions)
                {
                    let _ = self.manager.stop(id, EndReason::Failed);
                    return Err(error);
                }
            }
            return self.manager.start(id);
        }
        let session = self.manager.start(id)?;
        // The fake/local pipeline starts immediately. A transport-backed
        // session calls `mark_streaming` when the first media path is ready.
        match self.manager.mark_streaming(id) {
            Ok(session) => Ok(session),
            Err(_) => Ok(session),
        }
    }

    fn stop_session(&self, id: &SessionId, reason: EndReason) -> Result<Session, ApiError> {
        self.manager.stop(id, reason)
    }

    fn approve_consent(&self, id: &SessionId, by: &str) -> Result<Session, ApiError> {
        self.manager.approve_consent(id, by)
    }

    fn deny_consent(&self, id: &SessionId, by: &str) -> Result<Session, ApiError> {
        self.manager.deny_consent(id, by)
    }

    fn resume_session(
        &self,
        id: &SessionId,
        client_id: &ozma_protocol::ClientId,
    ) -> Result<Session, ApiError> {
        self.manager.resume(id, client_id)
    }

    fn transport_info(&self) -> Option<TransportInfo> {
        self.transport
            .lock()
            .expect("transport lock")
            .as_ref()
            .map(|transport| TransportInfo {
                endpoint: transport.endpoint.clone(),
                fingerprint: transport.certificate_fingerprint.clone(),
                certificate_der_base64: transport.certificate_der_base64.clone(),
            })
    }

    fn session_offer(&self, session: &Session) -> Result<SessionOffer, ApiError> {
        if self
            .offline
            .lock()
            .expect("offline admission lock")
            .as_ref()
            .is_some_and(|offline| offline.sessions.contains_key(&session.id))
        {
            return Err(ApiError::new(
                ozma_protocol::codes::FORBIDDEN,
                "Offline offers require the scoped peer listener",
            ));
        }
        let setup = self.manager.setup_admission(&session.id);
        let planned = setup.is_some();
        if planned && (session.started_at.is_none() || session.state.is_terminal()) {
            return Err(ApiError::new(
                ozma_protocol::codes::SESSION_NOT_READY,
                "Setup session is not active",
            ));
        }
        if setup.as_ref().is_some_and(SetupAdmission::uses_browser) {
            let webtransport = self.webtransport_info().ok_or_else(|| {
                setup_error(
                    ozma_protocol::codes::CONFLICT,
                    "picture",
                    "The approved browser listener is unavailable.",
                )
            })?;
            let ttl = session.spec.ttl_seconds;
            let (token, _) = self.token_issuer.issue_new(
                session.id.clone(),
                session.spec.client_id.clone(),
                Some(self.capabilities.node_id.clone()),
                session.permissions.clone(),
                ttl,
                now(),
            )?;
            return SessionOfferBuilder::new(session.id.clone())
                .token(token)
                .expires_in(now_ms(), ttl)
                .transport(
                    TransportDescriptorBuilder::new(TransportMode::Quic)
                        .endpoint(webtransport.endpoint)
                        .secure(true)
                        .alpn("h3")
                        .certificate_fingerprint(webtransport.fingerprint)
                        .channels(ChannelMap::default_session())
                        .build(),
                )
                .build();
        }
        let transport = self
            .transport
            .lock()
            .expect("transport lock")
            .clone()
            .ok_or_else(|| {
                ApiError::new(
                    ozma_protocol::error::codes::TRANSPORT_UNAVAILABLE,
                    "No native transport endpoint is configured",
                )
            })?;

        let ttl = session.spec.ttl_seconds;
        let (token, _claims) = self.token_issuer.issue_new(
            session.id.clone(),
            session.spec.client_id.clone(),
            Some(self.capabilities.node_id.clone()),
            session.permissions.clone(),
            ttl,
            now(),
        )?;

        let now_ms = now_ms();
        let relay_candidate = transport.relay.clone().filter(|candidate| {
            !planned && (candidate.expires_at == 0 || candidate.expires_at > now_ms)
        });
        let mut candidates = if planned {
            Vec::new()
        } else {
            self.session_candidates(
                &transport.endpoint,
                ttl,
                Some(transport.certificate_fingerprint.as_str()),
            )
        };
        if let Some(candidate) = relay_candidate {
            if !candidates
                .iter()
                .any(|existing| existing.endpoint == candidate.endpoint)
            {
                candidates.push(candidate);
            }
        }
        let mut descriptor = TransportDescriptorBuilder::quic(transport.endpoint)
            .certificate_fingerprint(transport.certificate_fingerprint.clone());
        if !candidates.is_empty() {
            descriptor = descriptor.candidates(candidates.clone());
        }
        let mut offer = SessionOfferBuilder::new(session.id.clone())
            .token(token)
            .expires_in(now().saturating_mul(1_000), ttl)
            .transport(descriptor.build());
        if !candidates.is_empty() {
            offer = offer.candidates(candidates);
        }

        // A browser cannot speak the raw QUIC listener, so advertise the
        // WebTransport endpoint as a second QUIC-family path. The raw
        // `quic://` descriptor stays first so native clients are unaffected.
        if let Some(webtransport) = self
            .webtransport
            .lock()
            .expect("webtransport lock")
            .clone()
            .filter(|_| !planned)
        {
            let mut descriptor = TransportDescriptorBuilder::new(TransportMode::Quic)
                .endpoint(webtransport.endpoint)
                .secure(true)
                .alpn("h3")
                .channels(ChannelMap::default_session());
            if webtransport.certificate_fingerprint != transport.certificate_fingerprint {
                descriptor =
                    descriptor.certificate_fingerprint(webtransport.certificate_fingerprint);
            }
            offer = offer.transport(descriptor.build());
        }

        let offer = offer.build()?;
        if !offer
            .transports
            .iter()
            .any(|transport| transport.mode == TransportMode::Quic)
        {
            return Err(ApiError::internal("session offer has no QUIC transport"));
        }
        Ok(offer)
    }

    fn list_displays(&self) -> Vec<VirtualDisplaySpec> {
        self.displays
            .displays()
            .into_iter()
            .map(|display| display.spec)
            .collect()
    }

    fn create_display(&self, spec: VirtualDisplaySpec) -> Result<VirtualDisplaySpec, ApiError> {
        let display = self.displays.create(spec)?;
        Ok(display.spec)
    }

    fn destroy_display(&self, id: &DisplayId) -> Result<(), ApiError> {
        self.displays.destroy(id.clone())
    }

    fn topology(&self) -> DisplayTopology {
        self.displays.topology().unwrap_or_default()
    }

    fn set_display_mode(&self, id: &DisplayId, mode: DisplayMode) -> Result<(), ApiError> {
        self.displays.set_mode(id.clone(), mode)
    }

    fn set_display_dpms(&self, id: &DisplayId, state: DpmsState) -> Result<(), ApiError> {
        self.displays.set_dpms(id.clone(), state)
    }

    fn set_topology(&self, topology: DisplayTopology) -> Result<(), ApiError> {
        self.displays.set_topology(topology)
    }

    fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.manager.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_auth::MachineClass;
    use ozma_protocol::{ClientId, ConsentRequirement, InputSpec, PointerMode, PrivacyPolicy};

    fn backend() -> SessionBackend {
        SessionBackend::new(
            NodeCapabilities::fake("node"),
            ConsentPolicy::for_machine(MachineClass::Server),
        )
    }

    fn spec() -> SessionSpec {
        SessionSpec {
            client_id: ClientId::new("client"),
            principal: "alice".into(),
            tracks: Vec::new(),
            audio: Default::default(),
            input: InputSpec {
                keyboard: true,
                pointer: PointerMode::Absolute,
                ..Default::default()
            },
            privacy: PrivacyPolicy {
                consent: ConsentRequirement::Never,
                ..Default::default()
            },
            transport: Default::default(),
            quality: None,
            ttl_seconds: 60,
        }
    }

    struct SetupCapture;

    impl ozma_capture::CaptureProvider for SetupCapture {
        fn kind(&self) -> ozma_protocol::CaptureKind {
            ozma_protocol::CaptureKind::X11
        }

        fn enumerate(&self) -> Result<Vec<ozma_protocol::CaptureCapability>, ApiError> {
            let mut source = NodeCapabilities::fake("fixture").capture.remove(0);
            source.kind = self.kind();
            source.id = "test-display".into();
            Ok(vec![source])
        }

        fn open(
            &self,
            _: &ozma_protocol::CaptureCapability,
        ) -> Result<Box<dyn ozma_media::CaptureSource>, ApiError> {
            Err(ApiError::internal("fixture only exercises admission"))
        }
    }

    #[test]
    fn setup_checks_exact_binding_capacity_consent_and_retries() {
        let mut capabilities = NodeCapabilities::fake("node");
        capabilities.encode[0].backend = EncoderBackend::Software;
        capabilities.budget.max_sessions = 1;
        let backend = SessionBackend::new(
            capabilities,
            ConsentPolicy::for_machine(MachineClass::Server),
        )
        .with_capture_registry(CaptureRegistry::new().with(SetupCapture));
        backend.configure_transport("quic://127.0.0.1:7443", "original");
        let binding = backend.observe_setup(now()).unwrap();
        let mut request = spec();
        request.privacy.consent = ConsentRequirement::Always;
        request.privacy.indicate = true;
        request.input.owner_only = true;
        request.transport = TransportPreference::Quic;
        request.tracks.push(ozma_protocol::TrackSpec {
            track_id: ozma_protocol::TrackId::new("video0"),
            kind: TrackKind::Capture,
            source_id: Some(binding.capture_id),
            display: None,
            format: None,
            mode: None,
            hdr: false,
        });
        let first_id = "1".repeat(32);
        let admission = SetupAdmission {
            expected_input_owner: None,
            plan: Plan {
                version: PLAN_VERSION.into(),
                request_id: first_id.clone(),
                plan_id: first_id,
                scope: SETUP_SCOPE.into(),
                valid_from: binding.observation.observed_at,
                expires_at: binding.observation.observed_at + chrono::TimeDelta::seconds(120),
                observation: binding.observation,
                requirements: ["picture", "input"]
                    .map(|id| Requirement {
                        id: id.into(),
                        capability: id.into(),
                    })
                    .to_vec(),
                required_grants: request.required_permissions(),
                alternatives: vec![Alternative {
                    id: "direct-native".into(),
                    target: binding.target,
                    route_id: binding.route_id,
                    interaction: binding.interaction,
                }],
            },
            alternative_id: "direct-native".into(),
        };
        let mut stale = admission.clone();
        stale.plan.valid_from -= chrono::TimeDelta::seconds(121);
        stale.plan.expires_at -= chrono::TimeDelta::seconds(121);
        stale.plan.observation.observed_at = stale.plan.valid_from;
        assert!(backend
            .create_setup_session(request.clone(), stale)
            .is_err());
        let mut wrong = request.clone();
        wrong.tracks[0].source_id = Some("other-display".into());
        assert!(backend
            .create_setup_session(wrong, admission.clone())
            .is_err());
        assert!(backend.list_sessions().is_empty());

        let pending = backend
            .create_setup_session(request.clone(), admission.clone())
            .unwrap();
        assert_eq!(pending.state, SessionState::PendingConsent);
        assert!(backend.session_offer(&pending).is_err());
        assert!(backend.start_session(&pending.id).is_err());
        let original_deadline = backend.manager().setup_media_deadline(&pending.id).unwrap();
        assert_eq!(
            backend
                .create_setup_session(request.clone(), admission.clone())
                .unwrap()
                .id,
            pending.id
        );
        assert_eq!(
            backend.manager().setup_media_deadline(&pending.id),
            Some(original_deadline),
            "admission retry must not renew a Setup media deadline"
        );
        let mut next = admission.clone();
        next.plan.plan_id = "2".repeat(32);
        next.plan.request_id = next.plan.plan_id.clone();
        assert!(backend
            .create_setup_session(request.clone(), next.clone())
            .is_err());
        let denied = backend.deny_consent(&pending.id, "local").unwrap();
        assert_eq!(denied.state, SessionState::Rejected);
        assert!(backend.setup_feedback(&denied).unwrap()["residuals"]
            .to_string()
            .contains("ConsentDenied"));
        assert_eq!(
            backend
                .create_setup_session(request.clone(), admission)
                .unwrap()
                .id,
            denied.id
        );
        assert!(backend.start_session(&denied.id).is_err());

        let pending = backend.create_setup_session(request, next).unwrap();
        backend.approve_consent(&pending.id, "local").unwrap();
        backend.configure_transport("quic://127.0.0.1:7444", "changed");
        assert!(backend.start_session(&pending.id).is_err());
        assert!(backend
            .get_session(&pending.id)
            .unwrap()
            .state
            .is_terminal());
    }

    #[test]
    fn create_start_stop_roundtrip() {
        let backend = backend();
        let mut request = spec();
        request.input = InputSpec::default();
        let session = backend.create_session(request).unwrap();
        let session = backend.start_session(&session.id).unwrap();
        assert_eq!(session.state, SessionState::Streaming);
        let stopped = backend
            .stop_session(&session.id, EndReason::AdminTerminated)
            .unwrap();
        assert_eq!(stopped.state, SessionState::Ended);
    }

    #[test]
    fn remote_control_forces_consent_even_when_spec_says_never() {
        let backend = backend();
        backend.configure_transport("quic://127.0.0.1:7443", "test-fingerprint");
        let request = spec();
        assert_eq!(request.privacy.consent, ConsentRequirement::Never);
        let session = backend.create_session(request).unwrap();
        assert_eq!(session.spec.privacy.consent, ConsentRequirement::Always);
        assert_eq!(session.state, SessionState::PendingConsent);
        let receipt = backend
            .permission_aperture(&session)
            .unwrap()
            .expect("session receipt");
        assert_eq!(
            receipt["requested"]["permissions"],
            serde_json::json!(["control", "view"])
        );
        assert_eq!(
            receipt["effective"]["permissions"],
            serde_json::json!(["control", "view"])
        );
        let offer = backend.session_offer(&session).unwrap();
        let claims = backend.verify_token(&offer.token).unwrap();
        assert!(claims.permissions.contains(Permission::Control));
    }

    #[test]
    fn view_only_request_grants_and_tokens_view_only_access() {
        let backend = backend();
        backend.configure_transport("quic://127.0.0.1:7443", "test-fingerprint");
        let mut request = spec();
        request.input = InputSpec::default();
        request.audio = Default::default();
        request.tracks = vec![ozma_protocol::TrackSpec {
            track_id: "screen0".into(),
            kind: ozma_protocol::TrackKind::Capture,
            source_id: None,
            display: None,
            format: None,
            mode: None,
            hdr: false,
        }];

        let expected: PermissionSet = [Permission::View].into_iter().collect();
        let session = backend.create_session(request).unwrap();
        assert_eq!(session.permissions, expected);
        let receipt = backend
            .permission_aperture(&session)
            .unwrap()
            .expect("session receipt");
        assert_eq!(
            receipt["requested"]["permissions"],
            serde_json::json!(["view"])
        );
        assert_eq!(
            receipt["effective"]["permissions"],
            serde_json::json!(["view"])
        );

        let offer = backend.session_offer(&session).unwrap();
        let claims = backend.verify_token(&offer.token).unwrap();
        assert_eq!(claims.permissions, expected);
        assert!(!claims.permissions.contains(Permission::Control));
    }

    #[test]
    fn session_tokens_are_bound_to_this_node_and_single_use() {
        let backend = backend();
        let now = now();
        let claims = TokenClaims::new(
            "session-1",
            "client-1",
            PermissionSet::empty(),
            now,
            now + 60,
        )
        .with_node_id("other-node");

        let wrong_node = backend.token_issuer.issue(&claims).unwrap();
        assert_eq!(
            backend.verify_token(&wrong_node).unwrap_err().code,
            ozma_protocol::codes::TOKEN_INVALID
        );

        // The rejected token must not have consumed its nonce in the replay
        // cache; the correctly bound token verifies once and only once.
        let claims = claims.with_node_id(backend.capabilities().node_id.clone());
        let token = backend.token_issuer.issue(&claims).unwrap();
        let decoded = backend.verify_token(&token).unwrap();
        assert!(decoded
            .ensure_session_binding(&SessionId::new("session-1"), &ClientId::new("client-1"))
            .is_ok());
        assert!(decoded
            .ensure_session_binding(&SessionId::new("other-session"), &ClientId::new("client-1"))
            .is_err());
        assert!(decoded
            .ensure_session_binding(&SessionId::new("session-1"), &ClientId::new("other-client"))
            .is_err());
        assert_eq!(
            backend.verify_token(&token).unwrap_err().code,
            ozma_protocol::codes::TOKEN_INVALID
        );
    }

    #[test]
    fn quality_preference_is_capped_and_reported_separately_from_permissions() {
        let backend = backend();
        let mut request = spec();
        request.quality = Some(ozma_protocol::QualityPreference {
            max_fps: 15,
            max_bitrate_kbps: 1_000,
        });

        let session = backend.create_session(request).unwrap();
        let quality = backend
            .quality_receipt(&session)
            .unwrap()
            .expect("quality receipt");

        assert_eq!(backend.effective_max_fps(&session.spec), 15);
        assert_eq!(quality["requested"]["max_fps"], 15);
        assert_eq!(quality["effective"]["max_fps"], 15);
        assert!(quality["limiting"].as_array().unwrap().is_empty());
        assert!(backend.permission_aperture(&session).unwrap().is_some());
    }

    #[test]
    fn quality_receipt_explains_an_encoder_frame_rate_limit() {
        let backend = backend().with_encoder_registry(EncoderRegistry::from_capabilities([
            ozma_protocol::EncodeCapability {
                codec: ozma_protocol::Codec::H264,
                backend: EncoderBackend::Software,
                hardware: false,
                max_width: 1920,
                max_height: 1080,
                max_fps: 24,
                hdr: false,
                profiles: vec!["baseline".to_owned()],
            },
        ]));
        let mut request = spec();
        request.quality = Some(ozma_protocol::QualityPreference {
            max_fps: 30,
            max_bitrate_kbps: 2_000,
        });

        let session = backend.create_session(request).unwrap();
        let quality = backend
            .quality_receipt(&session)
            .unwrap()
            .expect("quality receipt");

        assert_eq!(quality["requested"]["max_fps"], 30);
        assert_eq!(quality["effective"]["max_fps"], 24);
        assert_eq!(quality["limiting"][0]["source"], "encoder-capability");
        assert_eq!(quality["limiting"][0]["max_fps"], 24);
        assert_eq!(backend.effective_max_fps(&session.spec), 24);
    }

    #[test]
    fn bitrate_limit_is_applied_to_encoder_and_reported_in_quality_receipt() {
        let mut capabilities = NodeCapabilities::fake("node");
        capabilities.budget.max_bitrate_kbps = 1_000;
        let backend = SessionBackend::new(
            capabilities,
            ConsentPolicy::for_machine(MachineClass::Server),
        );
        let mut request = spec();
        request.quality = Some(ozma_protocol::QualityPreference {
            max_fps: 30,
            max_bitrate_kbps: 4_000,
        });
        let session = backend.create_session(request).unwrap();
        let quality = backend
            .quality_receipt(&session)
            .unwrap()
            .expect("quality receipt");
        let (effective_bitrate, _) = backend.effective_max_bitrate_kbps(&session.spec);
        let encoder = backend
            .build_encoder(
                ozma_media::FrameFormat::rgb24(320, 240),
                30,
                effective_bitrate,
            )
            .unwrap();
        let applied = ozma_media::Encoder::output_format(&encoder);

        assert_eq!(effective_bitrate, 1_000);
        assert_eq!(applied.bitrate_kbps, 1_000);
        assert_eq!(quality["requested"]["max_bitrate_kbps"], 4_000);
        assert_eq!(quality["effective"]["max_bitrate_kbps"], 1_000);
        assert_eq!(quality["limiting"][0]["source"], "node-resource-budget");
        assert_eq!(quality["limiting"][0]["max_bitrate_kbps"], 1_000);

        let fallback = SessionBackend::fake_fallback_encoder(
            ozma_media::FrameFormat::rgb24(320, 240),
            effective_bitrate,
        );
        assert_eq!(
            ozma_media::Encoder::output_format(&fallback).bitrate_kbps,
            1_000
        );
    }

    #[test]
    fn bitrate_above_product_limit_is_rejected() {
        let backend = backend();
        let mut request = spec();
        request.quality = Some(ozma_protocol::QualityPreference {
            max_fps: 30,
            max_bitrate_kbps: 8_000,
        });

        let error = backend.create_session(request).unwrap_err();

        assert_eq!(error.code, ozma_protocol::error::codes::INVALID_REQUEST);
        assert!(backend.list_sessions().is_empty());
    }

    #[test]
    fn older_quality_preferences_default_to_2000_kbps() {
        let preference: ozma_protocol::QualityPreference =
            serde_json::from_str(r#"{"max_fps":24}"#).unwrap();
        assert_eq!(preference.max_bitrate_kbps, 2_000);
    }

    #[test]
    fn invalid_quality_preference_is_rejected_before_session_creation() {
        let backend = backend();
        let mut request = spec();
        request.quality = Some(ozma_protocol::QualityPreference {
            max_fps: 0,
            max_bitrate_kbps: 2_000,
        });

        let error = backend.create_session(request).unwrap_err();

        assert_eq!(error.code, ozma_protocol::error::codes::INVALID_REQUEST);
        assert!(backend.list_sessions().is_empty());
    }

    #[test]
    fn diagnostics_are_structured() {
        let report = backend().diagnostics();
        assert!(report.ok);
        assert!(report.checks.iter().any(|check| check.id == "encoder"));
    }

    #[test]
    fn consent_blocks_start_until_approved() {
        let backend = SessionBackend::new(
            NodeCapabilities::fake("node"),
            ConsentPolicy::new(MachineClass::Workstation, true),
        );
        let mut spec = spec();
        spec.privacy.consent = ConsentRequirement::Workstation;
        let session = backend.create_session(spec).unwrap();
        assert_eq!(session.state, SessionState::PendingConsent);

        let error = backend.start_session(&session.id).unwrap_err();
        assert_eq!(error.code, ozma_protocol::error::codes::SESSION_NOT_READY);

        let session = backend.approve_consent(&session.id, "local").unwrap();
        assert_eq!(session.state, SessionState::Preparing);
        let session = backend.start_session(&session.id).unwrap();
        assert_eq!(session.state, SessionState::Streaming);
    }

    #[test]
    fn session_offer_advertises_host_candidates_without_turn() {
        let backend = backend();
        backend.configure_transport("quic://127.0.0.1:7443", "test-fingerprint");
        let session = backend.create_session(spec()).unwrap();
        let offer = backend.session_offer(&session).unwrap();
        let candidates = &offer.transports[0].candidates;
        assert!(
            !candidates.is_empty(),
            "host candidates are always available"
        );
        assert!(candidates.iter().all(|candidate| {
            candidate.kind == ozma_protocol::TransportCandidateKind::Host
                && candidate.endpoint.ends_with(":7443")
                && candidate.certificate_fingerprint.as_deref() == Some("test-fingerprint")
        }));
        assert_eq!(offer.candidates.len(), candidates.len());
    }
}
