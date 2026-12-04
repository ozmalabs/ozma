// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Reconnect acceptance for the native scene profile.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use bytes::Bytes;
use ozma_api::NodeBackend;
use ozma_auth::{ConsentPolicy, MachineClass};
use ozma_capture::{CaptureRegistry, FakeCaptureProvider};
use ozma_client_core::VideoAssembler;
use ozma_decode::{DecodeMeta, H264Decoder, VideoDecoder};
use ozma_node::backend::NativePresentationRequirement::{Scene, Video};
use ozma_node::backend::SessionBackend;
use ozma_node::browser_scene::BrowserSceneHub;
use ozma_node::scene_replay::JsonlSceneProducer;
use ozma_node::transport::QuicRuntime;
use ozma_protocol::scene::{
    CommitStatus, DisplayCapabilities, DisplayProfile, ImagePlacement, ImageResource, SceneCommit,
    SceneReceiver,
};
use ozma_protocol::CURRENT_PROTOCOL_VERSION;
use ozma_protocol::{
    ClientId, ControlMessage, InputEvent, NodeCapabilities, Permission, PermissionSet,
    PointerButton, PointerMode, Session, SessionSpec, TrackId, TrackKind, TrackSpec, WireFormat,
};
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicTransport, SessionTransport, TransportEvent,
};
use tokio::time::timeout;

#[cfg(target_os = "linux")]
#[path = "support/offline_peer.rs"]
mod offline_peer;

#[cfg(all(target_os = "linux", feature = "webtransport"))]
#[path = "support/live_window.rs"]
mod live_window;

#[cfg(feature = "webtransport")]
#[path = "support/setup_handoff.rs"]
mod setup_handoff;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nreconnect-fixture";

fn replay_producer() -> JsonlSceneProducer {
    let image = ImageResource { id: 99, png: PNG }.encode();
    let resource = serde_json::json!({
        "type": "resource",
        "id": 99,
        "payload_base64": base64::engine::general_purpose::STANDARD.encode(image),
    });
    let placement = serde_json::json!({
        "type": "scene_commit",
        "commit": { "revision": 4, "images": [
            { "node_id": 1, "resource_id": 99, "x": 31, "y": 47, "width": 80, "height": 40 }
        ] },
    });
    JsonlSceneProducer::from_jsonl(format!("{resource}\n{placement}\n").as_bytes(), 4096).unwrap()
}

fn spec() -> SessionSpec {
    SessionSpec {
        client_id: ClientId::new("reconnect-client"),
        principal: "reconnect-test".into(),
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
        ttl_seconds: 60,
    }
}

async fn control(client: &mut dyn SessionTransport) -> ControlMessage {
    loop {
        match client.recv().await {
            TransportEvent::Payload {
                channel: ChannelId::CONTROL,
                payload,
            } => {
                let message = serde_json::from_slice(&payload).unwrap();
                if !matches!(message, ControlMessage::Event { .. }) {
                    return message;
                }
            }
            TransportEvent::Closed { reason } => panic!("closed: {reason:?}"),
            TransportEvent::Error { error } => panic!("transport error: {error}"),
            _ => {}
        }
    }
}

async fn attach(
    address: SocketAddr,
    certificate: Vec<u8>,
    session: &ozma_protocol::Session,
    token: &str,
) -> QuicTransport {
    let mut client = QuicClient::connect(
        address,
        "localhost",
        certificate,
        ChannelMap::default_session(),
    )
    .await
    .unwrap();
    let hello = ControlMessage::Hello {
        session_id: session.id.clone(),
        token: token.to_owned(),
        wire_formats: vec![WireFormat::Json],
        protocol: Some(CURRENT_PROTOCOL_VERSION),
        display: Some(DisplayCapabilities {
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
    let ack = control(&mut client).await;
    assert!(matches!(
        ack,
        ControlMessage::HelloAck {
            display: Some(_),
            ..
        }
    ));
    client
}

async fn receive_scene(client: &mut QuicTransport) -> SceneReceiver {
    let resource = timeout(Duration::from_secs(5), client.recv_resource())
        .await
        .unwrap()
        .unwrap();
    let image = ImageResource::decode(&resource).unwrap();
    assert_eq!(image.id, 99);
    loop {
        if let ControlMessage::SceneCommit { commit } = control(client).await {
            let snapshot = ozma_protocol::scene::SceneSnapshot {
                revision: 0,
                full_display: ozma_protocol::scene::VideoSurface {
                    id: 1,
                    channel: ChannelId::VIDEO.raw(),
                },
            };
            let mut receiver = SceneReceiver::new(snapshot, resource.len());
            assert!(!receiver.receive_resource(&resource).unwrap());
            assert_eq!(receiver.image(99), Some(PNG));
            assert_eq!(commit.revision, 4);
            assert_eq!(
                receiver.receive_commit(commit),
                ozma_protocol::scene::CommitStatus::Presented
            );
            assert_eq!(receiver.presented().images[0].y, 47);
            return receiver;
        }
    }
}

#[tokio::test]
async fn scene_reconnect_gets_fresh_resource_and_same_placement() {
    let backend = Arc::new(
        SessionBackend::new(
            NodeCapabilities::fake("scene-reconnect"),
            ConsentPolicy::for_machine(MachineClass::Server),
        )
        .with_scene_producer(Arc::new(replay_producer())),
    );
    let runtime = QuicRuntime::bind_on(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    let address = runtime.local_addr();
    let certificate = runtime.certificate_der().to_vec();
    backend.configure_transport(runtime.endpoint(), runtime.fingerprint());
    let runner = backend.clone();
    tokio::spawn(async move {
        let _ = ozma_node::transport::run(runtime, runner).await;
    });

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let session = backend
        .manager()
        .create(spec(), PermissionSet::from_iter([Permission::View]), now)
        .unwrap();
    let session = backend.start_session(&session.id).unwrap();
    let offer = backend.session_offer(&session).unwrap();
    timeout(Duration::from_secs(10), async {
        let mut first = attach(address, certificate.clone(), &session, &offer.token).await;
        let first_scene = receive_scene(&mut first).await;
        assert_eq!(first_scene.presented().images[0].x, 31);
        wait_for_video(&mut first).await;
        drop(first);

        // Session offers contain a single-use token. Reconnection resumes the
        // session, but must obtain fresh authorization instead of replaying
        // the token consumed by the first connection.
        let reconnect_offer = backend
            .session_offer(&backend.manager().get(&session.id).unwrap())
            .unwrap();
        assert_ne!(reconnect_offer.token, offer.token);
        let mut second = attach(address, certificate, &session, &reconnect_offer.token).await;
        let second_scene = receive_scene(&mut second).await;
        assert_eq!(second_scene.presented(), first_scene.presented());
        wait_for_video(&mut second).await;
    })
    .await
    .expect("scene reconnect timed out");
}

async fn wait_for_video(client: &mut dyn SessionTransport) {
    loop {
        match client.recv().await {
            TransportEvent::Datagram {
                channel: ChannelId::VIDEO,
                payload,
            } => {
                assert!(!payload.is_empty());
                return;
            }
            TransportEvent::Closed { reason } => panic!("closed before video: {reason:?}"),
            TransportEvent::Error { error } => panic!("error before video: {error}"),
            _ => {}
        }
    }
}

async fn decode_picture(client: &mut dyn SessionTransport) {
    let mut assembler = VideoAssembler::default();
    let mut decoder = H264Decoder::new().unwrap();
    send(client, ControlMessage::KeyframeRequest { track: None }).await;
    loop {
        match client.recv().await {
            TransportEvent::Datagram {
                channel: ChannelId::VIDEO,
                payload,
            } => {
                let Some(frame) = assembler
                    .push(&payload)
                    .unwrap()
                    .filter(|frame| frame.keyframe)
                else {
                    continue;
                };
                let meta = DecodeMeta::new(0, frame.sequence, frame.keyframe);
                if let Some(picture) = decoder.decode(&frame.data, meta).await.unwrap() {
                    assert_eq!((picture.width, picture.height), (640, 480));
                    return;
                }
            }
            TransportEvent::Closed { reason } => panic!("closed before decode: {reason:?}"),
            TransportEvent::Error { error } => panic!("error before decode: {error}"),
            _ => {}
        }
    }
}

async fn send(client: &dyn SessionTransport, message: ControlMessage) {
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from(serde_json::to_vec(&message).unwrap()),
        )
        .await
        .unwrap();
}

async fn connect_presentation(
    address: SocketAddr,
    certificate: &[u8],
    backend: &SessionBackend,
    session: &Session,
    scene: bool,
) -> (QuicTransport, Option<SceneReceiver>) {
    let offer = backend.session_offer(session).unwrap();
    let mut client = QuicClient::connect(
        address,
        "localhost",
        certificate.to_vec(),
        ChannelMap::default_session(),
    )
    .await
    .unwrap();
    send(
        &client,
        ControlMessage::Hello {
            session_id: session.id.clone(),
            token: offer.token,
            wire_formats: vec![WireFormat::Json],
            protocol: Some(CURRENT_PROTOCOL_VERSION),
            display: Some(DisplayCapabilities {
                scene_versions: if scene { vec![1] } else { vec![] },
                ..Default::default()
            }),
        },
    )
    .await;
    let ControlMessage::HelloAck { display, .. } = control(&mut client).await else {
        panic!("expected HelloAck");
    };
    let receiver = match display.unwrap() {
        DisplayProfile::Scene { initial_scene, .. } if scene => {
            Some(SceneReceiver::new(initial_scene, 4096))
        }
        DisplayProfile::Video if !scene => None,
        other => panic!("unexpected profile: {other:?}"),
    };
    (client, receiver)
}

fn create_session(backend: &SessionBackend, client: &str, control: bool) -> Session {
    let mut request = spec();
    request.client_id = ClientId::new(client);
    if control {
        request.input.keyboard = true;
        request.input.pointer = PointerMode::Absolute;
    }
    backend.create_session(request).unwrap()
}

fn start_session(backend: &SessionBackend, session: &Session) -> Session {
    if session.spec.input.keyboard {
        backend
            .approve_consent(&session.id, "fixture target")
            .unwrap();
    }
    backend.start_session(&session.id).unwrap()
}

async fn probe_input(client: &mut dyn SessionTransport, event: InputEvent, allowed: bool) {
    send(
        client,
        ControlMessage::InputLatency {
            event,
            client_sent_micros: 0,
            nonce: 42,
        },
    )
    .await;
    match input_response(client).await {
        ControlMessage::InputLatencyAck { nonce: 42, .. } if allowed => (),
        ControlMessage::Error { error } if !allowed => {
            assert_eq!(error.code, ozma_protocol::codes::FORBIDDEN)
        }
        other => panic!("unexpected input result: {other:?}"),
    }
}

async fn input_response(client: &mut dyn SessionTransport) -> ControlMessage {
    loop {
        let message = control(client).await;
        if !matches!(message, ControlMessage::SceneCommit { .. }) {
            return message;
        }
    }
}

async fn next_scene(client: &mut QuicTransport, receiver: &mut SceneReceiver) -> CommitStatus {
    loop {
        if let ControlMessage::SceneCommit { commit } = control(client).await {
            return receiver.receive_commit(commit);
        }
    }
}

fn scene_commit(revision: u64, resource_id: u64, y: i32) -> SceneCommit {
    SceneCommit {
        revision,
        images: vec![ImagePlacement {
            node_id: 1,
            resource_id,
            x: 31,
            y,
            width: 80,
            height: 40,
        }],
    }
}

#[tokio::test]
async fn prepared_presentation_transfers_exclusive_native_focus() {
    timeout(Duration::from_secs(15), async {
        let hub = Arc::new(BrowserSceneHub::new());
        let input = Arc::new(ozma_input::FakeInputSink::new());
        hub.ingest_resource(99, PNG).unwrap();
        hub.ingest_commit(scene_commit(4, 99, 47)).unwrap();
        let backend = Arc::new(
            SessionBackend::new(
                NodeCapabilities::fake("presentation-handoff"),
                ConsentPolicy::for_machine(MachineClass::Server),
            )
            .with_capture_registry(CaptureRegistry::new().with(
                FakeCaptureProvider::new().with_format(ozma_media::FrameFormat::rgb24(640, 480)),
            ))
            .with_input_sink(input.clone())
            .with_scene_producer(hub.clone()),
        );
        let runtime = QuicRuntime::bind_on(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let address = runtime.local_addr();
        let certificate = runtime.certificate_der().to_vec();
        backend.configure_transport(runtime.endpoint(), runtime.fingerprint());
        tokio::spawn(ozma_node::transport::run(runtime, backend.clone()));

        let original = start_session(&backend, &create_session(&backend, "original", true));
        let accepted_start = Instant::now();
        let (mut old, receiver) =
            connect_presentation(address, &certificate, &backend, &original, true).await;
        let mut receiver = receiver.unwrap();
        receiver
            .receive_resource(&old.recv_resource().await.unwrap())
            .unwrap();
        assert_eq!(
            next_scene(&mut old, &mut receiver).await,
            CommitStatus::Presented
        );
        decode_picture(&mut old).await;
        eprintln!(
            "first original scene commit + decoded 640x480 picture: {:?} after accepted start",
            accepted_start.elapsed()
        );
        let key = InputEvent::Key {
            code: 4,
            down: true,
            modifiers: Default::default(),
        };
        let button = InputEvent::Button {
            button: PointerButton::Left,
            down: true,
        };
        probe_input(&mut old, key.clone(), true).await;
        probe_input(&mut old, button.clone(), true).await;

        let mirror = start_session(&backend, &create_session(&backend, "mirror", false));
        let (mut mirrored, _) =
            connect_presentation(address, &certificate, &backend, &mirror, false).await;
        wait_for_video(&mut mirrored).await;
        probe_input(&mut mirrored, key.clone(), false).await;
        assert!(backend
            .transfer_native_focus(&original.id, &mirror.id, Video)
            .is_err());
        mirrored.close().await.unwrap();

        while backend.get_session(&mirror.id).unwrap().participants[0].connected {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(backend.input_sink().held().has_key(4));

        let denied = create_session(&backend, "denied", true);
        backend.deny_consent(&denied.id, "fixture target").unwrap();
        assert!(backend.start_session(&denied.id).is_err());
        assert!(backend
            .transfer_native_focus(&original.id, &denied.id, Video)
            .is_err());

        // A newer placement needs an unavailable resource. The original
        // receiver keeps its last presentable revision. Video cannot satisfy
        // this attempt's requirement for that scene placement.
        hub.ingest_commit(scene_commit(5, 100, 83)).unwrap();
        assert_eq!(
            next_scene(&mut old, &mut receiver).await,
            CommitStatus::WaitingForResources
        );
        assert_eq!(receiver.presented().revision, 4);
        let replacement = start_session(&backend, &create_session(&backend, "replacement", true));
        assert!(backend
            .transfer_native_focus(&original.id, &replacement.id, Video)
            .is_err());
        let replacement_start = Instant::now();
        let (mut new, _) =
            connect_presentation(address, &certificate, &backend, &replacement, false).await;
        decode_picture(&mut new).await;
        eprintln!(
            "first replacement decoded 640x480 picture: {:?} after connect start",
            replacement_start.elapsed()
        );
        probe_input(&mut new, key.clone(), false).await;
        assert_eq!(
            backend
                .transfer_native_focus(&original.id, &replacement.id, Scene)
                .unwrap_err()
                .code,
            ozma_protocol::codes::UNSUPPORTED
        );
        probe_input(&mut old, key.clone(), true).await;
        assert!(backend.input_sink().held().has_key(4));
        assert!(backend.input_sink().held().has_button(PointerButton::Left));

        // The host completes the pending revision without restarting either
        // session. Explicitly opt in to the video-only transport fixture now;
        // it makes no promise about preserving scene overlays or semantics.
        hub.ingest_resource(100, PNG).unwrap();
        assert!(receiver
            .receive_resource(&old.recv_resource().await.unwrap())
            .unwrap());
        assert_eq!(receiver.presented().images[0].y, 83);
        wait_for_video(&mut old).await;
        wait_for_video(&mut new).await;
        let cutover = Instant::now();
        backend
            .transfer_native_focus(&original.id, &replacement.id, Video)
            .unwrap();
        assert!(backend.input_sink().held().is_empty());
        send(&old, ControlMessage::Input { event: button }).await;
        assert!(matches!(input_response(&mut old).await, ControlMessage::Error { error } if error.code == ozma_protocol::codes::FORBIDDEN));
        probe_input(&mut new, key.clone(), true).await;
        assert!(input.events().ends_with(&[InputEvent::ReleaseAll, key.clone()]));
        eprintln!(
            "cutover through rejected stale event and replacement input ack: {:?}",
            cutover.elapsed()
        );
        wait_for_video(&mut old).await;
        assert!(backend.input_sink().held().has_key(4));
        old.close().await.unwrap();
        while backend.get_session(&original.id).unwrap().participants[0].connected {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // A new transport with the superseded token is still a viewer.
        let (mut obsolete, _) =
            connect_presentation(address, &certificate, &backend, &original, false).await;
        probe_input(&mut obsolete, InputEvent::ReleaseAll, false).await;
        assert!(backend.input_sink().held().has_key(4));
        new.close().await.unwrap();
        while !backend.input_sink().held().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        probe_input(&mut obsolete, key, false).await;
    })
    .await
    .expect("handoff fixture timed out");
}
