// SPDX-License-Identifier: AGPL-3.0-only
//! Golden control-channel vectors.
//!
//! The vectors pin both encodings so a change to the JSON shapes or the proto
//! field numbers fails here before it reaches a peer. `Hello` and `HelloAck` are
//! JSON-only, so those cases have no `.bin` file.
//!
//! Regenerate with:
//!
//! ```sh
//! cargo test -p ozma-protocol-convert --test golden_vectors -- --ignored
//! ```

use std::fs;
use std::path::PathBuf;

use ozma_protocol::error::ApiError;
use ozma_protocol::ids::{ClientId, SessionId};
use ozma_protocol::input::{InputEvent, KeyModifiers};
use ozma_protocol::permission::{Permission, PermissionSet};
use ozma_protocol::session::{EndReason, Session, SessionEvent, SessionSpec, SessionState};
use ozma_protocol::{ControlMessage, WireFormat};
use ozma_protocol_convert::{decode, encode};

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("control")
}

fn session() -> Session {
    let mut session = Session::new(
        SessionId::new("session-fixture"),
        SessionSpec {
            client_id: ClientId::new("client-fixture"),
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
        1_700_000_000,
    );
    session.state = SessionState::Streaming;
    session.updated_at = 1_700_000_010;
    session
}

/// `(file stem, message, json_only)`.
fn cases() -> Vec<(&'static str, ControlMessage, bool)> {
    vec![
        (
            "hello",
            ControlMessage::Hello {
                session_id: SessionId::new("session-fixture"),
                token: "token-fixture".into(),
                wire_formats: vec![WireFormat::Protobuf, WireFormat::Json],
                protocol: Some(ozma_protocol::ProtocolVersion::new(1, 0)),
                display: None,
            },
            true,
        ),
        (
            "hello_ack",
            ControlMessage::HelloAck {
                session: session(),
                wire_format: WireFormat::Protobuf,
                protocol: Some(ozma_protocol::ProtocolVersion::new(1, 0)),
                display: None,
            },
            true,
        ),
        (
            "input",
            ControlMessage::Input {
                event: InputEvent::Key {
                    code: 0x04,
                    down: true,
                    modifiers: KeyModifiers::new(0x02),
                },
            },
            false,
        ),
        ("ping", ControlMessage::Ping { nonce: 42 }, false),
        (
            "error",
            ControlMessage::Error {
                error: ApiError::new("capture.no_frames", "No frames")
                    .with_remediation("Check the HDMI cable")
                    .retryable(),
            },
            false,
        ),
        (
            "bye",
            ControlMessage::Bye {
                reason: EndReason::ClientDisconnected,
            },
            false,
        ),
        (
            "session_ended",
            ControlMessage::Event {
                event: SessionEvent::Ended {
                    session_id: SessionId::new("session-fixture"),
                    reason: EndReason::IdleTimeout,
                },
            },
            false,
        ),
        (
            "capture_state",
            ControlMessage::CaptureState {
                video: true,
                audio: false,
                video_codec: Some("h264".into()),
                width: Some(1280),
                height: Some(720),
                error: None,
            },
            false,
        ),
    ]
}

#[test]
fn golden_vectors_match_the_codec() {
    let directory = fixture_dir();
    for (name, message, json_only) in cases() {
        let json_path = directory.join(format!("{name}.json"));
        let expected = fs::read(&json_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", json_path.display()));
        assert_eq!(
            decode(WireFormat::Json, &expected).unwrap(),
            message,
            "{name}.json does not decode to the expected message"
        );
        assert_eq!(
            encode(WireFormat::Json, &message).unwrap(),
            expected,
            "{name}.json drifted from the canonical encoder"
        );

        let bin_path = directory.join(format!("{name}.bin"));
        if json_only {
            assert!(
                !bin_path.exists(),
                "{name} is a JSON-only handshake message and must not have a .bin vector"
            );
            continue;
        }
        let expected = fs::read(&bin_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", bin_path.display()));
        assert_eq!(
            decode(WireFormat::Protobuf, &expected).unwrap(),
            message,
            "{name}.bin does not decode to the expected message"
        );
        assert_eq!(
            encode(WireFormat::Protobuf, &message).unwrap(),
            expected,
            "{name}.bin drifted from the canonical encoder"
        );
    }
}

#[test]
#[ignore = "regenerates tests/fixtures/control from the current codec"]
fn write_golden_vectors() {
    let directory = fixture_dir();
    fs::create_dir_all(&directory).unwrap();
    for (name, message, json_only) in cases() {
        fs::write(
            directory.join(format!("{name}.json")),
            encode(WireFormat::Json, &message).unwrap(),
        )
        .unwrap();
        let bin_path = directory.join(format!("{name}.bin"));
        if json_only {
            let _ = fs::remove_file(bin_path);
        } else {
            fs::write(bin_path, encode(WireFormat::Protobuf, &message).unwrap()).unwrap();
        }
    }
}
