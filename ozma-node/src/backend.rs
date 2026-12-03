// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Adapter from the real session manager to the API backend contract.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ozma_aperture::{evaluate_with_policy_version, Aperture, Dimension, Frame, Provenance, Value};
use ozma_api::state::{CaptureReport, ClientCaptureSink};
use ozma_api::NodeBackend;
use ozma_auth::{ConsentPolicy, TokenClaims, TokenIssuer, TokenVerifier};
use ozma_capture::CaptureRegistry;
use ozma_display::{FakeVirtualDisplayProvider, VirtualDisplayProvider};
use ozma_encode::{EncoderRegistry, SelectedEncoder};
use ozma_input::{FakeInputSink, InputSink, SharedSink};
use ozma_protocol::scene::SceneCommit;
use ozma_protocol::{
    transport::TransportInfo, ApiError, CheckStatus, ConsentRequirement, DiagnosticCheck,
    DiagnosticReport, DisplayId, DisplayMode, DisplayTopology, DpmsState, EncoderBackend,
    EndReason, NodeCapabilities, Permission, PermissionSet, RuntimeMetrics, Session, SessionEvent,
    SessionId, SessionOffer, SessionSpec, SessionState, TransportMode, VirtualDisplaySpec,
};
use ozma_session::SessionManager;
use ozma_transport::candidate::{CandidateConfig, CandidateGatherer, CandidateSet, RelayPolicy};
use ozma_transport::offer::{SessionOfferBuilder, TransportDescriptorBuilder};
use ozma_transport::ChannelMap;
use rand::RngCore;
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

/// The node's production backend: the session manager plus display state and
/// capability/diagnostic reporting.
pub struct SessionBackend {
    manager: SessionManager,
    candidate_config: CandidateConfig,
    candidate_cache: Mutex<Option<CachedCandidates>>,
    capabilities: NodeCapabilities,
    displays: FakeVirtualDisplayProvider,
    captures: CaptureRegistry,
    encoders: EncoderRegistry,
    token_issuer: TokenIssuer,
    token_verifier: TokenVerifier,
    transport: Mutex<Option<TransportOffer>>,
    webtransport: Mutex<Option<TransportOffer>>,
    input: SharedSink,
    scene_producer: Option<Arc<dyn SceneProducer>>,
    client_captures: Mutex<HashMap<SessionId, ClientCaptureHub>>,
}

impl SessionBackend {
    pub fn new(capabilities: NodeCapabilities, consent_policy: ConsentPolicy) -> Self {
        let mut secret = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut secret);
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
            candidate_config,
            candidate_cache: Mutex::new(None),
            capabilities,
            displays,
            captures: CaptureRegistry::system_with_pipewire(),
            encoders: EncoderRegistry::with_software_h264(),
            token_issuer: TokenIssuer::new(secret),
            token_verifier: TokenVerifier::new(secret),
            transport: Mutex::new(None),
            webtransport: Mutex::new(None),
            input: Arc::new(FakeInputSink::default()),
            scene_producer: None,
            client_captures: Mutex::new(HashMap::new()),
        }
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
        self.captures = captures;
        self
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

    /// Verify a controller-issued session token.
    pub fn verify_token(&self, token: &str) -> Result<TokenClaims, ApiError> {
        self.token_verifier.verify(token, now())
    }

    /// Expire idle sessions and consent requests. The supervisor should call
    /// this periodically.
    pub fn expire(&self) -> usize {
        self.manager.expire(now())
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
        let quic_backend = ozma_transport::quic::backend_status();
        match quic_backend.selected {
            Some(kind) => checks.push(DiagnosticCheck::ok(
                "quic-backend",
                format!("QUIC backend: {} ({})", kind.as_str(), quic_backend.detail),
            )),
            None => checks.push(
                DiagnosticCheck::fail("quic-backend", quic_backend.detail.clone())
                    .with_remediation(
                    "Set OZMA_QUIC_BACKEND=userspace, or install/enable kernel QUIC on Ozma OS.",
                ),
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
        let evaluation =
            evaluate_with_policy_version(&physiology, &[], &request, "session-video-quality-v1")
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
            session.permissions.clone(),
            ttl,
            now(),
        )?;

        let now_ms = now_ms();
        let relay_candidate = transport
            .relay
            .clone()
            .filter(|candidate| candidate.expires_at == 0 || candidate.expires_at > now_ms);
        let mut candidates = self.session_candidates(
            &transport.endpoint,
            ttl,
            Some(transport.certificate_fingerprint.as_str()),
        );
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
        if let Some(webtransport) = self.webtransport.lock().expect("webtransport lock").clone() {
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
