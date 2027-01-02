// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Target-issued federation grants through scoped admission and native QUIC.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use axum::Router;
use base64::Engine;
use ozma_api::NodeBackend;
use ozma_auth::offline_grant::{FederationBinding, OfflineGrantScope, OfflineGrantStore};
use ozma_auth::{ConsentPolicy, MachineClass};
use ozma_capture::{CaptureProvider, CaptureRegistry, FakeCaptureProvider};
use ozma_client_core::VideoAssembler;
use ozma_decode::{DecodeMeta, H264Decoder, VideoDecoder};
use ozma_media::{CaptureSource, Frame, FrameFormat, MediaError};
use ozma_node::{backend::SessionBackend, offline_admission, transport};
use ozma_protocol::scene::{DisplayCapabilities, DisplayProfile};
use ozma_protocol::{
    codes, ApiError, CaptureCapability, CaptureKind, ClientId, ControlMessage, NodeCapabilities,
    NodeId, Permission, PermissionSet, Session, SessionOffer, SessionSpec, SessionState, TrackId,
    TrackKind, TrackSpec, WireFormat, CURRENT_PROTOCOL_VERSION,
};
use ozma_transport::{ChannelId, ChannelMap, QuicClient, SessionTransport, TransportEvent};
use serde::Deserialize;
use tower::ServiceExt;

const SESSIONS: &str = "/api/v1/sessions";
const REVOKE_PAIR: &str = "/api/v1/required-pair/revoke";
const PEER: Ipv4Addr = Ipv4Addr::LOCALHOST;
const OTHER: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);

struct IsolatedCapture {
    fake: FakeCaptureProvider,
    paired: bool,
    replaced: Arc<AtomicBool>,
}

struct SolidCapture {
    replaced: Arc<AtomicBool>,
    id: String,
    level: u8,
    sequence: u64,
}

#[async_trait::async_trait]
impl CaptureSource for SolidCapture {
    fn id(&self) -> &str {
        &self.id
    }

    fn format(&self) -> FrameFormat {
        FrameFormat::rgb24(320, 480)
    }

    async fn next_frame(&mut self) -> Result<Frame, MediaError> {
        tokio::time::sleep(Duration::from_millis(33)).await;
        if self.id == "fake1" && self.replaced.load(Ordering::SeqCst) {
            return Err(MediaError::EndOfStream);
        }
        self.sequence += 1;
        Frame::with_data(
            self.format(),
            self.sequence * 33_333,
            self.sequence,
            true,
            vec![self.level; 320 * 480 * 3],
        )
    }
}

impl CaptureProvider for IsolatedCapture {
    fn kind(&self) -> CaptureKind {
        self.fake.kind()
    }

    fn enumerate(&self) -> Result<Vec<CaptureCapability>, ApiError> {
        let mut sources = self.fake.enumerate()?;
        if self.paired {
            let mut camera = sources[0].clone();
            camera.id = "fake1".into();
            camera.name = "Fake camera".into();
            sources.push(camera);
        }
        Ok(sources)
    }

    fn open(&self, _: &CaptureCapability) -> Result<Box<dyn CaptureSource>, ApiError> {
        Err(ApiError::new(codes::FORBIDDEN, "requires isolated open"))
    }

    fn isolated_incarnation(&self, source_id: &str) -> Option<String> {
        if self.paired && source_id == "fake0" {
            return Some("original".into());
        }
        let current = if self.replaced.load(Ordering::SeqCst) {
            "replacement"
        } else if self.paired {
            "camera-original"
        } else {
            "original"
        };
        (source_id == if self.paired { "fake1" } else { "fake0" }).then(|| current.to_owned())
    }

    fn open_isolated(
        &self,
        source_id: &str,
        incarnation: &str,
    ) -> Result<Box<dyn CaptureSource>, ApiError> {
        if self.isolated_incarnation(source_id).as_deref() != Some(incarnation) {
            return Err(ApiError::new(codes::FORBIDDEN, "source replaced"));
        }
        if self.paired {
            return Ok(Box::new(SolidCapture {
                replaced: self.replaced.clone(),
                id: source_id.into(),
                level: if source_id == "fake0" { 32 } else { 224 },
                sequence: 0,
            }));
        }
        self.fake.open(&self.fake.enumerate()?[0])
    }
}

fn view() -> SessionSpec {
    SessionSpec {
        client_id: ClientId::new("viewer"),
        principal: "caller".into(),
        tracks: vec![TrackSpec {
            track_id: TrackId::new("video0"),
            kind: TrackKind::Capture,
            source_id: Some("fake0".into()),
            display: None,
            format: None,
            mode: None,
            hdr: false,
        }],
        audio: Default::default(),
        input: Default::default(),
        privacy: Default::default(),
        transport: Default::default(),
        quality: None,
        ttl_seconds: 3600,
    }
}

fn paired_view() -> SessionSpec {
    let mut spec = view();
    spec.tracks[0].track_id = TrackId::new("window");
    spec.tracks.push(TrackSpec {
        track_id: TrackId::new("camera"),
        source_id: Some("fake1".into()),
        ..spec.tracks[0].clone()
    });
    spec
}

#[derive(Deserialize)]
struct Admission {
    session: Session,
    offer: Option<SessionOffer>,
    transport: Option<ozma_protocol::transport::TransportInfo>,
}

async fn admission(response: Response, status: StatusCode) -> Admission {
    let actual = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert_eq!(actual, status, "unexpected admission status");
    serde_json::from_slice(&bytes).unwrap()
}

struct Target {
    _dir: tempfile::TempDir,
    backend: Arc<SessionBackend>,
    scoped: Router,
    local: Router,
    credential: String,
    partner: Option<String>,
    replaced: Arc<AtomicBool>,
    expires_at: u64,
    address: SocketAddr,
    pin: Vec<u8>,
}

impl Target {
    fn new(bound_target: &str) -> Self {
        Self::provision(bound_target, false)
    }

    fn paired() -> Self {
        Self::provision("target", true)
    }

    fn provision(bound_target: &str, paired: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut grants = OfflineGrantStore::open(dir.path().join("grants.json")).unwrap();
        let now = UNIX_EPOCH.elapsed().unwrap().as_secs();
        let expires_at = now + 60;
        let member = |source: &str, incarnation: &str| {
            (
                OfflineGrantScope {
                    peer: NodeId::new("peer"),
                    clients: [ClientId::new("viewer")].into(),
                    sources: [source.to_owned()].into(),
                    permissions: PermissionSet::from_iter([Permission::View]),
                    expires_at,
                },
                FederationBinding {
                    target: NodeId::new(bound_target),
                    incarnation: incarnation.into(),
                    generation: 1,
                },
            )
        };
        let (scope, binding) = member("fake0", "original");
        let single = (!paired).then(|| {
            grants
                .issue_federated("share", scope.clone(), binding, now)
                .unwrap()
        });
        let runtime = transport::QuicRuntime::bind_on((PEER, 0).into()).unwrap();
        let address = runtime.local_addr();
        let pin = runtime.certificate_der().to_vec();
        let replaced = Arc::new(AtomicBool::new(false));
        let provider = IsolatedCapture {
            fake: FakeCaptureProvider::new()
                .with_format(FrameFormat::rgb24(if paired { 320 } else { 640 }, 480)),
            paired,
            replaced: replaced.clone(),
        };
        let mut capabilities = NodeCapabilities::fake("target");
        if paired {
            capabilities.budget.max_tracks = 2;
            capabilities.capture = provider.enumerate().unwrap();
        }
        let mut backend = SessionBackend::new(
            capabilities,
            ConsentPolicy::for_machine(MachineClass::Server),
        )
        .with_isolated_registry(CaptureRegistry::new().with(provider))
        .with_offline_grants(grants, &runtime);
        let (secret, partner) = if let Some(single) = single {
            (single, None)
        } else {
            let (mut camera, _) = member("fake1", "camera-original");
            camera.expires_at -= 15;
            let [first, second] = backend
                .provision_required_pair([("share", scope, 1), ("camera", camera, 1)])
                .unwrap();
            (first, Some(format!("camera.{second}")))
        };
        let backend = Arc::new(backend);
        backend.configure_transport(runtime.endpoint(), runtime.fingerprint());
        tokio::spawn(transport::run_offline(runtime, backend.clone()));
        let scoped = offline_admission::router(
            backend.clone(),
            [
                (PEER.into(), NodeId::new("peer")),
                (OTHER.into(), NodeId::new("other")),
            ]
            .into(),
        );
        let local = ozma_api::router_with_token(backend.clone(), Some("admin".into()))
            .merge(offline_admission::revoke_router(backend.clone()));
        Self {
            _dir: dir,
            backend,
            scoped,
            local,
            credential: format!("share.{secret}"),
            partner,
            replaced,
            expires_at: if paired { expires_at - 15 } else { expires_at },
            address,
            pin,
        }
    }

    async fn post(&self, ip: Ipv4Addr, path: &str, spec: Option<&SessionSpec>) -> Response {
        self.request(ip, path, spec, self.partner.as_deref()).await
    }

    async fn request(
        &self,
        ip: Ipv4Addr,
        path: &str,
        spec: Option<&SessionSpec>,
        partner: Option<&str>,
    ) -> Response {
        let body = spec
            .map(|s| Body::from(serde_json::to_vec(s).unwrap()))
            .unwrap_or_default();
        let mut request = Request::post(path)
            .extension(ConnectInfo(SocketAddr::from((ip, 1234))))
            .header("authorization", format!("Bearer {}", self.credential))
            .header("content-type", "application/json");
        if let Some(value) = partner {
            request = request.header("x-ozma-required-grant", value);
        }
        let request = request.body(body).unwrap();
        self.scoped.clone().oneshot(request).await.unwrap()
    }

    async fn local_post(&self, path: &str) -> StatusCode {
        let request = Request::post(path)
            .extension(ConnectInfo(SocketAddr::from((PEER, 1234))))
            .header("host", "127.0.0.1")
            .header("origin", "http://127.0.0.1")
            .body(Body::empty())
            .unwrap();
        self.local.clone().oneshot(request).await.unwrap().status()
    }

    async fn retire(&self) {
        let response = self.post(PEER, REVOKE_PAIR, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::json!({
                "state":"revoked", "target":"target", "grants":["share","camera"], "sessions_terminal":true
            })
        );
    }

    async fn pending(&self) -> Session {
        let spec = if self.partner.is_some() {
            paired_view()
        } else {
            view()
        };
        let created = admission(
            self.post(PEER, SESSIONS, Some(&spec)).await,
            StatusCode::CREATED,
        )
        .await;
        assert_eq!(created.session.state, SessionState::PendingConsent);
        assert_eq!(created.session.spec.tracks, spec.tracks);
        assert_eq!(
            created.session.permissions,
            PermissionSet::from_iter([Permission::View])
        );
        assert!(created.offer.is_none() && created.transport.is_none());
        assert!(created.session.spec.ttl_seconds > 0);
        assert!(created.session.created_at + created.session.spec.ttl_seconds <= self.expires_at);
        created.session
    }
}

#[tokio::test]
async fn retirement_authenticates_retries_and_stops_only_matching_sessions() {
    let target = Target::paired();
    let id = target.pending().await.id;
    let unrelated = target.backend.create_session(view()).unwrap();
    assert!(!unrelated.state.is_terminal());
    assert!(!target.local_post(REVOKE_PAIR).await.is_success());
    for attempt in 0..2 {
        for ip in [OTHER, Ipv4Addr::new(127, 0, 0, 3)] {
            assert_eq!(
                target.post(ip, REVOKE_PAIR, None).await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
        for partner in [None, Some("camera.bad"), Some(target.credential.as_str())] {
            assert!(target
                .request(PEER, REVOKE_PAIR, None, partner)
                .await
                .status()
                .is_client_error());
        }
        assert!(target
            .post(PEER, REVOKE_PAIR, Some(&paired_view()))
            .await
            .status()
            .is_client_error());
        assert_eq!(
            target.backend.get_session(&id).unwrap().state.is_terminal(),
            attempt == 1
        );
        target.retire().await;
        assert!(target.backend.get_session(&id).unwrap().state.is_terminal());
        assert_eq!(
            target.backend.get_session(&unrelated.id).unwrap().state,
            unrelated.state
        );
        assert_eq!(
            target
                .post(PEER, SESSIONS, Some(&paired_view()))
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }
}

#[tokio::test]
async fn retirement_withholds_receipt_on_storage_failure_even_on_retry() {
    let target = Target::paired();
    let id = target.pending().await.id;
    let path = target._dir.path().join("grants.json");
    for _ in 0..2 {
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(target
            .post(PEER, REVOKE_PAIR, None)
            .await
            .status()
            .is_server_error());
        assert!(target.backend.get_session(&id).unwrap().state.is_terminal());
        std::fs::remove_dir(&path).unwrap();
        target.retire().await;
    }
}

#[tokio::test]
async fn grant_is_bound_to_target_peer_client_source_and_view() {
    let wrong = Target::new("different-target");
    assert_eq!(
        wrong.post(PEER, SESSIONS, Some(&view())).await.status(),
        StatusCode::FORBIDDEN
    );
    let target = Target::new("target");
    assert_eq!(
        target.post(OTHER, SESSIONS, Some(&view())).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let mut control = view();
    control.input.keyboard = true;
    let mut client = view();
    client.client_id = ClientId::new("different-viewer");
    let mut source = view();
    source.tracks[0].source_id = Some("different-source".into());
    let mut audio = view();
    audio.audio.enabled = true;
    for spec in [control, client, source, audio] {
        assert_eq!(
            target.post(PEER, SESSIONS, Some(&spec)).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    target.pending().await;
    assert_eq!(
        target.post(PEER, SESSIONS, Some(&view())).await.status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn paired_admission_requires_both_grants_and_exact_ordered_view_scope() {
    let target = Target::paired();
    let mut reversed = paired_view();
    reversed.tracks.reverse();
    let mut duplicate = paired_view();
    duplicate.tracks[1].source_id = Some("fake0".into());
    let mut input = paired_view();
    input.input.keyboard = true;
    let mut audio = paired_view();
    audio.audio.enabled = true;
    let mut wrong_client = paired_view();
    wrong_client.client_id = ClientId::new("other-viewer");
    for spec in [view(), reversed, duplicate, input, audio, wrong_client] {
        assert_eq!(
            target.post(PEER, SESSIONS, Some(&spec)).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    for spec in [view(), paired_view()] {
        let response = target.request(PEER, SESSIONS, Some(&spec), None).await;
        assert!(matches!(
            response.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ));
    }
    let id = target.pending().await.id;
    let path = format!("{SESSIONS}/{id}");
    for request in [
        Request::get(&path),
        Request::post(format!("{path}/start")),
        Request::post(format!("{path}/resume")),
        Request::post(format!("{path}/stop")),
    ] {
        let request = request
            .extension(ConnectInfo(SocketAddr::from((PEER, 1234))))
            .header("authorization", format!("Bearer {}", target.credential))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"client_id":"viewer"}"#))
            .unwrap();
        let response = target.scoped.clone().oneshot(request).await.unwrap();
        assert!(matches!(
            response.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ));
    }
    assert_eq!(
        target.backend.get_session(&id).unwrap().state,
        SessionState::PendingConsent
    );
}

#[tokio::test]
async fn replacement_before_consent_invalidates_the_original_request() {
    check_replacement(Target::new("target"), view()).await;
}

#[tokio::test]
async fn second_incarnation_change_before_consent_invalidates_the_pair() {
    check_replacement(Target::paired(), paired_view()).await;
}

async fn check_replacement(target: Target, spec: SessionSpec) {
    let id = target.pending().await.id;
    target.replaced.store(true, Ordering::SeqCst);
    let approve = format!("/api/v1/local/consent/{id}/approve");
    // Local review may record the decision before admission rechecks the source.
    let decision = target.local_post(&approve).await;
    assert!(decision == StatusCode::OK || decision.is_client_error());
    assert!(target
        .post(PEER, &format!("{SESSIONS}/{id}/start"), None)
        .await
        .status()
        .is_client_error());
    assert!(target.backend.get_session(&id).unwrap().state.is_terminal());
    assert_eq!(
        target.post(PEER, SESSIONS, Some(&spec)).await.status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn local_consent_gates_native_video_and_revocation_ends_session() {
    check_native_video(Target::new("target"), view(), "share").await;
}

#[tokio::test]
async fn paired_native_video_requires_consent_and_revoking_camera_closes_the_composite() {
    check_native_video(Target::paired(), paired_view(), "camera").await;
}

#[tokio::test]
async fn camera_loss_after_decode_ends_both_tiles_without_controller_stop() {
    check_native_video(Target::paired(), paired_view(), "").await;
}

#[tokio::test]
async fn peer_retirement_closes_native_pair_stream() {
    check_native_video(Target::paired(), paired_view(), REVOKE_PAIR).await;
}

async fn check_native_video(target: Target, spec: SessionSpec, revoke_id: &str) {
    tokio::time::timeout(Duration::from_secs(15), async {
        let id = target.pending().await.id;
        let start = format!("{SESSIONS}/{id}/start");
        let approve = format!("/api/v1/local/consent/{id}/approve");
        assert_eq!(
            target.post(PEER, &start, None).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            target.post(PEER, &approve, None).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(target.local_post(&approve).await, StatusCode::OK);
        let started = admission(target.post(PEER, &start, None).await, StatusCode::OK).await;
        assert_eq!(started.session.id, id);
        let offer = started.offer.unwrap();
        assert!(offer.expires_at <= target.expires_at * 1000);
        let info = started.transport.unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(info.certificate_der_base64)
                .unwrap(),
            target.pin
        );
        assert_eq!(
            offer.transports[0].endpoint.as_deref(),
            Some(info.endpoint.as_str())
        );
        let mut client = QuicClient::connect(
            target.address,
            "localhost",
            target.pin.clone(),
            ChannelMap::default_session(),
        )
        .await
        .unwrap();
        send(
            &client,
            ControlMessage::Hello {
                session_id: id.clone(),
                token: offer.token,
                wire_formats: vec![WireFormat::Json],
                protocol: Some(CURRENT_PROTOCOL_VERSION),
                display: Some(DisplayCapabilities::default()),
            },
        )
        .await;
        receive_picture(&mut client, &id, target.partner.is_some()).await;
        if revoke_id.is_empty() {
            target.replaced.store(true, Ordering::SeqCst);
        } else if revoke_id == REVOKE_PAIR {
            target.retire().await;
            assert!(target.backend.get_session(&id).unwrap().state.is_terminal());
            target.retire().await;
        } else {
            assert_eq!(
                target
                    .local_post(&format!("/api/v1/local/offline-grants/{revoke_id}/revoke"))
                    .await,
                StatusCode::NO_CONTENT
            );
        }
        tokio::time::timeout(Duration::from_secs(3), async {
            while !matches!(client.recv().await, TransportEvent::Closed { .. }) {}
        })
        .await
        .expect("group loss did not close the peer stream");
        let ended = target.backend.get_session(&id).unwrap();
        assert!(ended.state.is_terminal());
        if revoke_id.is_empty() {
            assert_eq!(
                ended.end_reason,
                Some(ozma_protocol::EndReason::CaptureLost)
            );
        }
        assert_eq!(
            target.post(PEER, SESSIONS, Some(&spec)).await.status(),
            StatusCode::FORBIDDEN
        );
    })
    .await
    .expect("federated video session timed out");
}

async fn send(client: &dyn SessionTransport, message: ControlMessage) {
    client
        .send(
            ChannelId::CONTROL,
            serde_json::to_vec(&message).unwrap().into(),
        )
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires Python controller dependencies"]
async fn setup_controller_pair_to_native_quic() {
    for (command, reply) in [("stop", "stopped"), ("revoke", "revoked")] {
        check_controller_pair(command, reply).await;
    }
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires Xvfb, Python controller and OZMA_FEDERATION_VIEWER_BIN with window support"]
async fn two_inboxes_to_native_viewers() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(45), async {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut targets = Vec::new();
        for name in ["alice", "carol"] {
            let target = Target::paired();
            let listener = tokio::net::TcpListener::bind((PEER, 0)).await.unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let router = target.scoped.clone();
            tokio::spawn(async move {
                axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>())
                    .await.unwrap();
            });
            let path = dir.path().join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            let file = path.join("offer");
            std::fs::write(&file, serde_json::to_vec(&serde_json::json!({
                "origin":origin,"target":"target","recipient":"bob","client":"viewer",
                "window":"fake0","camera":"fake1","credentials":[target.credential,target.partner],
                "expires_at":target.expires_at,
            })).unwrap()).unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
            targets.push(target);
        }
        let mut controller = tokio::process::Command::new("python3")
            .arg("tests/support/two_inboxes.py").arg(dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let mut lines = BufReader::new(controller.stdout.take().unwrap()).lines();
        let mut input = controller.stdin.take().unwrap();
        let mut ids = Vec::new();
        for target in &targets {
            let id = ozma_protocol::SessionId::new(lines.next_line().await.unwrap().unwrap());
            assert_eq!(target.backend.get_session(&id).unwrap().state, SessionState::PendingConsent);
            assert_eq!(target.local_post(&format!("/api/v1/local/consent/{id}/approve")).await, StatusCode::OK);
            ids.push(id);
        }
        input.write_all(b"approved\n").await.unwrap();
        for _ in &targets {
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("decoded"));
        }
        for (i, target) in targets.iter().enumerate() {
            assert!(!target.backend.get_session(&ids[i]).unwrap().state.is_terminal());
            input.write_all(b"stop\n").await.unwrap();
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("stopped"));
            assert!(target.backend.get_session(&ids[i]).unwrap().state.is_terminal());
        }
        assert!(controller.wait().await.unwrap().success());
    }).await.expect("two-inbox test timed out");
}

#[cfg(unix)]
async fn check_controller_pair(command: &str, reply: &str) {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    #[derive(Deserialize)]
    struct Handoff {
        offer: SessionOffer,
        transport: ozma_protocol::transport::TransportInfo,
    }
    tokio::time::timeout(Duration::from_secs(45), async {
        let target = Target::paired();
        let listener = tokio::net::TcpListener::bind((PEER, 0)).await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let router = target.scoped.clone();
        tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let offer_path = dir.path().join("pair.json");
        let handoff = dir.path().join("handoff.json");
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&offer_path)
            .unwrap();
        serde_json::to_writer(file,&serde_json::json!({
            "origin":origin,"target":"target","recipient":"bob","client":"viewer","window":"fake0","camera":"fake1",
            "credentials":[target.credential,target.partner],"expires_at":target.expires_at,
        })).unwrap();
        let mut controller = tokio::process::Command::new("python3")
            .arg("tests/support/pair_controller.py")
            .arg(&offer_path)
            .arg(&handoff)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(controller.stdout.take().unwrap()).lines();
        let mut input = controller.stdin.take().unwrap();
        let pending = lines
            .next_line()
            .await
            .unwrap()
            .expect("controller did not request access");
        let status: serde_json::Value = serde_json::from_str(&pending).unwrap();
        let id = ozma_protocol::SessionId::new(status["session_id"].as_str().unwrap());
        assert_eq!(
            target.backend.get_session(&id).unwrap().state,
            SessionState::PendingConsent
        );
        assert!(!handoff.exists());
        assert_eq!(
            target
                .local_post(&format!("/api/v1/local/consent/{id}/approve"))
                .await,
            StatusCode::OK
        );
        input.write_all(b"approved\n").await.unwrap();
        assert!(lines.next_line().await.unwrap().as_deref() == Some("started"));
        let data: Handoff =
            serde_json::from_reader(std::fs::File::open(&handoff).unwrap()).unwrap();
        assert_eq!(data.offer.session_id, id);
        let pin = base64::engine::general_purpose::STANDARD
            .decode(data.transport.certificate_der_base64)
            .unwrap();
        assert_eq!(pin, target.pin);
        let setup_launch = std::env::var_os("OZMA_TEST_SETUP_LAUNCH").is_some();
        if setup_launch {
            input.write_all(b"launch\n").await.unwrap();
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("decoded"));
        }
        let finish = async {
            input.write_all(format!("{command}\n").as_bytes()).await.unwrap();
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some(reply));
            assert!(controller.wait().await.unwrap().success());
            assert!(!handoff.exists());
            assert!(target.backend.get_session(&id).unwrap().state.is_terminal());
            if command == "revoke" {
                assert_eq!(target.post(PEER, SESSIONS, Some(&paired_view())).await.status(), StatusCode::FORBIDDEN);
            } else {
                target.pending().await;
            }
        };
        if setup_launch {
            finish.await;
            return;
        }
        if let Some(binary) = std::env::var_os("OZMA_TEST_PAIR_WINDOW_BIN") {
            let mut viewer = tokio::process::Command::new(binary)
                .arg("--handoff")
                .arg(&handoff)
                .arg("--window")
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut output = BufReader::new(viewer.stdout.take().unwrap()).lines();
            assert_eq!(
                output.next_line().await.unwrap().as_deref(),
                Some("Decoded view-only video: 640x480")
            );
            finish.await;
            assert!(viewer.wait().await.unwrap().success());
            return;
        }
        let mut client = QuicClient::connect(
            target.address,
            "localhost",
            pin,
            ChannelMap::default_session(),
        )
        .await
        .unwrap();
        send(
            &client,
            ControlMessage::Hello {
                session_id: id.clone(),
                token: data.offer.token,
                wire_formats: vec![WireFormat::Json],
                protocol: Some(CURRENT_PROTOCOL_VERSION),
                display: Some(DisplayCapabilities::default()),
            },
        )
        .await;
        receive_picture(&mut client, &id, true).await;
        finish.await;
        while !matches!(client.recv().await, TransportEvent::Closed { .. }) {}
    })
    .await
    .expect("controller pair exercise timed out");
}

async fn receive_picture(
    client: &mut dyn SessionTransport,
    id: &ozma_protocol::SessionId,
    paired: bool,
) {
    let mut assembler = VideoAssembler::default();
    let mut decoder = H264Decoder::new().unwrap();
    let mut accepted = false;
    loop {
        match client.recv().await {
            TransportEvent::Payload {
                channel: ChannelId::CONTROL,
                payload,
            } => match serde_json::from_slice(&payload).unwrap() {
                ControlMessage::HelloAck {
                    session,
                    display: Some(DisplayProfile::Video),
                    ..
                } => {
                    assert_eq!(&session.id, id);
                    accepted = true;
                    send(client, ControlMessage::KeyframeRequest { track: None }).await;
                }
                ControlMessage::Error { error } => panic!("admission error: {error:?}"),
                _ => {}
            },
            TransportEvent::Datagram {
                channel: ChannelId::VIDEO,
                payload,
            } if accepted => {
                let Some(frame) = assembler.push(&payload).unwrap().filter(|f| f.keyframe) else {
                    continue;
                };
                let meta = DecodeMeta::new(0, frame.sequence, frame.keyframe);
                if let Some(picture) = decoder.decode(&frame.data, meta).await.unwrap() {
                    assert_eq!((picture.width, picture.height), (640, 480));
                    if paired {
                        let rgb = picture.to_rgb();
                        for y in [120, 240, 360] {
                            for x in [80, 160, 240] {
                                let left = (640 * y + x) * 3;
                                let right = left + 320 * 3;
                                assert!(rgb[left..left + 3].iter().all(|&v| v.abs_diff(32) < 24));
                                assert!(rgb[right..right + 3]
                                    .iter()
                                    .all(|&v| v.abs_diff(224) < 24));
                            }
                        }
                    }
                    return;
                }
            }
            TransportEvent::Closed { reason } => panic!("closed before decode: {reason:?}"),
            TransportEvent::Error { error } => panic!("error before decode: {error}"),
            _ => {}
        }
    }
}
