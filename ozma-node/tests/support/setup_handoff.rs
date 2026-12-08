// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Normal Setup admission, local consent and WebTransport with fixture I/O.

use super::*;
use ozma_capture::CaptureProvider;
use ozma_input::InputSink;
use ozma_node::transport::WebTransportRuntime;
use ozma_protocol::{ApiError, CaptureCapability, CaptureKind, SessionId, SessionOffer};
use ozma_transport::{WebTransportClient, WebTransportSession};
use reqwest::{Client, Response, StatusCode};
use serde_json::{json, Value};

struct SetupCapture;

impl CaptureProvider for SetupCapture {
    fn kind(&self) -> CaptureKind {
        CaptureKind::X11
    }

    fn enumerate(&self) -> Result<Vec<CaptureCapability>, ApiError> {
        let mut source = NodeCapabilities::fake("setup-handoff").capture.remove(0);
        source.kind = self.kind();
        Ok(vec![source])
    }

    fn open(
        &self,
        source: &CaptureCapability,
    ) -> Result<Box<dyn ozma_media::CaptureSource>, ApiError> {
        Ok(Box::new(
            ozma_media::FakeCapture::new(ozma_media::FrameFormat::rgb24(640, 480))
                .with_id(source.id.clone())
                .with_fps(30),
        ))
    }
}

struct SetupApi {
    client: Client,
    origin: String,
    binding: Value,
}

impl SetupApi {
    async fn admit(&self, plan_char: char, owner: Option<&SessionId>) -> Response {
        let mut request = spec();
        request.client_id = ClientId::new(format!("setup-{plan_char}"));
        request.tracks[0].source_id = self.binding["capture_id"].as_str().map(str::to_owned);
        request.input.keyboard = true;
        request.input.pointer = PointerMode::Absolute;
        request.input.owner_only = true;
        request.privacy.consent = ozma_protocol::ConsentRequirement::Always;
        request.privacy.indicate = true;
        request.transport = ozma_protocol::TransportPreference::Quic;
        let observation = &self.binding["observation"];
        let observed: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(observation["observed_at"].clone()).unwrap();
        let plan_id = plan_char.to_string().repeat(32);
        let mut admission = json!({
            "plan": {
                "version": ozma_session::experimental_plan::PLAN_VERSION,
                "request_id": plan_id,
                "plan_id": plan_id,
                "scope": observation["scope"],
                "valid_from": observed,
                "expires_at": observed + chrono::TimeDelta::seconds(120),
                "observation": observation,
                "requirements": [
                    {"id": "picture", "capability": "picture"},
                    {"id": "input", "capability": "input"}
                ],
                "required_grants": request.required_permissions(),
                "alternatives": [{
                    "id": "direct-native",
                    "target": self.binding["target"],
                    "route_id": self.binding["route_id"],
                    "interaction": self.binding["interaction"]
                }]
            },
            "alternative_id": "direct-native"
        });
        if let Some(owner) = owner {
            admission["expected_input_owner"] = json!(owner);
        }
        self.client
            .post(format!("{}/api/v1/sessions/setup", self.origin))
            .bearer_auth("fixture-token")
            .json(&json!({"spec": request, "admission": admission}))
            .send()
            .await
            .unwrap()
    }

    async fn start(&self, session: &Session) -> Response {
        self.client
            .post(format!(
                "{}/api/v1/sessions/{}/start",
                self.origin, session.id
            ))
            .bearer_auth("fixture-token")
            .send()
            .await
            .unwrap()
    }

    async fn approve(&self, session: &Session) {
        self.client
            .post(format!(
                "{}/api/v1/local/consent/{}/approve",
                self.origin, session.id
            ))
            .header("Origin", &self.origin)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }

    async fn handoff(&self, from: &SessionId, to: &SessionId, origin: &str) -> StatusCode {
        self.client
            .post(format!("{}/api/v1/local/consent/{to}/handoff", self.origin))
            .header("Origin", origin)
            .json(&json!({"expected_input_owner": from}))
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn handoff_list(&self) -> Value {
        self.client
            .get(format!("{}/api/v1/local/consent/pending", self.origin))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn focus_status(&self, session: &Session) -> Value {
        self.client
            .get(format!("{}/api/v1/sessions/{}", self.origin, session.id))
            .bearer_auth("fixture-token")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

async fn admitted(response: Response) -> Session {
    let result = response
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(result.get("offer").is_none());
    let session: Session = serde_json::from_value(result["session"].clone()).unwrap();
    assert_eq!(session.state, ozma_protocol::SessionState::PendingConsent);
    session
}

async fn connect(response: Response, fingerprint: [u8; 32]) -> WebTransportSession {
    let result = response
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let offer: SessionOffer = serde_json::from_value(result["offer"].clone()).unwrap();
    let [descriptor] = offer.transports.as_slice() else {
        panic!("expected only WebTransport")
    };
    assert_eq!(descriptor.alpn.as_deref(), Some("h3"));
    let mut client = WebTransportClient::connect(
        descriptor.endpoint.as_deref().unwrap(),
        fingerprint,
        ChannelMap::default_session(),
    )
    .await
    .unwrap();
    send(
        &client,
        ControlMessage::Hello {
            session_id: offer.session_id,
            token: offer.token,
            wire_formats: vec![WireFormat::Json],
            protocol: Some(CURRENT_PROTOCOL_VERSION),
            display: None,
        },
    )
    .await;
    assert!(matches!(
        control(&mut client).await,
        ControlMessage::HelloAck { .. }
    ));
    decode_picture(&mut client).await;
    client
}

fn assert_setup_effects(status: &Value, session: &Session, acknowledged: bool) {
    let feedback = &status["setup"]["feedback"];
    assert_eq!(feedback["session_id"], json!(session.id));
    assert_eq!(feedback["alternative_id"], "direct-native");
    assert!(feedback["policy_receipt"].is_object());
    let outcomes = if acknowledged {
        json!([{"requirement": "input", "outcome": {"status": "acknowledged"}}])
    } else {
        json!([])
    };
    assert_eq!(feedback["outcomes"], outcomes);
    let residuals = status["setup"]["residuals"].as_array().unwrap();
    assert!(residuals.iter().any(|item| item["requirement"] == "picture"
        && item["reason"].as_str().unwrap().contains("no receiver")));
    let input_reason = if acknowledged {
        "its effect on the target is unverified"
    } else {
        "no target-observed input effect"
    };
    assert!(residuals.iter().any(|item| item["requirement"] == "input"
        && item["reason"].as_str().unwrap().contains(input_reason)));
}

#[tokio::test]
async fn locally_handoffs_input_between_normal_setup_connections() {
    timeout(Duration::from_secs(60), async {
        let input = Arc::new(ozma_input::FakeInputSink::new());
        let mut caps = NodeCapabilities::fake("setup-handoff");
        caps.encode[0].backend = ozma_protocol::EncoderBackend::Software;
        caps.budget.max_sessions = 2;
        let backend = Arc::new(
            SessionBackend::new(caps, ConsentPolicy::default())
                .with_capture_registry(CaptureRegistry::new().with(SetupCapture))
                .with_input_sink(input.clone()),
        );
        let quic = QuicRuntime::bind_on(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        backend.configure_transport(quic.endpoint(), quic.fingerprint());
        let browser =
            WebTransportRuntime::bind_on(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        backend.configure_webtransport_with_certificate(
            browser.endpoint(),
            browser.fingerprint(),
            browser.certificate_der(),
        );
        let fingerprint = browser.certificate_sha256();
        tokio::spawn(ozma_node::transport::run(quic, backend.clone()));
        tokio::spawn(ozma_node::transport::run_webtransport(
            browser,
            backend.clone(),
        ));
        let http = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let origin = format!("http://{}", http.local_addr().unwrap());
        let router = ozma_api::router_with_token(backend.clone(), Some("fixture-token".into()));
        tokio::spawn(async move {
            axum::serve(
                http,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let binding = client
            .get(format!("{origin}/api/v1/sessions/setup"))
            .bearer_auth("fixture-token")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let api = SetupApi {
            client,
            origin,
            binding,
        };

        let original = admitted(api.admit('1', None).await).await;
        assert_setup_effects(&api.focus_status(&original).await, &original, false);
        api.approve(&original).await;
        let mut old = connect(api.start(&original).await, fingerprint).await;
        assert_setup_effects(&api.focus_status(&original).await, &original, false);
        probe_input(&mut old, InputEvent::ReleaseAll, true).await;
        assert_setup_effects(&api.focus_status(&original).await, &original, false);
        send(
            &old,
            ControlMessage::Input {
                event: InputEvent::Key {
                    code: 0,
                    down: true,
                    modifiers: Default::default(),
                },
            },
        )
        .await;
        assert!(matches!(
            input_response(&mut old).await,
            ControlMessage::Error { .. }
        ));
        assert_setup_effects(&api.focus_status(&original).await, &original, false);
        let key = InputEvent::Key {
            code: 4,
            down: true,
            modifiers: Default::default(),
        };
        let button = InputEvent::Button {
            button: PointerButton::Left,
            down: true,
        };
        send(&old, ControlMessage::Input { event: key.clone() }).await;
        send(&old, ControlMessage::Ping { nonce: 5 }).await;
        assert!(matches!(
            input_response(&mut old).await,
            ControlMessage::Pong { nonce: 5 }
        ));
        assert_setup_effects(&api.focus_status(&original).await, &original, true);
        probe_input(&mut old, button.clone(), true).await;
        assert_eq!(api.admit('2', None).await.status(), StatusCode::CONFLICT);
        let replacement = admitted(api.admit('2', Some(&original.id)).await).await;
        assert_eq!(
            api.admit('3', Some(&original.id)).await.status(),
            StatusCode::CONFLICT
        );
        assert!(!api.start(&replacement).await.status().is_success());
        api.approve(&replacement).await;
        let start = api.start(&replacement).await;
        assert_eq!(api.handoff_list().await["handoffs"], json!([]));
        assert_eq!(
            api.handoff(&original.id, &replacement.id, &api.origin)
                .await,
            StatusCode::CONFLICT
        );
        let mut new = connect(start, fingerprint).await;
        assert_eq!(
            api.handoff_list().await["handoffs"][0]["id"],
            json!(replacement.id)
        );
        assert_eq!(
            api.focus_status(&replacement).await["setup"]["owns_input"],
            false
        );
        assert_eq!(
            backend
                .manager()
                .claim_control(&replacement.id, &replacement.spec.client_id)
                .unwrap_err()
                .code,
            ozma_protocol::codes::FORBIDDEN
        );
        probe_input(&mut new, key.clone(), false).await;
        assert_setup_effects(&api.focus_status(&replacement).await, &replacement, false);
        assert_eq!(
            api.handoff(&original.id, &replacement.id, "https://controller.test")
                .await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api.handoff(&replacement.id, &replacement.id, &api.origin)
                .await,
            StatusCode::CONFLICT
        );
        assert!(input.held().has_key(4));
        assert!(input.held().has_button(PointerButton::Left));
        assert_eq!(
            api.handoff(&original.id, &replacement.id, &api.origin)
                .await,
            StatusCode::NO_CONTENT
        );
        assert!(input.held().is_empty());
        assert_eq!(api.handoff_list().await["handoffs"], json!([]));
        assert_eq!(
            api.focus_status(&original).await["setup"]["owns_input"],
            false
        );
        assert_eq!(
            api.focus_status(&replacement).await["setup"]["owns_input"],
            true
        );
        probe_input(&mut old, button, false).await;
        assert_setup_effects(&api.focus_status(&original).await, &original, false);
        assert_setup_effects(&api.focus_status(&replacement).await, &replacement, false);
        probe_input(&mut new, key.clone(), true).await;
        assert_setup_effects(&api.focus_status(&replacement).await, &replacement, true);
        assert!(input.events().ends_with(&[InputEvent::ReleaseAll, key]));
        assert_eq!(
            api.admit('3', Some(&replacement.id)).await.status(),
            StatusCode::CONFLICT
        );
        // Both connections have already decoded a picture. Here only require
        // that the original still carries video after giving up focus.
        wait_for_video(&mut old).await;
        old.close().await.unwrap();
        while !backend
            .get_session(&original.id)
            .unwrap()
            .state
            .is_terminal()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(input.held().has_key(4));

        // Losing the current owner before cutover only releases input. Its
        // already prepared successor is still a viewer and cannot take over.
        let successor = admitted(api.admit('3', Some(&replacement.id)).await).await;
        api.approve(&successor).await;
        let mut waiting = connect(api.start(&successor).await, fingerprint).await;
        new.close().await.unwrap();
        while !backend
            .get_session(&replacement.id)
            .unwrap()
            .state
            .is_terminal()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(input.held().is_empty());
        assert_eq!(
            api.handoff(&replacement.id, &successor.id, &api.origin)
                .await,
            StatusCode::CONFLICT
        );
        probe_input(
            &mut waiting,
            InputEvent::Button {
                button: PointerButton::Left,
                down: true,
            },
            false,
        )
        .await;
    })
    .await
    .unwrap();
}
