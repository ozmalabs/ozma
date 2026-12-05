// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Run only via scripts/core-c6-offline.sh, with one role in each namespace.

use super::*;
use axum::http::StatusCode;
use ozma_protocol::{codes, ErrorResponse, SessionId, SessionOffer, SessionState};
use reqwest::Client;
use serde::Deserialize;
use std::path::{Path, PathBuf};

const TARGET: &str = "10.200.96.2";
const API_PORT: u16 = 17382;
const ORIGINAL: &str = "original";
const REPLACEMENT: &str = "replacement";

struct Fixture {
    dir: PathBuf,
    http: Client,
    bearer: String,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: std::env::var_os("C6_FIXTURE_DIR").unwrap().into(),
            http: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
            bearer: std::env::var("C6_BEARER").unwrap(),
        }
    }

    fn mark(&self, name: &str) {
        std::fs::File::create(self.dir.join(name)).unwrap();
    }

    async fn wait(&self, name: &str, limit: Duration) {
        eventually(limit, || self.dir.join(name).exists()).await;
    }

    fn post(&self, suffix: &str) -> reqwest::RequestBuilder {
        self.http
            .post(format!(
                "http://{TARGET}:{API_PORT}/api/v1/sessions{suffix}"
            ))
            .bearer_auth(&self.bearer)
    }

    async fn admit(&self, name: &str, control: bool, ttl: u64) -> Admission {
        let mut request = spec();
        request.client_id = ClientId::new(name);
        request.input.keyboard = control;
        request.input.pointer = if control {
            PointerMode::Absolute
        } else {
            PointerMode::None
        };
        request.ttl_seconds = ttl;
        let created = admission(self.post("").json(&request)).await;
        let path = format!("/{}", created.session.id);
        if control {
            assert_eq!(created.session.state, SessionState::PendingConsent);
            rejected(
                self.post(&format!("{path}/start")),
                StatusCode::CONFLICT,
                codes::SESSION_NOT_READY,
            )
            .await;
            rejected(
                self.post(&format!("{path}/approve")),
                StatusCode::FORBIDDEN,
                codes::FORBIDDEN,
            )
            .await;
            self.mark(&format!("review-{name}"));
            self.wait(&format!("approved-{name}"), Duration::from_secs(5))
                .await;
        }
        admission(self.post(&format!("{path}/start"))).await
    }

    async fn resume(&self, session: &Session) -> Admission {
        admission(
            self.post(&format!("/{}/resume", session.id))
                .json(&serde_json::json!({"client_id": session.spec.client_id})),
        )
        .await
    }
}

#[derive(Deserialize)]
struct Admission {
    session: Session,
    offer: SessionOffer,
}

async fn admission(request: reqwest::RequestBuilder) -> Admission {
    request
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn rejected(request: reqwest::RequestBuilder, status: StatusCode, code: &str) {
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), status);
    let residual: ErrorResponse = response.json().await.unwrap();
    assert!(!residual.ok);
    assert_eq!(residual.error.code, code);
}

async fn eventually(limit: Duration, condition: impl Fn() -> bool) {
    timeout(limit, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("offline fixture condition timed out");
}

async fn socket(dir: &Path, idle: Duration) -> QuicTransport {
    let address: SocketAddr = std::fs::read_to_string(dir.join("quic-address"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(address.ip().to_string(), TARGET);
    QuicClient::connect_with_config(
        address,
        "localhost",
        std::fs::read(dir.join("quic-pin.der")).unwrap(),
        ozma_transport::QuicConfig::default().with_idle_timeout(idle),
        ChannelMap::default_session(),
    )
    .await
    .unwrap()
}

async fn send_hello(client: &QuicTransport, id: &SessionId, token: &str) {
    send(
        client,
        ControlMessage::Hello {
            session_id: id.clone(),
            token: token.to_owned(),
            wire_formats: vec![WireFormat::Json],
            protocol: Some(CURRENT_PROTOCOL_VERSION),
            display: Some(DisplayCapabilities::default()),
        },
    )
    .await;
}

async fn attach_video(fixture: &Fixture, grant: &Admission) -> QuicTransport {
    let mut client = socket(&fixture.dir, Duration::from_secs(4)).await;
    send_hello(&client, &grant.session.id, &grant.offer.token).await;
    assert!(matches!(control(&mut client).await,
        ControlMessage::HelloAck { session, display: Some(DisplayProfile::Video), .. }
        if session.id == grant.session.id));
    decode_picture(&mut client).await;
    client
}

fn key() -> InputEvent {
    InputEvent::Key {
        code: 4,
        down: true,
        modifiers: Default::default(),
    }
}

fn button() -> InputEvent {
    InputEvent::Button {
        button: PointerButton::Left,
        down: true,
    }
}

#[tokio::test]
#[ignore = "requires isolated mesh namespaces; run scripts/core-c6-offline.sh"]
async fn target() {
    timeout(Duration::from_secs(45), async {
        let fixture = Fixture::new();
        let backend = Arc::new(
            SessionBackend::new(
                NodeCapabilities::fake("c6-target"),
                ConsentPolicy::for_machine(MachineClass::Server),
            )
            .with_capture_registry(CaptureRegistry::new().with(
                FakeCaptureProvider::new().with_format(ozma_media::FrameFormat::rgb24(640, 480)),
            )),
        );
        let runtime = QuicRuntime::bind_on(format!("{TARGET}:0").parse().unwrap()).unwrap();
        backend.configure_transport(runtime.endpoint(), runtime.fingerprint());
        std::fs::write(
            fixture.dir.join("quic-address"),
            runtime.local_addr().to_string(),
        )
        .unwrap();
        std::fs::write(fixture.dir.join("quic-pin.der"), runtime.certificate_der()).unwrap();
        tokio::spawn(ozma_node::transport::run(runtime, backend.clone()));
        let api = tokio::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, API_PORT))
            .await
            .unwrap();
        let router = ozma_api::router_with_token(backend.clone(), Some(fixture.bearer.clone()));
        tokio::spawn(async move {
            axum::serve(
                api,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        fixture.mark("ready");

        fixture.wait("check-expired", Duration::from_secs(8)).await;
        let token = std::fs::read_to_string(fixture.dir.join("expired-token")).unwrap();
        assert_eq!(
            backend.verify_token(&token).unwrap_err().code,
            codes::TOKEN_EXPIRED
        );
        fixture.mark("expiry-verified");

        let mut approved = Vec::new();
        for name in [ORIGINAL, REPLACEMENT] {
            let pending = || {
                backend.list_sessions().into_iter().find(|session| {
                    session.spec.client_id == ClientId::new(name)
                        && session.state == SessionState::PendingConsent
                })
            };
            fixture
                .wait(&format!("review-{name}"), Duration::from_secs(15))
                .await;
            let session = pending().expect("expected a pending locally reviewed control request");
            let origin = format!("http://127.0.0.1:{API_PORT}");
            let url = format!("{origin}/api/v1/local/consent/{}/approve", session.id);
            admission(
                fixture
                    .http
                    .post(url)
                    .header(reqwest::header::ORIGIN, origin),
            )
            .await;
            approved.push(session.id);
            fixture.mark(&format!("approved-{name}"));
        }

        fixture.wait("handoff", Duration::from_secs(10)).await;
        assert!(backend.input_sink().held().has_key(4));
        assert!(backend.input_sink().held().has_button(PointerButton::Left));
        backend
            .transfer_native_focus(&approved[0], &approved[1], Video)
            .unwrap();
        assert!(backend.input_sink().held().is_empty());
        fixture.mark("transferred");

        fixture
            .wait("owner-holds-input", Duration::from_secs(5))
            .await;
        assert!(backend.input_sink().held().has_key(4));
        assert!(backend.input_sink().held().has_button(PointerButton::Left));
        fixture.mark("cut-link");
        fixture.wait("link-down", Duration::from_secs(5)).await;
        let link_down = Instant::now();
        eventually(Duration::from_secs(10), || {
            backend.input_sink().held().is_empty()
        })
        .await;
        assert_eq!(
            backend
                .transfer_native_focus(&approved[1], &approved[0], Video)
                .unwrap_err()
                .code,
            codes::CONFLICT
        );
        eprintln!(
            "peer link down to held-input release: {:?}",
            link_down.elapsed()
        );
        fixture.mark("released");
        fixture.wait("done", Duration::from_secs(10)).await;
    })
    .await
    .expect("target fixture timed out");
}

#[tokio::test]
#[ignore = "requires isolated mesh namespaces; run scripts/core-c6-offline.sh"]
async fn peer() {
    timeout(Duration::from_secs(45), async {
        let fixture = Fixture::new();
        fixture.wait("ready", Duration::from_secs(5)).await;
        let denied = fixture
            .http
            .post(format!("http://{TARGET}:{API_PORT}/api/v1/sessions"))
            .bearer_auth("unknown-fixture-credential")
            .json(&spec());
        rejected(denied, StatusCode::UNAUTHORIZED, codes::UNAUTHORIZED).await;

        let expired = fixture.admit("expiring-view", false, 2).await;
        let now_ms = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        };
        eventually(Duration::from_secs(5), || {
            now_ms() >= u128::from(expired.offer.expires_at)
        })
        .await;
        let mut unauthenticated = socket(&fixture.dir, Duration::from_secs(4)).await;
        send_hello(&unauthenticated, &expired.session.id, &expired.offer.token).await;
        // QUIC close can arrive before the buffered Error. Check the exact
        // grant at the target too, and require that no HelloAck is delivered.
        loop {
            match unauthenticated.recv().await {
                TransportEvent::Payload {
                    channel: ChannelId::CONTROL,
                    payload,
                } => {
                    assert!(matches!(serde_json::from_slice(&payload).unwrap(),
                        ControlMessage::Error { error } if error.code == codes::TOKEN_EXPIRED));
                    break;
                }
                TransportEvent::Closed {
                    reason: ozma_transport::CloseReason::PeerClosed,
                } => break,
                event => panic!("unexpected expired-grant response: {event:?}"),
            }
        }
        std::fs::write(fixture.dir.join("expired-token"), &expired.offer.token).unwrap();
        fixture.mark("check-expired");
        fixture
            .wait("expiry-verified", Duration::from_secs(5))
            .await;

        let original = fixture.admit(ORIGINAL, true, 60).await;
        let mut old = attach_video(&fixture, &original).await;
        probe_input(&mut old, key(), true).await;
        probe_input(&mut old, button(), true).await;

        let mirror = fixture.admit("mirror", false, 60).await;
        let mut mirror_client = attach_video(&fixture, &mirror).await;
        probe_input(&mut mirror_client, key(), false).await;
        mirror_client.close().await.unwrap();

        let replacement = fixture.admit(REPLACEMENT, true, 60).await;
        let mut new = attach_video(&fixture, &replacement).await;
        probe_input(&mut new, key(), false).await;
        fixture.mark("handoff");
        fixture.wait("transferred", Duration::from_secs(5)).await;
        probe_input(&mut old, button(), false).await;
        probe_input(&mut new, key(), true).await;
        probe_input(&mut new, button(), true).await;
        fixture.mark("owner-holds-input");

        fixture.wait("link-down", Duration::from_secs(5)).await;
        assert!(fixture
            .http
            .get(format!("http://{TARGET}:{API_PORT}/api/v1/health"))
            .send()
            .await
            .is_err());
        fixture.mark("unreachable");
        fixture.wait("restored", Duration::from_secs(10)).await;

        // Attachment tokens are single-use. The offline target issues fresh
        // tokens for the retained sessions through its native resume route.
        let original = fixture.resume(&original.session).await;
        let replacement = fixture.resume(&replacement.session).await;
        let mut obsolete = attach_video(&fixture, &original).await;
        probe_input(&mut obsolete, key(), false).await;
        let mut resumed = attach_video(&fixture, &replacement).await;
        probe_input(&mut resumed, key(), true).await;
        probe_input(&mut obsolete, button(), false).await;
        probe_input(&mut resumed, InputEvent::ReleaseAll, true).await;
        fixture.mark("done");
    })
    .await
    .expect("peer fixture timed out");
}
