// SPDX-License-Identifier: AGPL-3.0-only
//! The control-channel codec selected by `HelloAck.wire_format`.
//!
//! `Hello` and `HelloAck` are always JSON. The negotiated format applies only
//! to the messages that follow the handshake, so both directions reject a
//! protobuf handshake with a typed `invalid_request` error rather than
//! attempting to sniff the encoding.

use ozma_protocol::error::{codes, ApiError};
use ozma_protocol::{ControlMessage, WireFormat};
use ozma_protocol_proto::v1 as pb;
use prost::Message as _;

use crate::convert::{control_message_from_proto, control_message_to_proto};

/// The typed message returned when a peer tries to use protobuf for the
/// handshake.
pub const HANDSHAKE_JSON: &str =
    "The handshake is JSON: Hello and HelloAck must be encoded as JSON";

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::new(codes::INVALID_REQUEST, message)
}

/// True for the two handshake messages that always use JSON.
pub fn is_handshake(message: &ControlMessage) -> bool {
    matches!(
        message,
        ControlMessage::Hello { .. } | ControlMessage::HelloAck { .. }
    )
}

/// Encode one control message in the selected wire format.
///
/// JSON is the legacy path and accepts every variant. Protobuf rejects `Hello`
/// and `HelloAck` because the negotiated format cannot be known before the
/// handshake completes.
pub fn encode(format: WireFormat, message: &ControlMessage) -> Result<Vec<u8>, ApiError> {
    match format {
        WireFormat::Json => serde_json::to_vec(message)
            .map_err(|error| invalid(format!("invalid JSON control message: {error}"))),
        WireFormat::Protobuf => {
            if is_handshake(message) {
                return Err(invalid(HANDSHAKE_JSON));
            }
            let message = control_message_to_proto(message)?;
            Ok(message.encode_to_vec())
        }
    }
}

/// Decode one control message in the selected wire format.
///
/// A protobuf `Hello` or `HelloAck` is rejected with the same typed error as
/// encoding. Decoding never falls back to the other format and never panics.
pub fn decode(format: WireFormat, payload: &[u8]) -> Result<ControlMessage, ApiError> {
    match format {
        WireFormat::Json => serde_json::from_slice(payload)
            .map_err(|error| invalid(format!("invalid JSON control message: {error}"))),
        WireFormat::Protobuf => {
            let message = pb::ControlMessage::decode(payload)
                .map_err(|error| invalid(format!("invalid protobuf control message: {error}")))?;
            match message.message.as_ref() {
                Some(pb::control_message::Message::Hello(_))
                | Some(pb::control_message::Message::HelloAck(_)) => Err(invalid(HANDSHAKE_JSON)),
                None => Err(invalid("empty protobuf control message")),
                Some(_) => control_message_from_proto(&message),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_protocol::display::{
        DisplayEvent, DisplayMode, DisplayPlacement, DisplayTopology, DpmsState, HdrCapability,
    };
    use ozma_protocol::display_method::{Interaction, MethodLocation, RenderingTier};
    use ozma_protocol::error::ApiError;
    use ozma_protocol::ids::{ClientId, DisplayId, SessionId, TrackId};
    use ozma_protocol::input::{InputEvent, KeyModifiers, PointerButton, TouchPhase};
    use ozma_protocol::permission::{Permission, PermissionSet};
    use ozma_protocol::scene::{DisplayCapabilities, ImagePlacement, SceneCommit};
    use ozma_protocol::session::{
        ConsentRequest, EndReason, Session, SessionEvent, SessionSpec, SessionState,
    };

    fn session() -> Session {
        Session::new(
            SessionId::new("session-test"),
            SessionSpec {
                client_id: ClientId::new("client-test"),
                principal: "alice".into(),
                tracks: Vec::new(),
                audio: Default::default(),
                input: Default::default(),
                privacy: Default::default(),
                transport: Default::default(),
                quality: None,
                ttl_seconds: 60,
            },
            PermissionSet::from_iter([Permission::View, Permission::Control]),
            1,
        )
    }

    fn display_capabilities() -> DisplayCapabilities {
        DisplayCapabilities {
            scene_versions: vec![1],
            methods: vec![ozma_protocol::display_method::DisplayMethod {
                id: "scene".into(),
                accepts: vec!["application/vnd.ozma.scene+json".into()],
                schemas: vec!["org.ozma.telemetry/1".into()],
                location: MethodLocation::Device,
                outputs: vec!["image/png".into()],
                interactions: vec![Interaction::Pointer, Interaction::Touch],
                configuration_schema: Some("{}".into()),
            }],
            tiers: vec![RenderingTier::NativeWidgets],
            schemas: vec!["org.ozma.telemetry/1".into()],
            max_update_rate_hz: Some(30),
            resource_budget_bytes: 65_536,
        }
    }

    fn scene_commit() -> SceneCommit {
        SceneCommit {
            revision: 5,
            images: vec![ImagePlacement {
                node_id: 3,
                resource_id: 9,
                x: 10,
                y: 20,
                width: 300,
                height: 200,
            }],
        }
    }

    fn display_event() -> DisplayEvent {
        DisplayEvent::Added {
            display: ozma_protocol::display::VirtualDisplaySpec::new(
                "display-1",
                "Laptop",
                (300, 190),
                DisplayMode::new(1920, 1200, 60),
            ),
        }
    }

    fn session_events() -> Vec<SessionEvent> {
        let request = ConsentRequest {
            session_id: SessionId::new("session-test"),
            client_id: ClientId::new("client-test"),
            principal: "alice".into(),
            requested: PermissionSet::from_iter([Permission::View]),
            created_at: 10,
            expires_at: 20,
        };
        vec![
            SessionEvent::StateChanged {
                session_id: SessionId::new("session-test"),
                state: SessionState::Streaming,
            },
            SessionEvent::ConsentRequested { request },
            SessionEvent::ConsentDecided {
                session_id: SessionId::new("session-test"),
                approved: true,
                by: "alice".into(),
            },
            SessionEvent::TrackStarted {
                session_id: SessionId::new("session-test"),
                track_id: TrackId::new("video0"),
            },
            SessionEvent::TrackStopped {
                session_id: SessionId::new("session-test"),
                track_id: TrackId::new("video0"),
                reason: EndReason::CaptureLost,
            },
            SessionEvent::InputReleased {
                session_id: SessionId::new("session-test"),
                reason: EndReason::ClientDisconnected,
            },
            SessionEvent::DisplayChanged {
                session_id: SessionId::new("session-test"),
                event: DisplayEvent::ModeChanged {
                    display_id: DisplayId::new("display-1"),
                    mode: DisplayMode::new(1280, 720, 60),
                },
            },
            SessionEvent::DisplayChanged {
                session_id: SessionId::new("session-test"),
                event: DisplayEvent::TopologyChanged {
                    topology: DisplayTopology::new(vec![DisplayPlacement {
                        display_id: DisplayId::new("display-1"),
                        x: 0,
                        y: 0,
                        width: 1920,
                        height: 1200,
                        scale_percent: 100,
                        rotation: Default::default(),
                        primary: true,
                    }]),
                },
            },
            SessionEvent::DisplayChanged {
                session_id: SessionId::new("session-test"),
                event: DisplayEvent::DpmsChanged {
                    display_id: DisplayId::new("display-1"),
                    state: DpmsState::Off,
                },
            },
            SessionEvent::DisplayChanged {
                session_id: SessionId::new("session-test"),
                event: DisplayEvent::Error {
                    display_id: Some(DisplayId::new("display-1")),
                    error: ApiError::new("display.create_failed", "no evdi")
                        .with_remediation("Load the evdi module"),
                },
            },
            SessionEvent::Error {
                session_id: SessionId::new("session-test"),
                error: ApiError::new("internal", "boom").retryable(),
            },
            SessionEvent::Ended {
                session_id: SessionId::new("session-test"),
                reason: EndReason::IdleTimeout,
            },
        ]
    }

    fn every_variant() -> Vec<ControlMessage> {
        let mut messages = vec![
            ControlMessage::Hello {
                session_id: SessionId::new("session-test"),
                token: "token-test".into(),
                wire_formats: vec![WireFormat::Protobuf, WireFormat::Json],
                protocol: Some(ozma_protocol::ProtocolVersion::new(1, 0)),
                display: Some(display_capabilities()),
            },
            ControlMessage::HelloAck {
                session: session(),
                wire_format: WireFormat::Protobuf,
                protocol: Some(ozma_protocol::ProtocolVersion::new(1, 0)),
                display: Some(ozma_protocol::scene::DisplayProfile::Scene {
                    version: 1,
                    initial_scene: ozma_protocol::scene::SceneSnapshot {
                        revision: 0,
                        full_display: ozma_protocol::scene::VideoSurface { id: 1, channel: 3 },
                    },
                }),
            },
            ControlMessage::SceneCommit {
                commit: scene_commit(),
            },
            ControlMessage::Input {
                event: InputEvent::Key {
                    code: 0x04,
                    down: true,
                    modifiers: KeyModifiers::new(0x02),
                },
            },
            ControlMessage::Input {
                event: InputEvent::PointerAbsolute {
                    display_id: Some(DisplayId::new("display-1")),
                    x: -12,
                    y: 34,
                },
            },
            ControlMessage::Input {
                event: InputEvent::PointerRelative { dx: -1, dy: 2 },
            },
            ControlMessage::Input {
                event: InputEvent::Button {
                    button: PointerButton::Right,
                    down: true,
                },
            },
            ControlMessage::Input {
                event: InputEvent::Wheel { dx: 0, dy: -3 },
            },
            ControlMessage::Input {
                event: InputEvent::Touch {
                    contact: 1,
                    phase: TouchPhase::Move,
                    display_id: None,
                    x: 5,
                    y: 6,
                    pressure: 700,
                },
            },
            ControlMessage::Input {
                event: InputEvent::Pen {
                    phase: TouchPhase::Down,
                    display_id: Some(DisplayId::new("display-1")),
                    x: 7,
                    y: 8,
                    pressure: 300,
                    tilt_x: -10,
                    tilt_y: 11,
                },
            },
            ControlMessage::Input {
                event: InputEvent::Clipboard {
                    text: "clip".into(),
                },
            },
            ControlMessage::Input {
                event: InputEvent::ReleaseAll,
            },
            ControlMessage::InputLatency {
                event: InputEvent::ReleaseAll,
                client_sent_micros: 1_700_000_000_000_123,
                nonce: 99,
            },
            ControlMessage::InputLatencyAck {
                nonce: 99,
                client_sent_micros: 1_700_000_000_000_123,
                server_received_micros: 1_700_000_000_000_456,
                latest_frame_sequence: 1_234,
            },
            ControlMessage::Ping { nonce: 42 },
            ControlMessage::Pong { nonce: 43 },
            ControlMessage::Error {
                error: ApiError::new("capture.no_frames", "No frames")
                    .with_remediation("Check the HDMI cable")
                    .retryable(),
            },
            ControlMessage::Bye {
                reason: EndReason::ClientDisconnected,
            },
            ControlMessage::CaptureStart {
                video: true,
                audio: false,
            },
            ControlMessage::CaptureStop {
                video: false,
                audio: true,
            },
            ControlMessage::CaptureState {
                video: true,
                audio: true,
                video_codec: Some("h264".into()),
                width: Some(1280),
                height: Some(720),
                error: None,
            },
            ControlMessage::KeyframeRequest {
                track: Some(TrackId::new("video0")),
            },
            ControlMessage::KeyframeRequest { track: None },
        ];
        for event in session_events() {
            messages.push(ControlMessage::Event { event });
        }
        messages
    }

    #[test]
    fn every_variant_round_trips_as_json() {
        for message in every_variant() {
            let encoded = encode(WireFormat::Json, &message).unwrap();
            let decoded = decode(WireFormat::Json, &encoded).unwrap();
            assert_eq!(decoded, message, "JSON round-trip failed for {message:?}");
        }
    }

    #[test]
    fn every_post_handshake_variant_round_trips_as_protobuf() {
        for message in every_variant() {
            if is_handshake(&message) {
                continue;
            }
            let encoded = encode(WireFormat::Protobuf, &message).unwrap();
            let decoded = decode(WireFormat::Protobuf, &encoded).unwrap();
            assert_eq!(
                decoded, message,
                "protobuf round-trip failed for {message:?}"
            );
        }
    }

    #[test]
    fn every_end_reason_round_trips_inside_ended_event() {
        let reasons = [
            EndReason::ClientDisconnected,
            EndReason::IdleTimeout,
            EndReason::ConsentDenied,
            EndReason::ConsentTimedOut,
            EndReason::CaptureLost,
            EndReason::EncoderFailed,
            EndReason::TransportLost,
            EndReason::DisplayRemoved,
            EndReason::Superseded,
            EndReason::LocalUnlock,
            EndReason::AdminTerminated,
            EndReason::Rejected,
            EndReason::Failed,
        ];
        for reason in reasons {
            let message = ControlMessage::Event {
                event: SessionEvent::Ended {
                    session_id: SessionId::new("session-test"),
                    reason,
                },
            };
            for wire_format in [WireFormat::Json, WireFormat::Protobuf] {
                let encoded = encode(wire_format, &message).unwrap();
                assert_eq!(
                    decode(wire_format, &encoded).unwrap(),
                    message,
                    "{reason:?} did not round-trip as {}",
                    wire_format.wire_name()
                );
            }
        }
    }

    #[test]
    fn handshake_messages_are_json_only() {
        let hello = ControlMessage::Hello {
            session_id: SessionId::new("s"),
            token: "t".into(),
            wire_formats: vec![WireFormat::Json],
            protocol: Some(ozma_protocol::ProtocolVersion::new(1, 0)),
            display: None,
        };
        let ack = ControlMessage::HelloAck {
            session: session(),
            wire_format: WireFormat::Protobuf,
            protocol: Some(ozma_protocol::ProtocolVersion::new(1, 0)),
            display: None,
        };
        for message in [hello, ack] {
            let error = encode(WireFormat::Protobuf, &message).unwrap_err();
            assert_eq!(error.code, codes::INVALID_REQUEST);
            assert!(error.message.contains("handshake is JSON"), "{error}");
        }

        let hello = pb::ControlMessage {
            message: Some(pb::control_message::Message::Hello(pb::Hello {
                session_id: "s".into(),
                token: "t".into(),
                ..Default::default()
            })),
        };
        let error = decode(WireFormat::Protobuf, &hello.encode_to_vec()).unwrap_err();
        assert_eq!(error.code, codes::INVALID_REQUEST);
        assert!(error.message.contains("handshake is JSON"), "{error}");

        let ack = pb::ControlMessage {
            message: Some(pb::control_message::Message::HelloAck(
                pb::HelloAck::default(),
            )),
        };
        let error = decode(WireFormat::Protobuf, &ack.encode_to_vec()).unwrap_err();
        assert_eq!(error.code, codes::INVALID_REQUEST);
        assert!(error.message.contains("handshake is JSON"), "{error}");
    }

    #[test]
    fn unknown_protobuf_fields_are_skipped() {
        let message = ControlMessage::Ping { nonce: 7 };
        let mut encoded = encode(WireFormat::Protobuf, &message).unwrap();
        // Append an unknown varint field: key = (99 << 3) | wire_type 0.
        encoded.extend_from_slice(&[0x98, 0x06, 0x2A]);
        assert_eq!(
            decode(WireFormat::Protobuf, &encoded).unwrap(),
            ControlMessage::Ping { nonce: 7 }
        );
    }

    #[test]
    fn unknown_json_fields_are_skipped() {
        let decoded = decode(
            WireFormat::Json,
            br#"{"type":"ping","data":{"nonce":7,"future":true},"extra":1}"#,
        )
        .unwrap();
        assert_eq!(decoded, ControlMessage::Ping { nonce: 7 });
    }

    #[test]
    fn malformed_payloads_are_typed_errors() {
        let json = decode(WireFormat::Json, b"not json").unwrap_err();
        assert_eq!(json.code, codes::INVALID_REQUEST);

        let protobuf = decode(WireFormat::Protobuf, &[0xFF, 0xFF, 0xFF]).unwrap_err();
        assert_eq!(protobuf.code, codes::INVALID_REQUEST);

        let empty = decode(
            WireFormat::Protobuf,
            &pb::ControlMessage { message: None }.encode_to_vec(),
        )
        .unwrap_err();
        assert_eq!(empty.code, codes::INVALID_REQUEST);
    }

    #[test]
    fn display_channel_variants_are_rejected_on_control() {
        let proto = pb::ControlMessage {
            message: Some(pb::control_message::Message::DataUpdate(
                pb::DataUpdate::default(),
            )),
        };
        let error = decode(WireFormat::Protobuf, &proto.encode_to_vec()).unwrap_err();
        assert_eq!(error.code, codes::INVALID_REQUEST);
        assert!(error.message.contains("Display channel"), "{error}");
    }

    #[test]
    fn every_display_event_round_trips() {
        let events = [
            display_event(),
            DisplayEvent::Removed {
                display_id: DisplayId::new("display-1"),
            },
            DisplayEvent::ModeChanged {
                display_id: DisplayId::new("display-1"),
                mode: DisplayMode::new(1280, 720, 60),
            },
            DisplayEvent::TopologyChanged {
                topology: DisplayTopology::new(Vec::new()),
            },
            DisplayEvent::DpmsChanged {
                display_id: DisplayId::new("display-1"),
                state: DpmsState::Suspend,
            },
            DisplayEvent::Error {
                display_id: None,
                error: ApiError::new("display.create_failed", "no evdi"),
            },
        ];
        for event in events {
            let message = ControlMessage::Event {
                event: SessionEvent::DisplayChanged {
                    session_id: SessionId::new("session-test"),
                    event,
                },
            };
            let encoded = encode(WireFormat::Protobuf, &message).unwrap();
            assert_eq!(decode(WireFormat::Protobuf, &encoded).unwrap(), message);
        }
    }

    #[test]
    fn api_error_details_survive_protobuf() {
        let message = ControlMessage::Error {
            error: ApiError::new("capture.no_frames", "No frames")
                .with_details(serde_json::json!({"device": "/dev/video0", "attempts": 3}))
                .with_remediation("Check the cable")
                .retryable(),
        };
        let encoded = encode(WireFormat::Protobuf, &message).unwrap();
        assert_eq!(decode(WireFormat::Protobuf, &encoded).unwrap(), message);
    }

    #[test]
    fn handshake_capabilities_survive_protobuf_conversions() {
        let hello = ControlMessage::Hello {
            session_id: SessionId::new("s"),
            token: "t".into(),
            wire_formats: vec![WireFormat::Protobuf],
            protocol: Some(ozma_protocol::ProtocolVersion::new(1, 0)),
            display: Some(display_capabilities()),
        };
        let proto = crate::hello_to_proto(&hello).unwrap();
        // Hello is JSON-only on the codec, but the conversion itself is total.
        assert_eq!(crate::hello_from_proto(&proto).unwrap(), hello);
    }

    #[test]
    fn hdr_capability_round_trip_is_not_required_for_scene_commits() {
        // Guard the documented loss: a display-added event carries the full
        // virtual display spec, including HDR capability.
        let mut display = ozma_protocol::display::VirtualDisplaySpec::new(
            "display-1",
            "Panel",
            (600, 340),
            DisplayMode::new(3840, 2160, 60),
        );
        display.hdr = HdrCapability {
            modes: vec![ozma_protocol::display::HdrMode::Hdr10],
            max_luminance_nits: Some(1000),
            min_luminance_millinit: Some(50),
        };
        let message = ControlMessage::Event {
            event: SessionEvent::DisplayChanged {
                session_id: SessionId::new("s"),
                event: DisplayEvent::Added { display },
            },
        };
        let encoded = encode(WireFormat::Protobuf, &message).unwrap();
        assert_eq!(decode(WireFormat::Protobuf, &encoded).unwrap(), message);
    }
}
