// SPDX-License-Identifier: AGPL-3.0-only
//! Round-trip tests for the protocol-completion messages (Wave 1).

use ozma_protocol_proto::v1::{
    aperture_value, evaluation, input_event, session_event, ApiError, Aperture, ApertureValue,
    AudioCapability, AudioFormat, CaptureCapability, CaptureKind, CaptureState, ChannelDescriptor,
    ChannelKind, CheckStatus, Codec, ColorFormat, ControlMessage, DiagnosticCheck, DiagnosticReport,
    DisplayMode, EncodeCapability, EncoderBackend, EndReason, ErrorCode, Evaluation, Frame,
    HdrCapability, HdrMode, InputButton, InputEvent, InputKey, InputLatency, InputLatencyAck,
    InputTouch, MediaFormat, NodeCapabilities, NodeId, Permission, PermissionSet, PointerButton,
    PolicyDocument, PowerCapability, Receipt, Residual, RuntimeMetrics, Session, SessionEvent,
    SessionOffer, SessionSpec, SessionStateChanged, TrackSpec, TrackKind, TransportCandidate,
    TransportCandidateKind, TransportDescriptor, TransportMode, TurnRelay, TouchPhase,
    UsbCapability, VirtualDisplayCaps, VirtualDisplaySpec,
};
use prost::Message;

fn roundtrip<M>(message: &M)
where
    M: Message + Default + PartialEq + std::fmt::Debug,
{
    let encoded = message.encode_to_vec();
    let decoded = M::decode(encoded.as_slice()).expect("decode generated message");
    assert_eq!(message, &decoded);
}

fn mode() -> DisplayMode {
    DisplayMode {
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        hdr: HdrMode::Hdr10 as i32,
        reduced_blanking: false,
    }
}

#[test]
fn identifiers_and_errors_roundtrip() {
    roundtrip(&NodeId {
        value: "node-a".to_string(),
    });
    roundtrip(&ApiError {
        code: "invalid_request".to_string(),
        message: "bad request".to_string(),
        detail: Some("field".to_string()),
        details_json: Some(b"{}".to_vec()),
        retryable: false,
        retry_after_micros: None,
    });
    assert_eq!(ErrorCode::UnsupportedProtocol as i32, 10);
}

#[test]
fn node_capabilities_roundtrip() {
    let capabilities = NodeCapabilities {
        protocol: Some(ozma_protocol_proto::v1::ProtocolVersion { major: 1, minor: 0 }),
        node_id: "node-a".to_string(),
        name: "Node A".to_string(),
        platform: "linux".to_string(),
        capture: vec![CaptureCapability {
            id: "v4l2-0".to_string(),
            name: "HDMI".to_string(),
            kind: CaptureKind::V4l2 as i32,
            formats: vec!["mjpeg".to_string()],
            max_width: 1920,
            max_height: 1080,
            max_fps: 60,
            compressed: true,
            hdr: false,
            has_audio: true,
        }],
        encode: vec![EncodeCapability {
            codec: Codec::H264 as i32,
            backend: EncoderBackend::Vaapi as i32,
            hardware: true,
            max_width: 1920,
            max_height: 1080,
            max_fps: 60,
            hdr: false,
            profiles: vec!["high".to_string()],
        }],
        audio: Some(AudioCapability {
            capture: true,
            playback: true,
            mic: true,
            codecs: vec![Codec::Opus as i32],
            sample_rates: vec![48_000],
            channels: 2,
        }),
        input: Some(ozma_protocol_proto::v1::InputCapability {
            keyboard: true,
            mouse_absolute: true,
            mouse_relative: true,
            gamepad: true,
            touch: true,
            pen: true,
            clipboard: true,
            release_all: true,
        }),
        transport: vec![TransportMode::Quic as i32, TransportMode::Loopback as i32],
        display: Some(VirtualDisplayCaps {
            supported: true,
            backends: vec![],
            max_outputs: 2,
            hotplug: true,
            programmable_edid: true,
            stable_identity: true,
            hdr: Some(HdrCapability {
                modes: vec![HdrMode::Hdr10 as i32],
                max_luminance_nits: Some(400),
                min_luminance_millinit: None,
            }),
            rotation: true,
            scale: true,
        }),
        usb: Some(UsbCapability {
            gadget: true,
            usbip: false,
            virtual_media: true,
        }),
        power: Some(PowerCapability {
            wake_on_lan: true,
            reset: true,
            power_off: true,
            relay: false,
            current_sense: false,
            rgb: true,
        }),
        budget: Some(ozma_protocol_proto::v1::ResourceBudget {
            max_sessions: 2,
            max_tracks: 2,
            max_bitrate_kbps: 20_000,
            max_remote_displays: 2,
        }),
    };
    roundtrip(&capabilities);
}

#[test]
fn session_spec_and_events_roundtrip() {
    let spec = SessionSpec {
        client_id: "client-a".to_string(),
        principal: "alice".to_string(),
        tracks: vec![TrackSpec {
            track_id: "track-1".to_string(),
            kind: TrackKind::VirtualDisplay as i32,
            source_id: None,
            display: Some(VirtualDisplaySpec {
                id: "display-1".to_string(),
                session_id: Some("session-1".to_string()),
                client_id: Some("client-a".to_string()),
                name: "Remote".to_string(),
                edid_serial: "serial".to_string(),
                physical_width_mm: 300,
                physical_height_mm: 190,
                modes: vec![mode()],
                preferred: Some(mode()),
                hdr: Some(HdrCapability::default()),
                rotation: 1,
                scale_percent: 100,
                audio: true,
            }),
            format: Some(MediaFormat {
                codec: Codec::H264 as i32,
                width: 1920,
                height: 1080,
                fps: 60,
                bitrate_kbps: 20_000,
                color: ColorFormat::Sdr as i32,
                hdr: false,
            }),
            mode: Some(mode()),
            hdr: false,
        }],
        audio: Some(ozma_protocol_proto::v1::AudioSpec {
            enabled: true,
            mic: false,
            format: Some(AudioFormat {
                codec: Codec::Opus as i32,
                sample_rate: 48_000,
                channels: 2,
                bitrate_kbps: 128,
            }),
        }),
        input: Some(ozma_protocol_proto::v1::InputSpec {
            keyboard: true,
            pointer: 2,
            gamepad: false,
            touch: false,
            pen: false,
            clipboard: false,
            owner_only: true,
        }),
        privacy: Some(ozma_protocol_proto::v1::PrivacyPolicy {
            local_display: 1,
            consent: 2,
            indicate: true,
            disconnect_on_local_unlock: false,
        }),
        transport: 1,
        quality: Some(ozma_protocol_proto::v1::QualityPreference {
            max_fps: 30,
            max_bitrate_kbps: 8_000,
        }),
        ttl_seconds: 3600,
    };
    roundtrip(&spec);

    let event = SessionEvent {
        event: Some(session_event::Event::StateChanged(SessionStateChanged {
            session_id: "session-1".to_string(),
            state: 5,
        })),
    };
    roundtrip(&event);

    let session = Session {
        id: "session-1".to_string(),
        node_id: "node-a".to_string(),
        created_at_micros: 1,
        expires_at_micros: Some(2),
        revision: Some(1),
        channels: vec![ChannelDescriptor {
            id: 1,
            kind: ChannelKind::Control as i32,
            priority: 4,
            reliable: true,
            track_id: None,
            max_payload: 65_536,
            ordered: true,
            label: Some("control".to_string()),
            metadata: None,
        }],
        transport: Some(TransportMode::Quic as i32),
    };
    roundtrip(&session);
}

#[test]
fn input_and_control_messages_roundtrip() {
    let key = InputEvent {
        event: Some(input_event::Event::Key(InputKey {
            code: 30,
            down: true,
            modifiers: 0x02,
        })),
    };
    roundtrip(&key);

    let touch = InputEvent {
        event: Some(input_event::Event::Touch(InputTouch {
            contact: 1,
            phase: TouchPhase::Down as i32,
            display_id: Some("display-1".to_string()),
            x: 10,
            y: 20,
            pressure: 512,
        })),
    };
    roundtrip(&touch);

    roundtrip(&InputButton {
        button: PointerButton::Left as i32,
        down: true,
    });
    roundtrip(&InputLatency {
        event: Some(key),
        client_sent_micros: 100,
        nonce: 7,
    });
    roundtrip(&InputLatencyAck {
        nonce: 7,
        client_sent_micros: 100,
        server_received_micros: 120,
        latest_frame_sequence: 42,
    });
    roundtrip(&ControlMessage {
        message: Some(ozma_protocol_proto::v1::control_message::Message::CaptureState(
            CaptureState {
                video: true,
                audio: false,
                video_codec: Some("h264".to_string()),
                width: Some(1920),
                height: Some(1080),
                error: None,
            },
        )),
    });
    roundtrip(&ControlMessage {
        message: Some(ozma_protocol_proto::v1::control_message::Message::Bye(
            ozma_protocol_proto::v1::Bye {
                reason: EndReason::ClientDisconnected as i32,
            },
        )),
    });
}

#[test]
fn diagnostics_and_aperture_roundtrip() {
    let report = DiagnosticReport {
        ok: false,
        generated_at: 1,
        checks: vec![DiagnosticCheck {
            id: "capture".to_string(),
            status: CheckStatus::Fail as i32,
            message: "no capture".to_string(),
            remediation: Some("connect a camera".to_string()),
        }],
    };
    roundtrip(&report);

    let metrics = RuntimeMetrics {
        sessions: 1,
        active_streams: 2,
        fps: 59.9,
        width: 1920,
        height: 1080,
        bitrate_kbps: 8_000,
        frames_dropped: 0,
        capture_to_encode_us: 1_000,
        encode_us: 2_000,
        rtt_ms: 5.5,
        jitter_ms: 0.5,
        loss_percent: 0.0,
    };
    roundtrip(&metrics);

    let aperture = Aperture {
        values: [(
            "video.fps".to_string(),
            ApertureValue {
                kind: Some(aperture_value::Kind::Number(60)),
            },
        )]
        .into_iter()
        .collect(),
    };
    roundtrip(&aperture);

    let receipt = Receipt {
        requested: Some(aperture.clone()),
        effective: Some(aperture.clone()),
        limiting: vec![],
        residual: vec![],
        recourse: None,
        policy_version: "1".to_string(),
        input_hash: "hash".to_string(),
    };
    roundtrip(&receipt);
    roundtrip(&Frame {
        id: "frame-1".to_string(),
        provenance: 2,
        aperture: Some(aperture.clone()),
    });
    roundtrip(&PolicyDocument {
        physiology: Some(aperture.clone()),
        frames: vec![],
        policy_version: "1".to_string(),
    });
    roundtrip(&Evaluation {
        outcome: Some(evaluation::Outcome::Residual(Residual {
            requested: Some(aperture.clone()),
            effective: Some(aperture),
            limiting: vec![],
            recourse: 1,
            receipt: Some(receipt),
        })),
    });
}

#[test]
fn transport_offer_roundtrip() {
    roundtrip(&SessionOffer {
        session_id: "session-1".to_string(),
        token: "token".to_string(),
        transports: vec![TransportDescriptor {
            mode: TransportMode::Quic as i32,
            endpoint: Some("quic://127.0.0.1:4433".to_string()),
            secure: true,
            alpn: Some("ozma/1".to_string()),
            certificate_fingerprint: Some("sha256:00".to_string()),
            channels: vec![],
            candidates: vec![TransportCandidate {
                kind: TransportCandidateKind::Host as i32,
                mode: TransportMode::Quic as i32,
                endpoint: "127.0.0.1:4433".to_string(),
                priority: 100,
                expires_at: 123,
                certificate_fingerprint: Some("sha256:00".to_string()),
                relay: None,
            }],
        }],
        expires_at: 123,
        candidates: vec![],
    });
}

#[test]
fn transport_candidates_and_relay_roundtrip() {
    roundtrip(&SessionOffer {
        session_id: "session-2".to_string(),
        token: "token".to_string(),
        transports: vec![],
        expires_at: 456,
        candidates: vec![
            TransportCandidate {
                kind: TransportCandidateKind::ServerReflexive as i32,
                mode: TransportMode::Quic as i32,
                endpoint: "203.0.113.10:4433".to_string(),
                priority: 200,
                expires_at: 456,
                certificate_fingerprint: Some("sha256:11".to_string()),
                relay: None,
            },
            TransportCandidate {
                kind: TransportCandidateKind::Relay as i32,
                mode: TransportMode::Relay as i32,
                endpoint: "turn://relay.example:3478".to_string(),
                priority: 10,
                expires_at: 456,
                certificate_fingerprint: None,
                relay: Some(TurnRelay {
                    server: "relay.example:3478".to_string(),
                    realm: "ozma".to_string(),
                    nonce: "nonce-1".to_string(),
                    username: "session-2".to_string(),
                    credential: "short-lived-secret".to_string(),
                    transport: TransportMode::Relay as i32,
                    ttl_seconds: 300,
                }),
            },
        ],
    });
}

#[test]
fn permission_set_roundtrip() {
    roundtrip(&PermissionSet {
        permissions: vec![Permission::View as i32, Permission::Control as i32],
    });
}
