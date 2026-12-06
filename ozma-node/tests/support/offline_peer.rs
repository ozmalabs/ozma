// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Run only via scripts/core-c6-offline.sh, with one role in each namespace.

use super::*;
use axum::http::StatusCode;
use ozma_auth::offline_grant::{OfflineGrantScope, OfflineGrantStore};
use ozma_protocol::{codes, ErrorResponse, NodeId, SessionId, SessionOffer, SessionState};
use reqwest::Client;
use serde::Deserialize;
use std::path::{Path, PathBuf};

const TARGET: &str = "10.200.96.2";
const API_PORT: u16 = 17382;
const SCOPED_PORT: u16 = 17385;
const GRANT: &str = "fixture-peer";
const EXPIRING: &str = "expiring-control";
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
                .pool_max_idle_per_host(0)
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
        timeout(limit, async {
            while !self.dir.join(name).exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for fixture marker {name}"));
    }

    fn post(&self, suffix: &str) -> reqwest::RequestBuilder {
        self.post_for(suffix, GRANT)
    }

    fn post_for(&self, suffix: &str, grant: &str) -> reqwest::RequestBuilder {
        self.post_with(
            suffix,
            &std::fs::read_to_string(self.dir.join(format!("{grant}-credential"))).unwrap(),
        )
    }

    fn post_with(&self, suffix: &str, credential: &str) -> reqwest::RequestBuilder {
        self.http
            .post(format!(
                "http://{TARGET}:{SCOPED_PORT}/api/v1/sessions{suffix}"
            ))
            .bearer_auth(credential)
    }

    async fn admit(&self, name: &str, control: bool, ttl: u64) -> Admission {
        let grant = if name == EXPIRING { EXPIRING } else { GRANT };
        let mut request = spec();
        request.client_id = ClientId::new(name);
        request.input.keyboard = control;
        request.input.pointer = if control {
            PointerMode::Absolute
        } else {
            PointerMode::None
        };
        request.ttl_seconds = ttl;
        let created: SessionOnly = self
            .post_for("", grant)
            .json(&request)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let path = format!("/{}", created.session.id);
        if control {
            assert_eq!(created.session.state, SessionState::PendingConsent);
            rejected(
                self.post_for(&format!("{path}/start"), grant),
                StatusCode::CONFLICT,
                codes::SESSION_NOT_READY,
            )
            .await;
            absent_route(self.post(&format!("{path}/approve")), StatusCode::NOT_FOUND).await;
            self.mark(&format!("review-{name}"));
            self.wait(&format!("approved-{name}"), Duration::from_secs(5))
                .await;
        }
        admission(self.post_for(&format!("{path}/start"), grant)).await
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
struct SessionOnly {
    session: Session,
}

#[derive(Deserialize)]
struct Admission {
    session: Session,
    offer: SessionOffer,
    transport: ozma_protocol::transport::TransportInfo,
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

async fn absent_route(request: reqwest::RequestBuilder, status: StatusCode) {
    assert_eq!(request.send().await.unwrap().status(), status);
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
    let pin = std::fs::read(dir.join("quic-pin.der")).unwrap();
    for attempt in 1..=3 {
        match QuicClient::connect_with_config(
            address,
            "localhost",
            &pin,
            ozma_transport::QuicConfig::default().with_idle_timeout(idle),
            ChannelMap::default_session(),
        )
        .await
        {
            Ok(client) => return client,
            Err(error) if attempt < 3 && error.message.ends_with("timed out") => {
                eprintln!("pinned QUIC connect attempt {attempt} timed out: {error}");
            }
            Err(error) => panic!("pinned QUIC connection to {address} failed: {error}"),
        }
    }
    unreachable!("the last connection attempt either succeeds or reports its error")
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
    let pin = std::fs::read(fixture.dir.join("quic-pin.der")).unwrap();
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&grant.transport.certificate_der_base64)
            .unwrap(),
        pin
    );
    assert_eq!(
        grant.offer.transports[0].endpoint.as_deref(),
        Some(grant.transport.endpoint.as_str())
    );
    assert_eq!(
        grant.offer.transports[0].certificate_fingerprint.as_deref(),
        Some(grant.transport.fingerprint.as_str())
    );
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
    timeout(Duration::from_secs(90), async {
        let fixture = Fixture::new();
        let runtime =
            QuicRuntime::bind_mesh(format!("{TARGET}:0").parse().unwrap(), "ozma0").unwrap();
        let mut grants = OfflineGrantStore::open(fixture.dir.join("offline-grants.json")).unwrap();
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        let secret = grants
            .issue(
                GRANT,
                OfflineGrantScope {
                    peer: NodeId::new("c6-peer"),
                    clients: [ORIGINAL, REPLACEMENT, "mirror", "expiring-view"]
                        .into_iter()
                        .map(ClientId::new)
                        .collect(),
                    sources: ["fake0".to_owned()].into_iter().collect(),
                    permissions: PermissionSet::from_iter([Permission::View, Permission::Control]),
                    expires_at: now + 120,
                },
                now,
            )
            .unwrap();
        std::fs::write(
            fixture.dir.join(format!("{GRANT}-credential")),
            format!("{GRANT}.{secret}"),
        )
        .unwrap();
        let other = grants
            .issue(
                "other",
                OfflineGrantScope {
                    peer: NodeId::new("c6-peer"),
                    clients: [ClientId::new(ORIGINAL)].into(),
                    sources: ["fake0".to_owned()].into(),
                    permissions: PermissionSet::from_iter([Permission::View]),
                    expires_at: now + 120,
                },
                now,
            )
            .unwrap();
        std::fs::write(
            fixture.dir.join("other-credential"),
            format!("other.{other}"),
        )
        .unwrap();
        for (id, peer, lifetime) in [
            (EXPIRING, "c6-peer", 25),
            ("wrong-peer", "another-peer", 120),
        ] {
            let credential = grants
                .issue(
                    id,
                    OfflineGrantScope {
                        peer: NodeId::new(peer),
                        clients: [ClientId::new(EXPIRING)].into(),
                        sources: ["fake0".to_owned()].into(),
                        permissions: PermissionSet::from_iter([
                            Permission::View,
                            Permission::Control,
                        ]),
                        expires_at: now + lifetime,
                    },
                    now,
                )
                .unwrap();
            std::fs::write(
                fixture.dir.join(format!("{id}-credential")),
                format!("{id}.{credential}"),
            )
            .unwrap();
        }
        let grants = OfflineGrantStore::open(fixture.dir.join("offline-grants.json")).unwrap();
        let backend = Arc::new(
            SessionBackend::new(
                NodeCapabilities::fake("c6-target"),
                ConsentPolicy::for_machine(MachineClass::Server),
            )
            .with_capture_registry(CaptureRegistry::new().with(
                FakeCaptureProvider::new().with_format(ozma_media::FrameFormat::rgb24(640, 480)),
            ))
            .with_offline_grants(grants, &runtime),
        );
        backend.configure_transport(runtime.endpoint(), runtime.fingerprint());
        std::fs::write(
            fixture.dir.join("quic-address"),
            runtime.local_addr().to_string(),
        )
        .unwrap();
        std::fs::write(fixture.dir.join("quic-pin.der"), runtime.certificate_der()).unwrap();
        tokio::spawn(ozma_node::transport::run_offline(runtime, backend.clone()));
        let api = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, API_PORT))
            .await
            .unwrap();
        let router = ozma_api::router_with_token(backend.clone(), Some(fixture.bearer.clone()))
            .merge(ozma_node::offline_admission::revoke_router(backend.clone()));
        tokio::spawn(async move {
            axum::serve(
                api,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let scoped = ozma_node::offline_admission::bind_mesh_listener(
            format!("{TARGET}:{SCOPED_PORT}").parse().unwrap(),
            "ozma0",
        )
        .unwrap();
        let router = ozma_node::offline_admission::router(
            backend.clone(),
            [("10.200.96.1".parse().unwrap(), NodeId::new("c6-peer"))].into(),
        );
        tokio::spawn(async move {
            axum::serve(
                scoped,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let expiry = backend.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                interval.tick().await;
                expiry.expire();
            }
        });
        fixture.mark("ready");

        let mut approved = Vec::new();
        for name in [EXPIRING, ORIGINAL, REPLACEMENT] {
            let pending = || {
                backend.list_sessions().into_iter().find(|session| {
                    session.spec.client_id == ClientId::new(name)
                        && session.state == SessionState::PendingConsent
                })
            };
            fixture
                .wait(&format!("review-{name}"), Duration::from_secs(20))
                .await;
            let session = pending().expect("expected a pending locally reviewed control request");
            let origin = format!("http://127.0.0.1:{API_PORT}");
            let url = format!("{origin}/api/v1/local/consent/{}/approve", session.id);
            fixture
                .http
                .post(url)
                .header(reqwest::header::ORIGIN, origin)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            fixture.mark(&format!("approved-{name}"));
            if name == EXPIRING {
                fixture
                    .wait("expiry-holds-input", Duration::from_secs(5))
                    .await;
                assert!(backend.input_sink().held().has_key(4));
                eventually(Duration::from_secs(27), || {
                    backend.input_sink().held().is_empty()
                })
                .await;
                assert!(backend
                    .get_session(&session.id)
                    .unwrap()
                    .state
                    .is_terminal());
                fixture.mark("expiry-released");
                fixture.wait("check-expired", Duration::from_secs(8)).await;
                let token = std::fs::read_to_string(fixture.dir.join("expired-token")).unwrap();
                assert_eq!(
                    backend.verify_token(&token).unwrap_err().code,
                    codes::TOKEN_EXPIRED
                );
                fixture.mark("expiry-verified");
            } else {
                approved.push(session.id);
            }
        }

        fixture.wait("handoff", Duration::from_secs(10)).await;
        assert!(backend.input_sink().held().has_key(4));
        assert!(backend.input_sink().held().has_button(PointerButton::Left));
        let origin = format!("http://127.0.0.1:{API_PORT}");
        let handoff = format!(
            "{origin}/api/v1/local/offline-sessions/{}/handoff/{}",
            approved[0], approved[1]
        );
        assert_eq!(
            fixture
                .http
                .post(handoff)
                .header("Origin", &origin)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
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
        fixture.wait("revoke", Duration::from_secs(10)).await;
        assert!(!backend.input_sink().held().is_empty());
        let origin = format!("http://127.0.0.1:{API_PORT}");
        let response = fixture
            .http
            .post(format!(
                "{origin}/api/v1/local/offline-grants/{GRANT}/revoke"
            ))
            .header("Origin", &origin)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(backend.input_sink().held().is_empty());
        let reopened = OfflineGrantStore::open(fixture.dir.join("offline-grants.json")).unwrap();
        assert_eq!(
            reopened.check_active(GRANT, now).unwrap_err().code,
            codes::FORBIDDEN
        );
        fixture.mark("revoked");
        fixture.wait("done", Duration::from_secs(10)).await;
    })
    .await
    .expect("target fixture timed out");
}

#[tokio::test]
#[ignore = "requires isolated mesh namespaces; run scripts/core-c6-offline.sh"]
async fn peer() {
    timeout(Duration::from_secs(90), async {
        let fixture = Fixture::new();
        fixture.wait("ready", Duration::from_secs(12)).await;
        let denied = fixture
            .http
            .post(format!("http://{TARGET}:{SCOPED_PORT}/api/v1/sessions"))
            .bearer_auth("unknown-fixture-credential")
            .json(&spec());
        rejected(denied, StatusCode::UNAUTHORIZED, codes::UNAUTHORIZED).await;
        rejected(fixture.post("").json(&spec()), StatusCode::FORBIDDEN, codes::FORBIDDEN).await;
        let mut scoped = spec();
        scoped.client_id = ClientId::new(EXPIRING);
        rejected(fixture.post_for("", "wrong-peer").json(&scoped), StatusCode::UNAUTHORIZED, codes::UNAUTHORIZED).await;
        scoped.client_id = ClientId::new(ORIGINAL);
        scoped.tracks[0].source_id = Some("outside-scope".into());
        rejected(fixture.post("").json(&scoped), StatusCode::FORBIDDEN, codes::FORBIDDEN).await;

        let expiring_control = fixture.admit(EXPIRING, true, 60).await;
        let mut live = attach_video(&fixture, &expiring_control).await;
        probe_input(&mut live, key(), true).await;
        fixture.mark("expiry-holds-input");
        fixture.wait("expiry-released", Duration::from_secs(27)).await;
        rejected(fixture.post_for(&format!("/{}/resume", expiring_control.session.id), EXPIRING)
            .json(&serde_json::json!({"client_id": EXPIRING})), StatusCode::UNAUTHORIZED, codes::TOKEN_EXPIRED).await;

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
        match unauthenticated.recv().await {
            TransportEvent::Payload {
                channel: ChannelId::CONTROL,
                payload,
            } => {
                assert!(matches!(serde_json::from_slice(&payload).unwrap(),
                        ControlMessage::Error { error } if error.code == codes::TOKEN_EXPIRED));
            }
            TransportEvent::Closed {
                reason: ozma_transport::CloseReason::PeerClosed,
            } => {}
            event => panic!("unexpected expired-grant response: {event:?}"),
        }
        std::fs::write(fixture.dir.join("expired-token"), &expired.offer.token).unwrap();
        fixture.mark("check-expired");
        fixture
            .wait("expiry-verified", Duration::from_secs(5))
            .await;

        let original = fixture.admit(ORIGINAL, true, 60).await;
        rejected(fixture.post(&format!("/{}/resume", original.session.id))
            .json(&serde_json::json!({"client_id": REPLACEMENT})), StatusCode::FORBIDDEN, codes::FORBIDDEN).await;
        let other = std::fs::read_to_string(fixture.dir.join("other-credential")).unwrap();
        rejected(fixture.post_with(&format!("/{}/resume", original.session.id), &other)
            .json(&serde_json::json!({"client_id": ORIGINAL})), StatusCode::FORBIDDEN, codes::FORBIDDEN).await;
        let mut control_request = spec();
        control_request.client_id = ClientId::new(ORIGINAL);
        control_request.input.keyboard = true;
        rejected(fixture.post_with("", &other).json(&control_request), StatusCode::FORBIDDEN, codes::FORBIDDEN).await;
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
            .get(format!("http://{TARGET}:{SCOPED_PORT}/api/v1/sessions/{}", replacement.session.id))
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
        let stale = fixture.resume(&original.session).await;
        fixture.mark("revoke");
        fixture.wait("revoked", Duration::from_secs(5)).await;
        rejected(fixture.post(&format!("/{}/resume", replacement.session.id))
            .json(&serde_json::json!({"client_id": replacement.session.spec.client_id})),
            StatusCode::FORBIDDEN, codes::FORBIDDEN).await;
        let mut stale_socket = socket(&fixture.dir, Duration::from_secs(4)).await;
        send_hello(&stale_socket, &stale.session.id, &stale.offer.token).await;
        match stale_socket.recv().await {
            TransportEvent::Payload { channel: ChannelId::CONTROL, payload } => {
                assert!(matches!(serde_json::from_slice(&payload).unwrap(), ControlMessage::Error { error } if error.code == codes::FORBIDDEN));
            }
            TransportEvent::Closed { reason: ozma_transport::CloseReason::PeerClosed } => {}
            event => panic!("unexpected revoked-grant response: {event:?}"),
        }
        fixture.mark("done");
    })
    .await
    .expect("peer fixture timed out");
}
