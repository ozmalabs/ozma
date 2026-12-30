// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Controller Setup → node admission → WebTransport → disconnect → fresh Setup.
//! Run with controller test dependencies on PATH (see docs/matrix-lessons/first-session.md).
#![cfg(feature = "webtransport")]

use std::{
    net::Ipv4Addr,
    net::SocketAddr,
    process::Stdio,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ozma_api::NodeBackend;
use ozma_auth::ConsentPolicy;
use ozma_capture::{CaptureProvider, CaptureRegistry};
use ozma_client_core::VideoAssembler;
use ozma_decode::{DecodeMeta, H264Decoder, VideoDecoder};
use ozma_input::{FakeInputSink, InputSink};
use ozma_node::{backend::SessionBackend, transport};
use ozma_protocol::{
    ApiError, CaptureCapability, CaptureKind, ControlMessage, EncoderBackend, EndReason,
    InputEvent, NodeCapabilities, Permission, PermissionSet, PointerButton, SessionOffer,
    WireFormat, CURRENT_PROTOCOL_VERSION,
};
use ozma_transport::{
    ChannelId, ChannelMap, CloseReason, SessionTransport, TransportEvent, WebTransportClient,
    WebTransportSession,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    time::{sleep, timeout},
};

// As in setup_handoff, present a deterministic source through the X11 provider interface.
struct FixtureCapture;

impl CaptureProvider for FixtureCapture {
    fn kind(&self) -> CaptureKind {
        CaptureKind::X11
    }

    fn enumerate(&self) -> Result<Vec<CaptureCapability>, ApiError> {
        let mut source = NodeCapabilities::fake("fixture").capture.remove(0);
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

async fn send(peer: &WebTransportSession, message: ControlMessage) {
    peer.send(
        ChannelId::CONTROL,
        serde_json::to_vec(&message).unwrap().into(),
    )
    .await
    .unwrap();
}

async fn picture(peer: &mut WebTransportSession) {
    let mut assembler = VideoAssembler::default();
    let mut decoder = H264Decoder::new().unwrap();
    loop {
        match peer.recv().await {
            TransportEvent::Payload {
                channel: ChannelId::CONTROL,
                payload,
            } => match serde_json::from_slice(&payload).unwrap() {
                ControlMessage::HelloAck { .. } => {
                    send(peer, ControlMessage::KeyframeRequest { track: None }).await
                }
                ControlMessage::Error { error } => panic!("control error: {:?}", error.code),
                _ => {}
            },
            TransportEvent::Datagram {
                channel: ChannelId::VIDEO,
                payload,
            } => {
                if let Some(frame) = assembler
                    .push(&payload)
                    .unwrap()
                    .filter(|frame| frame.keyframe)
                {
                    let meta = DecodeMeta::new(0, frame.sequence, true);
                    if let Some(image) = decoder.decode(&frame.data, meta).await.unwrap() {
                        assert_eq!((image.width, image.height), (640, 480));
                        return;
                    }
                }
            }
            TransportEvent::Closed { reason } => panic!("{reason:?}"),
            TransportEvent::Error { error } => panic!("transport error: {:?}", error.code),
            _ => {}
        }
    }
}

#[tokio::test]
#[ignore = "requires Python controller test environment"]
async fn normal_setup_recovery() {
    timeout(Duration::from_secs(60), run()).await.unwrap();
}

async fn fixture() -> (Arc<SessionBackend>, Arc<FakeInputSink>, u16, [u8; 32]) {
    let sink = Arc::new(FakeInputSink::new());
    let mut caps = NodeCapabilities::fake("fake-token-node._ozma._udp.local.");
    caps.encode[0].backend = EncoderBackend::Software;
    caps.budget.max_sessions = 1;
    let backend = Arc::new(
        SessionBackend::new(caps, ConsentPolicy::default())
            .with_capture_registry(CaptureRegistry::new().with(FixtureCapture))
            .with_input_sink(sink.clone()),
    );
    let local = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let quic = transport::QuicRuntime::bind_on(local).unwrap();
    backend.configure_transport(quic.endpoint(), quic.fingerprint());
    let web = transport::WebTransportRuntime::bind_on(local).unwrap();
    backend.configure_webtransport_with_certificate(
        web.endpoint(),
        web.fingerprint(),
        web.certificate_der(),
    );
    let fingerprint = web.certificate_sha256();
    tokio::spawn(transport::run(quic, backend.clone()));
    tokio::spawn(transport::run_webtransport(web, backend.clone()));
    let listener = tokio::net::TcpListener::bind(local).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    // The node binary mounts this metadata endpoint separately from ozma_api.
    let info = backend.webtransport_info().unwrap();
    let router =
        ozma_api::router_with_token(backend.clone(), Some("test-node-secret-token".into())).route(
            "/api/v1/webtransport",
            axum::routing::get(move || async move { axum::Json(info) }),
        );
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    (backend, sink, port, fingerprint)
}

async fn connect(offer: SessionOffer, fingerprint: [u8; 32]) -> WebTransportSession {
    let descriptor = &offer.transports[0];
    assert_eq!(descriptor.alpn.as_deref(), Some("h3"));
    let mut peer = WebTransportClient::connect(
        descriptor.endpoint.as_deref().unwrap(),
        fingerprint,
        ChannelMap::default_session(),
    )
    .await
    .unwrap_or_else(|_| panic!("WebTransport connection failed"));
    send(
        &peer,
        ControlMessage::Hello {
            session_id: offer.session_id,
            token: offer.token,
            wire_formats: vec![WireFormat::Json],
            protocol: Some(CURRENT_PROTOCOL_VERSION),
            display: None,
        },
    )
    .await;
    picture(&mut peer).await;
    peer
}

async fn run() {
    let (backend, sink, port, fingerprint) = fixture().await;
    let mut previous = None;
    for _ in 0..2 {
        let controller = tokio::process::Command::new("python3")
            .arg("tests/support/setup_controller.py")
            .arg(port.to_string())
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert!(
            controller.status.success(),
            "{}",
            String::from_utf8_lossy(&controller.stderr)
        );
        let offer: SessionOffer = serde_json::from_slice(&controller.stdout).unwrap();
        let id = offer.session_id.clone();
        assert_ne!(previous.as_ref(), Some(&id));
        let peer = connect(offer, fingerprint).await;
        for event in [
            InputEvent::Key {
                code: 4,
                down: true,
                modifiers: Default::default(),
            },
            InputEvent::Button {
                button: PointerButton::Left,
                down: true,
            },
        ] {
            send(&peer, ControlMessage::Input { event }).await;
        }
        while !sink.held().has_key(4) || !sink.held().has_button(PointerButton::Left) {
            sleep(Duration::from_millis(5)).await;
        }
        // No key-up, button-up, ReleaseAll or HTTP stop from this peer.
        peer.close().await.unwrap();
        while !backend.get_session(&id).unwrap().state.is_terminal() || !sink.held().is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
        assert!(sink.events().ends_with(&[InputEvent::ReleaseAll]));
        let status = backend
            .setup_feedback(&backend.get_session(&id).unwrap())
            .unwrap();
        assert_eq!(status["owns_input"], false);
        previous = Some(id);
    }
}

#[tokio::test]
#[ignore = "requires Python controller test environment"]
async fn federated_view_only_setup_cutoff() {
    federated_cutoff(&["withdraw", "replace", "expire"]).await;
}

#[tokio::test]
#[ignore = "requires Python controller test environment"]
async fn federated_controller_loss_cutoff() {
    federated_cutoff(&["controller_loss"]).await;
}

async fn federated_cutoff(actions: &[&str]) {
    let (backend, sink, port, fingerprint) = fixture().await;
    let mut ids = std::collections::HashSet::new();
    for &action in actions {
        timeout(Duration::from_secs(30), async {
            // Keep the offer and any controller diagnostics containing credentials private.
            let mut controller = tokio::process::Command::new("python3")
                .arg("tests/support/federated_setup.py")
                .arg(port.to_string())
                .arg(action)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut lines = BufReader::new(controller.stdout.take().unwrap()).lines();
            let line =
                lines.next_line().await.unwrap().unwrap_or_else(|| {
                    panic!("{action}: controller exited before sending an offer")
                });
            let offer: SessionOffer = serde_json::from_str(&line)
                .unwrap_or_else(|_| panic!("{action}: invalid session offer"));
            let id = offer.session_id.clone();
            assert!(ids.insert(id.clone()), "{action}: reused session ID");
            let mut peer = connect(offer, fingerprint).await;
            let session = backend.get_session(&id).unwrap();
            assert!(session.state.is_active());
            assert!(session.permissions.contains(Permission::View));
            assert!(session
                .permissions
                .is_subset_of(&PermissionSet::view_only()));
            assert_eq!(
                backend.setup_feedback(&session).unwrap()["owns_input"],
                false
            );
            assert!(sink.held().is_empty());
            assert!(sink
                .events()
                .iter()
                .all(|e| matches!(e, InputEvent::ReleaseAll)));

            let mut stdin = controller.stdin.take().unwrap();
            stdin.write_all(b"decoded\n").await.unwrap();
            stdin.flush().await.unwrap();
            // The node truncates creation time to whole epoch seconds.
            let expiry =
                UNIX_EPOCH + Duration::from_secs(session.created_at + session.spec.ttl_seconds);
            let controller_loss = action == "controller_loss";
            let close_budget = if controller_loss {
                assert_eq!(session.spec.ttl_seconds, 8);
                let status = controller.wait().await.unwrap();
                assert!(status.success(), "controller exited with {status}");
                assert!(SystemTime::now() < expiry, "controller outlived Setup");
                assert!(lines.next_line().await.unwrap().is_none());

                // A live stream need never have a 2 ms gap. Wait for a node
                // round trip after controller exit, then request a fresh keyframe.
                send(&peer, ControlMessage::Ping { nonce: 51 }).await;
                loop {
                    match peer.recv().await {
                        TransportEvent::Payload {
                            channel: ChannelId::CONTROL,
                            payload,
                        } if matches!(
                            serde_json::from_slice(&payload),
                            Ok(ControlMessage::Pong { nonce: 51 })
                        ) =>
                        {
                            break
                        }
                        TransportEvent::Closed { .. } | TransportEvent::Error { .. } => {
                            panic!("transport ended before post-controller heartbeat")
                        }
                        _ => {}
                    }
                }
                send(&peer, ControlMessage::KeyframeRequest { track: None }).await;
                picture(&mut peer).await;
                assert!(backend.get_session(&id).unwrap().state.is_active());
                expiry
                    .duration_since(SystemTime::now())
                    .expect("no fresh video before expiry")
                    + Duration::from_secs(2)
            } else {
                assert!(
                    lines.next_line().await.unwrap().as_deref() == Some("stopped"),
                    "{action}: controller did not confirm stop"
                );
                Duration::from_secs(5)
            };
            timeout(close_budget, async {
                // Observe autonomous closure without polling the node for expiry.
                if !controller_loss {
                    while !backend.get_session(&id).unwrap().state.is_terminal() {
                        sleep(Duration::from_millis(5)).await;
                    }
                }
                // Drain already queued frames. Only the remote side may close this peer.
                loop {
                    match peer.recv().await {
                        TransportEvent::Closed { reason } => {
                            // A dropped connection can wake either the stream or datagram reader.
                            assert!(
                                matches!(
                                    reason,
                                    CloseReason::PeerClosed | CloseReason::TransportError
                                ),
                                "{action}: unexpected close: {reason:?}"
                            );
                            break;
                        }
                        TransportEvent::Error { error } => {
                            panic!("{action}: transport error: {:?}", error.code)
                        }
                        _ => {}
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{action}: node or WebTransport remained active"));
            if controller_loss {
                assert!(
                    SystemTime::now() >= expiry,
                    "stream closed before Setup expiry"
                );
                let ended = backend.get_session(&id).unwrap();
                assert!(ended.state.is_terminal());
                assert_eq!(ended.end_reason, Some(EndReason::IdleTimeout));
                assert!(
                    backend.start_session(&id).is_err(),
                    "expired session restarted"
                );
                let retried = backend.get_session(&id).unwrap();
                assert!(retried.state.is_terminal());
                assert_eq!(retried.end_reason, ended.end_reason);
            }
            let received = peer.metrics().datagrams_received;
            sleep(Duration::from_millis(200)).await;
            assert_eq!(peer.metrics().datagrams_received, received);
            assert!(sink.held().is_empty());
            assert!(sink
                .events()
                .iter()
                .all(|e| matches!(e, InputEvent::ReleaseAll)));
            if !controller_loss {
                let status = controller.wait().await.unwrap();
                assert!(
                    status.success(),
                    "{action}: controller exited with {status}"
                );
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{action}: federated Setup timed out"));
    }
}
