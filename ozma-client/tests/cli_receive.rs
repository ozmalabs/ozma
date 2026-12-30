// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#![cfg(target_os = "linux")]

use std::fs::{self, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD, Engine};
use openh264::{encoder::Encoder, formats::YUVBuffer};
use ozma_client::certificate_fingerprint;
use ozma_protocol::media::VideoFragmentHeader;
use ozma_protocol::scene::DisplayProfile;
use ozma_protocol::{
    ClientId, ControlMessage, Permission, PermissionSet, Session, SessionId, SessionSpec,
    SessionState, WireFormat, CURRENT_PROTOCOL_VERSION,
};
use ozma_transport::offer::{SessionOfferBuilder, TransportDescriptorBuilder};
use ozma_transport::{ChannelId, QuicServer, QuicTransport, SessionTransport, TransportEvent};
use serde_json::{json, Value};
use tokio::time::timeout;

const TOKEN: &str = "never-echo-this-value";

fn handoff(server: &QuicServer) -> Value {
    let endpoint = server.local_addr().unwrap().to_string();
    let fingerprint = certificate_fingerprint(server.certificate_der());
    let offer = SessionOfferBuilder::new("view")
        .token(TOKEN)
        .expires_in(UNIX_EPOCH.elapsed().unwrap().as_millis() as u64, 60)
        .transport(
            TransportDescriptorBuilder::quic(&endpoint)
                .certificate_fingerprint(&fingerprint)
                .build(),
        )
        .build()
        .unwrap();
    json!({"offer":offer,"transport":{"endpoint":endpoint,"fingerprint":fingerprint,
        "certificate_der_base64":STANDARD.encode(server.certificate_der())}})
}

fn private_file(data: &Value) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("ozma-receive-{}", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    file.write_all(&serde_json::to_vec(data).unwrap()).unwrap();
    path
}

async fn run(path: &Path, success: bool, window: bool) -> String {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ozma-receive"));
    if window {
        command.arg("--window");
    }
    let output = timeout(
        Duration::from_secs(6),
        command
            .kill_on_drop(true)
            .arg("--handoff")
            .arg(path)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!text.contains(TOKEN));
    assert_eq!(output.status.success(), success, "{text}");
    if success {
        assert!(text.contains("64x64"));
    }
    text
}

#[tokio::test]
async fn rejects_a_different_server_certificate() {
    let trusted = QuicServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let other = QuicServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let mut data = handoff(&trusted);
    let endpoint = json!(other.local_addr().unwrap().to_string());
    data["transport"]["endpoint"] = endpoint.clone();
    data["offer"]["transports"][0]["endpoint"] = endpoint;
    let path = private_file(&data);
    let (text, accepted) = tokio::join!(
        run(&path, false, false),
        timeout(Duration::from_secs(2), other.accept())
    );
    fs::remove_file(path).unwrap();
    assert!(text.contains("pinned QUIC connection failed"));
    assert!(!matches!(accepted, Ok(Ok(_))));
}

#[tokio::test]
async fn rejects_insecure_expired_malformed_and_inconsistent_handoffs_before_connecting() {
    let server = QuicServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let valid = handoff(&server);
    let path = private_file(&valid);
    let link = path.with_extension("link");
    symlink(&path, &link).unwrap();
    run(&link, false, false).await;
    fs::remove_file(link).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    run(&path, false, false).await;
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    for (field, value) in [
        ("/offer/expires_at", json!(1)),
        ("/offer/expires_at", json!(TOKEN)),
        ("/offer/token", json!("")),
        ("/offer/transports/0/secure", json!(false)),
        ("/transport/endpoint", json!("127.0.0.1:1")),
        ("/transport/certificate_der_base64", json!("AQ==")),
        (
            "/offer/transports/0/certificate_fingerprint",
            json!("0".repeat(64)),
        ),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(field).unwrap() = value;
        fs::write(&path, serde_json::to_vec(&bad).unwrap()).unwrap();
        run(&path, false, false).await;
    }
    fs::remove_file(path).unwrap();
    assert!(timeout(Duration::from_millis(100), server.accept())
        .await
        .is_err());
}

async fn control(peer: &mut QuicTransport) -> ControlMessage {
    let TransportEvent::Payload {
        channel: ChannelId::CONTROL,
        payload,
    } = peer.recv().await
    else {
        panic!("expected only control messages")
    };
    serde_json::from_slice(&payload).unwrap()
}

#[tokio::test]
async fn pinned_quic_decodes_only_exact_view_and_sends_no_input() {
    for (allowed, window) in [(true, false), (false, false), (true, true)] {
        if window && (!cfg!(feature = "window") || std::env::var_os("DISPLAY").is_none()) {
            continue;
        }
        let server = QuicServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let path = private_file(&handoff(&server));
        let serve = async {
            let mut peer = server.accept().await.unwrap();
            assert!(
                matches!(control(&mut peer).await, ControlMessage::Hello {token, ..} if token == TOKEN)
            );
            let spec = SessionSpec {
                client_id: ClientId::new("viewer"),
                principal: "caller".into(),
                tracks: vec![],
                audio: Default::default(),
                input: Default::default(),
                privacy: Default::default(),
                transport: Default::default(),
                quality: None,
                ttl_seconds: 60,
            };
            let mut permissions = PermissionSet::from_iter([Permission::View]);
            if !allowed {
                permissions.insert(Permission::Control);
            }
            let mut session = Session::new(SessionId::new("view"), spec, permissions, 1);
            session.state = SessionState::Streaming;
            let ack = ControlMessage::HelloAck {
                session,
                wire_format: WireFormat::Json,
                protocol: Some(CURRENT_PROTOCOL_VERSION),
                display: Some(DisplayProfile::Video),
            };
            peer.send(ChannelId::CONTROL, serde_json::to_vec(&ack).unwrap().into())
                .await
                .unwrap();
            if allowed {
                assert!(matches!(
                    control(&mut peer).await,
                    ControlMessage::KeyframeRequest { .. }
                ));
                let video = Encoder::new()
                    .unwrap()
                    .encode(&YUVBuffer::new(64, 64))
                    .unwrap()
                    .to_vec();
                let packet = VideoFragmentHeader::new(true, 0, 1, 0, 1).encode_into(&video);
                peer.send(ChannelId::VIDEO, packet.into()).await.unwrap();
                if window {
                    // Give the datagram time to arrive before ending the live stream.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let bye = ControlMessage::Bye {
                        reason: ozma_protocol::EndReason::ClientDisconnected,
                    };
                    peer.send(ChannelId::CONTROL, serde_json::to_vec(&bye).unwrap().into())
                        .await
                        .unwrap();
                }
            }
            assert!(matches!(
                control(&mut peer).await,
                ControlMessage::Bye { .. }
            ));
            peer.close().await.unwrap();
        };
        let (served, _) = tokio::join!(
            timeout(Duration::from_secs(7), serve),
            run(&path, allowed, window)
        );
        served.unwrap();
        fs::remove_file(path).unwrap();
    }
}
