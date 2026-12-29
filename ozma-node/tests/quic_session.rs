// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! M1 native-session acceptance over a real QUIC connection.
//!
//! This exercises the node-side contract end to end with the fake media
//! pipeline: token verification, Hello/HelloAck, a video datagram, and input
//! authorization. A view-only session must reject input.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ozma_api::NodeBackend;
use ozma_auth::{ConsentPolicy, MachineClass};
use ozma_node::backend::SessionBackend;
use ozma_node::transport::QuicRuntime;
use ozma_protocol::CURRENT_PROTOCOL_VERSION;
use ozma_protocol::{
    ChannelKind, ClientId, ControlMessage, InputEvent, KeyModifiers, NodeCapabilities, Permission,
    PermissionSet, PointerButton, PointerMode, SessionEvent, SessionSpec, TrackId, TrackKind,
    TrackSpec, WireFormat,
};
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicTransport, SessionTransport, TransportEvent,
};
use tokio::time::timeout;

const STEP_TIMEOUT: Duration = Duration::from_secs(10);

fn backend() -> Arc<SessionBackend> {
    Arc::new(SessionBackend::new(
        NodeCapabilities::fake("quic-test"),
        ConsentPolicy::for_machine(MachineClass::Server),
    ))
}

fn session_spec(control: bool) -> SessionSpec {
    SessionSpec {
        client_id: ClientId::new("client-1"),
        principal: "alice".into(),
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
        input: if control {
            ozma_protocol::InputSpec {
                keyboard: true,
                pointer: PointerMode::Absolute,
                ..Default::default()
            }
        } else {
            Default::default()
        },
        privacy: Default::default(),
        transport: Default::default(),
        quality: None,
        ttl_seconds: 60,
    }
}

async fn wait_for_payload(client: &mut QuicTransport, channel: ChannelId, reliable: bool) -> Bytes {
    timeout(STEP_TIMEOUT, async {
        loop {
            match client.recv().await {
                TransportEvent::Payload {
                    channel: got,
                    payload,
                } if got == channel && reliable => {
                    return payload;
                }
                TransportEvent::Datagram {
                    channel: got,
                    payload,
                } if got == channel && !reliable => {
                    return payload;
                }
                TransportEvent::Closed { reason } => {
                    panic!("transport closed while waiting for channel {channel}: {reason:?}")
                }
                TransportEvent::Error { error } => panic!("transport error: {error}"),
                _ => continue,
            }
        }
    })
    .await
    .expect("timed out waiting for payload")
}

async fn next_control(client: &mut QuicTransport) -> ControlMessage {
    next_control_with(client, WireFormat::Json).await
}

async fn next_control_with(client: &mut QuicTransport, wire_format: WireFormat) -> ControlMessage {
    loop {
        let payload = wait_for_payload(client, ChannelId::CONTROL, true).await;
        let message =
            ozma_protocol_convert::decode(wire_format, &payload).unwrap_or_else(|error| {
                panic!(
                    "control payload is not valid {}: {}",
                    wire_format.wire_name(),
                    error.message
                )
            });
        if matches!(message, ControlMessage::Event { .. }) {
            continue;
        }
        return message;
    }
}

async fn connect(
    backend: &Arc<SessionBackend>,
    permissions: PermissionSet,
    session_spec: SessionSpec,
) -> (
    QuicTransport,
    ozma_protocol::Session,
    ozma_protocol::SessionOffer,
) {
    let runtime = QuicRuntime::bind_on(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    let addr = runtime.local_addr();
    let certificate = runtime.certificate_der().to_vec();
    backend.configure_transport(runtime.endpoint(), runtime.fingerprint());

    let server = backend.clone();
    tokio::spawn(async move {
        let _ = ozma_node::transport::run(runtime, server).await;
    });

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let session = backend
        .manager()
        .create(session_spec, permissions, now)
        .unwrap();
    let session = backend.start_session(&session.id).unwrap();
    let offer = backend.session_offer(&session).unwrap();

    let client = QuicClient::connect(
        addr,
        "localhost",
        certificate,
        ChannelMap::default_session(),
    )
    .await
    .expect("QUIC client connect");

    (client, session, offer)
}

struct TestSceneProducer;

#[tokio::test]
async fn lifecycle_events_follow_the_connected_session_only() {
    let backend = backend();
    let view = PermissionSet::from_iter([Permission::View]);
    let (mut client, session, offer) = connect(&backend, view.clone(), session_spec(false)).await;
    let hello = ControlMessage::Hello {
        session_id: session.id.clone(),
        token: offer.token,
        wire_formats: vec![WireFormat::Json],
        protocol: Some(CURRENT_PROTOCOL_VERSION),
        display: None,
    };
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&hello).unwrap()),
        )
        .await
        .unwrap();
    assert!(matches!(
        next_control(&mut client).await,
        ControlMessage::HelloAck { .. }
    ));
    wait_for_payload(
        &mut client,
        ChannelMap::default_session()
            .channel_for_kind(ChannelKind::Video)
            .unwrap(),
        false,
    )
    .await;
    let other = backend
        .manager()
        .create(session_spec(false), view, session.created_at)
        .unwrap();
    backend.start_session(&other.id).unwrap();
    backend.manager().degrade(&session.id).unwrap();
    // The manager delivers these events in order. The local state change
    // is a positive barrier, so no timeout is interpreted as a pass.
    timeout(STEP_TIMEOUT, async {
        loop {
            let payload = wait_for_payload(&mut client, ChannelId::CONTROL, true).await;
            if let ControlMessage::Event { event } =
                ozma_protocol_convert::decode(WireFormat::Json, &payload).unwrap()
            {
                assert_eq!(event.session_id(), &session.id);
                if matches!(
                    event,
                    SessionEvent::StateChanged {
                        state: ozma_protocol::SessionState::Degraded,
                        ..
                    }
                ) {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
}

impl ozma_node::backend::SceneProducer for TestSceneProducer {
    fn updates(&self, _: &ozma_protocol::Session) -> Vec<ozma_node::backend::SceneUpdate> {
        use ozma_node::backend::SceneUpdate;
        use ozma_protocol::scene::{ImagePlacement, ImageResource, SceneCommit};

        let placement = |revision, y| SceneCommit {
            revision,
            images: vec![ImagePlacement {
                node_id: 1,
                resource_id: 7,
                x: 20,
                y,
                width: 320,
                height: 180,
            }],
        };
        vec![SceneUpdate {
            resource: Some(
                ImageResource {
                    id: 7,
                    png: b"\x89PNG\r\n\x1a\nfixture",
                }
                .encode(),
            ),
            commit: placement(1, 40),
        }]
    }

    fn updates_since(
        &self,
        _: &ozma_protocol::Session,
        revision: u64,
    ) -> Vec<ozma_node::backend::SceneUpdate> {
        use ozma_node::backend::SceneUpdate;
        use ozma_protocol::scene::{ImagePlacement, SceneCommit};
        if revision == 1 {
            vec![SceneUpdate {
                resource: None,
                commit: SceneCommit {
                    revision: 2,
                    images: vec![ImagePlacement {
                        node_id: 1,
                        resource_id: 7,
                        x: 20,
                        y: 10,
                        width: 320,
                        height: 180,
                    }],
                },
            }]
        } else {
            Vec::new()
        }
    }
}

#[tokio::test]
async fn native_quic_session_authenticates_and_streams_video() {
    let backend = Arc::new(
        SessionBackend::new(
            NodeCapabilities::fake("quic-test"),
            ConsentPolicy::for_machine(MachineClass::Server),
        )
        .with_scene_producer(Arc::new(TestSceneProducer)),
    );
    let permissions =
        PermissionSet::from_iter([Permission::View, Permission::Control, Permission::Audio]);
    let mut events = backend.manager().subscribe();
    let spec = session_spec(true);
    let (mut client, session, offer) = connect(&backend, permissions, spec).await;

    let hello = ControlMessage::Hello {
        session_id: session.id.clone(),
        token: offer.token.clone(),
        wire_formats: vec![WireFormat::Json],
        protocol: Some(CURRENT_PROTOCOL_VERSION),
        display: Some(ozma_protocol::scene::DisplayCapabilities {
            scene_versions: vec![1],
            ..Default::default()
        }),
    };
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&hello).unwrap()),
        )
        .await
        .unwrap();

    let ack = next_control(&mut client).await;
    match ack {
        ControlMessage::HelloAck {
            session: acknowledged,
            wire_format,
            protocol,
            display,
        } => {
            let Some(ozma_protocol::scene::DisplayProfile::Scene {
                version,
                initial_scene,
            }) = display
            else {
                panic!("expected a scene profile");
            };
            assert_eq!(wire_format, WireFormat::Json);
            assert_eq!(protocol, Some(CURRENT_PROTOCOL_VERSION));
            assert_eq!(version, 1);
            assert_eq!(initial_scene.revision, 0);
            assert_eq!(initial_scene.full_display.channel, ChannelId::VIDEO.raw());
            assert_eq!(acknowledged.id, session.id);
        }
        other => panic!("expected HelloAck, got {other:?}"),
    }

    for expected in [1, 2] {
        let ControlMessage::SceneCommit { commit } = next_control(&mut client).await else {
            panic!("expected a scene commit");
        };
        assert_eq!(commit.revision, expected);
        assert_eq!(commit.images[0].resource_id, 7);
    }
    let resource = timeout(STEP_TIMEOUT, client.recv_resource())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ozma_protocol::scene::ImageResource::decode(&resource)
            .unwrap()
            .id,
        7
    );

    let video = wait_for_payload(&mut client, ChannelId::VIDEO, false).await;
    assert!(!video.is_empty(), "fake video datagram must not be empty");

    let input = ControlMessage::Input {
        event: InputEvent::Key {
            code: 0x04,
            down: true,
            modifiers: KeyModifiers::new(0),
        },
    };
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&input).unwrap()),
        )
        .await
        .unwrap();
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&ControlMessage::Ping { nonce: 7 }).unwrap()),
        )
        .await
        .unwrap();
    let pong = next_control(&mut client).await;
    assert_eq!(pong, ControlMessage::Pong { nonce: 7 });
    assert!(
        backend.input_sink().held().keys.contains(&0x04),
        "the key down must reach the node input sink"
    );

    client.close().await.unwrap();

    let released = timeout(Duration::from_secs(3), async {
        loop {
            match events.recv().await {
                Ok(SessionEvent::InputReleased { session_id, .. }) if session_id == session.id => {
                    return true;
                }
                Ok(_) => continue,
                Err(_) => return false,
            }
        }
    })
    .await
    .expect("timed out waiting for input release on disconnect");
    assert!(released);
    assert!(
        backend.input_sink().held().keys.is_empty(),
        "disconnect must release held keys in the sink"
    );
}

#[tokio::test]
async fn a_legacy_hello_without_a_protocol_field_is_accepted() {
    let backend = backend();
    let permissions = PermissionSet::from_iter([Permission::View]);
    let (mut client, session, offer) = connect(&backend, permissions, session_spec(false)).await;

    let hello = ControlMessage::Hello {
        session_id: session.id.clone(),
        token: offer.token.clone(),
        wire_formats: vec![WireFormat::Json],
        protocol: None,
        display: None,
    };
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&hello).unwrap()),
        )
        .await
        .unwrap();

    match next_control(&mut client).await {
        ControlMessage::HelloAck { protocol, .. } => {
            assert_eq!(protocol, Some(ozma_protocol::ProtocolVersion::legacy()))
        }
        other => panic!("expected a HelloAck for a legacy peer, got {other:?}"),
    }
}

#[tokio::test]
async fn protobuf_negotiation_uses_the_control_codec() {
    let backend = backend();
    let permissions = PermissionSet::from_iter([Permission::View, Permission::Control]);
    let (mut client, session, offer) = connect(&backend, permissions, session_spec(true)).await;

    let hello = ControlMessage::Hello {
        session_id: session.id.clone(),
        token: offer.token.clone(),
        wire_formats: vec![WireFormat::Protobuf],
        protocol: Some(CURRENT_PROTOCOL_VERSION),
        display: None,
    };
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&hello).unwrap()),
        )
        .await
        .unwrap();

    // HelloAck is always JSON and selects protobuf for everything after it.
    match next_control(&mut client).await {
        ControlMessage::HelloAck { wire_format, .. } => {
            assert_eq!(wire_format, WireFormat::Protobuf)
        }
        other => panic!("expected a JSON HelloAck, got {other:?}"),
    }

    // A JSON frame after negotiation is rejected by the node on the selected
    // codec; there is no silent JSON fallback.
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&ControlMessage::Ping { nonce: 1 }).unwrap()),
        )
        .await
        .unwrap();
    match next_control_with(&mut client, WireFormat::Protobuf).await {
        ControlMessage::Error { error } => {
            assert_eq!(error.code, ozma_protocol::error::codes::INVALID_REQUEST)
        }
        other => panic!("expected a protobuf invalid_request error, got {other:?}"),
    }

    // Protobuf control works in both directions.
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(
                ozma_protocol_convert::encode(
                    WireFormat::Protobuf,
                    &ControlMessage::Ping { nonce: 9 },
                )
                .unwrap(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        next_control_with(&mut client, WireFormat::Protobuf).await,
        ControlMessage::Pong { nonce: 9 }
    );

    let input = ControlMessage::Input {
        event: InputEvent::Key {
            code: 0x04,
            down: true,
            modifiers: KeyModifiers::new(0),
        },
    };
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(ozma_protocol_convert::encode(WireFormat::Protobuf, &input).unwrap()),
        )
        .await
        .unwrap();
    timeout(STEP_TIMEOUT, async {
        loop {
            if backend.input_sink().held().has_key(0x04) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the protobuf input event must reach the node input sink");

    client.close().await.unwrap();
}

#[tokio::test]
async fn json_only_client_still_completes_a_session() {
    let backend = backend();
    let permissions = PermissionSet::from_iter([Permission::View]);
    let (mut client, session, offer) = connect(&backend, permissions, session_spec(false)).await;

    let hello = ControlMessage::Hello {
        session_id: session.id.clone(),
        token: offer.token,
        wire_formats: vec![WireFormat::Json],
        protocol: Some(CURRENT_PROTOCOL_VERSION),
        display: None,
    };
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&hello).unwrap()),
        )
        .await
        .unwrap();

    match next_control(&mut client).await {
        ControlMessage::HelloAck { wire_format, .. } => {
            assert_eq!(wire_format, WireFormat::Json)
        }
        other => panic!("expected a JSON HelloAck, got {other:?}"),
    }

    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&ControlMessage::Ping { nonce: 3 }).unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(
        next_control(&mut client).await,
        ControlMessage::Pong { nonce: 3 }
    );

    client.close().await.unwrap();
}

#[tokio::test]
async fn view_only_session_rejects_input() {
    let backend = backend();
    let permissions = PermissionSet::from_iter([Permission::View]);
    let (mut client, session, offer) = connect(&backend, permissions, session_spec(false)).await;

    let hello = ControlMessage::Hello {
        session_id: session.id.clone(),
        token: offer.token,
        wire_formats: vec![WireFormat::Json],
        protocol: Some(CURRENT_PROTOCOL_VERSION),
        display: None,
    };
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&hello).unwrap()),
        )
        .await
        .unwrap();
    let ack = next_control(&mut client).await;
    assert!(matches!(
        ack,
        ControlMessage::HelloAck { display: None, .. }
    ));

    let input = ControlMessage::Input {
        event: InputEvent::Button {
            button: PointerButton::Left,
            down: true,
        },
    };
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&input).unwrap()),
        )
        .await
        .unwrap();

    let error = next_control(&mut client).await;
    match error {
        ControlMessage::Error { error } => {
            assert_eq!(error.code, ozma_protocol::error::codes::FORBIDDEN);
        }
        other => panic!("expected an input error, got {other:?}"),
    }

    client.close().await.unwrap();
}

#[tokio::test]
async fn protobuf_scene_snapshot_travels_on_the_display_channel() {
    use ozma_display_protocol::{scene_convert, DisplayMessage};

    let backend = Arc::new(
        SessionBackend::new(
            NodeCapabilities::fake("quic-test"),
            ConsentPolicy::for_machine(MachineClass::Server),
        )
        .with_scene_producer(Arc::new(TestSceneProducer)),
    );
    let permissions = PermissionSet::from_iter([Permission::View]);
    let (mut client, session, offer) = connect(&backend, permissions, session_spec(false)).await;

    // Resolve the Display channel from the negotiated map rather than assuming
    // the conventional id.
    let display = client
        .channel_map()
        .channel_for_kind(ChannelKind::Display)
        .expect("the session channel map includes Display");

    let hello = ControlMessage::Hello {
        session_id: session.id.clone(),
        token: offer.token.clone(),
        wire_formats: vec![WireFormat::Protobuf, WireFormat::Json],
        protocol: Some(CURRENT_PROTOCOL_VERSION),
        display: Some(ozma_protocol::scene::DisplayCapabilities {
            scene_versions: vec![1],
            ..Default::default()
        }),
    };
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&hello).unwrap()),
        )
        .await
        .unwrap();

    match next_control(&mut client).await {
        ControlMessage::HelloAck {
            wire_format,
            display: Some(ozma_protocol::scene::DisplayProfile::Scene { .. }),
            ..
        } => assert_eq!(wire_format, WireFormat::Protobuf),
        other => panic!("expected a protobuf HelloAck with a scene profile, got {other:?}"),
    }

    let payload = wait_for_payload(&mut client, display, true).await;
    let DisplayMessage::SceneSnapshot(snapshot) = DisplayMessage::decode(&payload).unwrap() else {
        panic!("expected a SceneSnapshot on the Display channel");
    };
    assert_eq!(snapshot.revision, 1);
    let commit = scene_convert::scene_commit_from_proto(&snapshot).unwrap();
    assert_eq!(commit.revision, 1);
    assert_eq!(commit.images[0].resource_id, 7);
    assert_eq!(commit.images[0].y, 40);

    client.close().await.unwrap();
}

#[tokio::test]
async fn scene_resources_and_placement_commits_travel_independently() {
    use ozma_protocol::scene::{
        CommitStatus, ImagePlacement, ImageResource, SceneCommit, SceneReceiver, SceneSnapshot,
        VideoSurface,
    };
    use ozma_transport::QuicServer;

    let server = QuicServer::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    let addr = server.local_addr().unwrap();
    let certificate = server.certificate_der().to_vec();
    // A signature-bearing fixture. The wire test does not decode pixels.
    let png = b"\x89PNG\r\n\x1a\nfixture payload";
    let revision = |revision, y| SceneCommit {
        revision,
        images: vec![ImagePlacement {
            node_id: 1,
            resource_id: 42,
            x: 20,
            y,
            width: 320,
            height: 180,
        }],
    };

    timeout(STEP_TIMEOUT, async {
        let producer = tokio::spawn(async move {
            let server = server.accept().await.unwrap();
            let mut server = server;
            let _ = server.recv().await;
            for (number, y) in [(1, 40), (2, 10)] {
                let message = ControlMessage::SceneCommit {
                    commit: revision(number, y),
                };
                let payload = Bytes::from(serde_json::to_vec(&message).unwrap());
                server.send(ChannelId::CONTROL, payload).await.unwrap();
            }
            server
                .send_resource(Bytes::from(ImageResource { id: 42, png }.encode()))
                .await
                .unwrap();
            let _ = server.recv().await;
            server
                .send(ChannelId::VIDEO, Bytes::from_static(b"video"))
                .await
                .unwrap();
            server
        });

        let mut client = QuicClient::connect(
            addr,
            "localhost",
            certificate,
            ChannelMap::default_session(),
        )
        .await
        .unwrap();
        // Opening the control stream requires a first write before the server
        // can accept the connection. Resource streams are independent of it.
        client
            .send(ChannelId::CONTROL, Bytes::from_static(b"ready"))
            .await
            .unwrap();

        let ControlMessage::SceneCommit { commit: first } = next_control(&mut client).await else {
            panic!("expected the initial placement");
        };
        let mut receiver = SceneReceiver::new(
            SceneSnapshot {
                revision: 0,
                full_display: VideoSurface {
                    id: 1,
                    channel: ChannelId::VIDEO.raw(),
                },
            },
            png.len(),
        );
        assert_eq!(
            receiver.receive_commit(first),
            CommitStatus::WaitingForResources
        );
        assert_eq!(receiver.presented().revision, 0);

        let payload = client.recv_resource().await.unwrap();
        assert!(receiver.receive_resource(&payload).unwrap());
        assert_eq!(receiver.image(42), Some(png.as_slice()));
        assert_eq!(receiver.presented(), &revision(1, 40));

        let ControlMessage::SceneCommit { commit: scrolled } = next_control(&mut client).await
        else {
            panic!("expected the scrolled placement");
        };
        assert_eq!(receiver.receive_commit(scrolled), CommitStatus::Presented);
        assert_eq!(receiver.presented(), &revision(2, 10));

        client
            .send(ChannelId::CONTROL, Bytes::from_static(b"presented"))
            .await
            .unwrap();
        assert_eq!(
            wait_for_payload(&mut client, ChannelId::VIDEO, false).await,
            b"video"[..]
        );
        let _server = producer.await.unwrap();
    })
    .await
    .expect("scene transport timed out");
}

fn test_relay_config(
    server: &ozma_turn::test_server::TestTurnServer,
    turn: ozma_turn::TurnConfig,
) -> ozma_transport::TurnRelayConfig {
    ozma_transport::TurnRelayConfig {
        server: server.turn_server(ozma_turn::TurnTransport::Udp),
        credentials: ozma_turn::TurnCredentials::new("test-user", "test-password"),
        turn,
        permission_ips: Vec::new(),
    }
}

#[tokio::test]
async fn session_flow_completes_over_a_turn_relay_candidate() {
    use ozma_protocol::{TransportCandidateKind, TransportMode};

    let turn = ozma_turn::test_server::TestTurnServer::start_udp_with(
        ozma_turn::test_server::TestServerConfig::default(),
    )
    .await;
    let relay = test_relay_config(
        &turn,
        ozma_turn::TurnConfig::default()
            .with_request_timeout(Duration::from_millis(500))
            .with_request_retries(1),
    );
    let runtime =
        QuicRuntime::bind_with_relay(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), Some(&relay))
            .await
            .expect("bind the direct and relay listeners");
    let certificate = runtime.certificate_der().to_vec();
    let relay_candidate = runtime
        .relay_candidate()
        .expect("a successful allocation yields a relay candidate");
    assert_eq!(relay_candidate.kind, TransportCandidateKind::Relay);
    assert_eq!(relay_candidate.mode, TransportMode::Quic);
    assert!(relay_candidate.relay.is_some());
    let debug = format!("{relay_candidate:?}");
    assert!(
        !debug.contains("test-password"),
        "credentials must be redacted"
    );

    let backend_handle = backend();
    backend_handle.configure_transport_with_certificate(
        runtime.endpoint(),
        runtime.fingerprint(),
        runtime.certificate_der(),
    );
    backend_handle.configure_relay_candidate(relay_candidate);
    let server_backend = backend_handle.clone();
    tokio::spawn(async move {
        let _ = ozma_node::transport::run(runtime, server_backend).await;
    });

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let session = backend_handle
        .manager()
        .create(
            session_spec(true),
            PermissionSet::from_iter([Permission::View, Permission::Control]),
            now,
        )
        .unwrap();
    let session = backend_handle.start_session(&session.id).unwrap();
    let mut offer = backend_handle.session_offer(&session).unwrap();
    assert!(
        offer.candidates.iter().any(|candidate| {
            candidate.kind == TransportCandidateKind::Relay && candidate.relay.is_some()
        }),
        "the session offer must carry the relay candidate"
    );
    let offer_debug = format!("{offer:?}");
    assert!(
        !offer_debug.contains("test-password"),
        "offer Debug must redact relay credentials"
    );

    // Remove direct candidates so the client is forced through the relay.
    offer
        .candidates
        .retain(|candidate| candidate.kind == TransportCandidateKind::Relay);
    for transport in &mut offer.transports {
        transport.candidates.clear();
    }

    let mut client = ozma_client::NativeSessionClient::connect_with_config(
        &offer,
        &certificate,
        ozma_client::NativeClientConfig::default(),
    )
    .await
    .expect("the session must connect through the TURN relay");
    assert!(client.state().is_some());
    let (to_peer, to_client) = turn.stats().relayed();
    assert!(
        to_peer > 0 && to_client > 0,
        "session traffic used the relay"
    );
    client.close().await.unwrap();
}

#[tokio::test]
async fn relay_candidate_is_absent_without_a_successful_allocation() {
    let unreachable = ozma_transport::TurnRelayConfig {
        server: ozma_turn::TurnServer {
            host: "127.0.0.1".to_owned(),
            port: 1,
            transport: ozma_turn::TurnTransport::Udp,
        },
        credentials: ozma_turn::TurnCredentials::new("test-user", "test-password"),
        turn: ozma_turn::TurnConfig::default()
            .with_request_timeout(Duration::from_millis(100))
            .with_request_retries(0),
        permission_ips: Vec::new(),
    };
    let runtime = QuicRuntime::bind_with_relay(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        Some(&unreachable),
    )
    .await
    .expect("a failed relay allocation leaves the node direct-only");
    assert!(
        runtime.relay_candidate().is_none(),
        "no relay candidate may be fabricated after a failed allocation"
    );
    assert_ne!(runtime.local_addr().port(), 0);
}

#[tokio::test]
async fn expired_relay_allocation_is_no_longer_advertised() {
    let turn = ozma_turn::test_server::TestTurnServer::start_udp_with(
        ozma_turn::test_server::TestServerConfig {
            lifetime: 1,
            ..ozma_turn::test_server::TestServerConfig::default()
        },
    )
    .await;
    let relay = test_relay_config(
        &turn,
        ozma_turn::TurnConfig::default()
            .with_lifetime(Duration::from_secs(1))
            .without_auto_refresh()
            .with_request_timeout(Duration::from_millis(500))
            .with_request_retries(1),
    );
    let runtime =
        QuicRuntime::bind_with_relay(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), Some(&relay))
            .await
            .expect("bind with a short allocation");
    assert!(runtime.relay_candidate().is_some());
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        runtime.relay_candidate().is_none(),
        "an expired allocation must not stay in the offer"
    );
}
