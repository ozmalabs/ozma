// SPDX-License-Identifier: AGPL-3.0-only
//! Only the desktop backend may run this test. Never inherit a physical display.
#![cfg(all(
    any(feature = "kvma", feature = "portable-kvma"),
    feature = "desktop",
    target_os = "linux",
    target_arch = "x86_64",
    not(any(feature = "vidaa", feature = "framebuffer"))
))]

use bytes::Bytes;
use ozma_protocol::{
    media::VideoFragmentHeader, ClientId, ControlMessage, EndReason, Permission, PermissionSet,
    Session, SessionId, SessionSpec, SessionState, WireFormat, CURRENT_PROTOCOL_VERSION,
};
use ozma_transport::{
    offer::{SessionOfferBuilder, TransportDescriptorBuilder},
    ChannelId, CloseReason, QuicServer, QuicTransport, SessionTransport, TransportEvent,
};
use std::{
    fs,
    os::unix::fs::OpenOptionsExt,
    process::{Child, Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{sleep, timeout};

// libx264, one 32x32 solid red IDR, Annex B, SEI removed. No media files or devices.
const RED: &[u8] = &[
    0, 0, 0, 1, 103, 100, 0, 10, 172, 178, 18, 216, 8, 128, 0, 0, 3, 0, 128, 0, 0, 25, 71, 137, 19,
    36, 0, 0, 0, 1, 104, 235, 195, 203, 34, 192, 0, 0, 1, 101, 136, 132, 4, 191, 254, 232, 201,
    252, 203, 43, 47, 227, 212, 55, 179, 70, 41, 179, 73, 167, 27, 176, 112, 47, 225,
];

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn send(peer: &QuicTransport, message: ControlMessage) {
    peer.send(
        ChannelId::CONTROL,
        Bytes::from(serde_json::to_vec(&message).unwrap()),
    )
    .await
    .unwrap();
}

// Xvfb -fbdir exposes an XWD v7 file. Read only the private server's framebuffer,
// including its real row stride and variable-length header / color table.
fn visible(xwd: &[u8], overlay: bool) -> bool {
    let field = |n: usize| u32::from_be_bytes(xwd[4 * n..4 * n + 4].try_into().unwrap()) as usize;
    assert_eq!((field(1), field(4), field(5)), (7, 1280, 720));
    assert_eq!((field(7), field(11), field(14)), (0, 32, 0xff0000));
    let start = field(0) + 12 * field(19);
    let pixel = |x: usize, y: usize| {
        let i = start + y * field(12) + 4 * x;
        [xwd[i + 2], xwd[i + 1], xwd[i]]
    };
    [100, 360, 620].into_iter().all(|y| {
        [279, 1000].into_iter().all(|x| pixel(x, y) == [0, 0, 0])
            && [280, 640, 999].into_iter().all(|x| {
                let [r, g, b] = pixel(x, y);
                if overlay && x == 640 && y == 360 {
                    g > 220 && r < 30 && b < 30
                } else {
                    r > 220 && g < 30 && b < 30
                }
            })
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn view_only_cli_displays_video_then_detaches() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let display_file = dir.join("display");
    let mut xvfb = Process(
        Command::new("Xvfb")
            .args([
                "-displayfd",
                "1",
                "-nolisten",
                "tcp",
                "-screen",
                "0",
                "1280x720x24",
                "-nocursor",
                "-fbdir",
            ])
            .arg(dir)
            .env_remove("DISPLAY")
            .stdout(fs::File::create(&display_file).unwrap())
            .spawn()
            .expect("install Xvfb to run the KVMA desktop smoke test"),
    );
    let display = timeout(Duration::from_secs(5), async {
        loop {
            assert!(
                xvfb.0.try_wait().unwrap().is_none(),
                "Xvfb exited during startup"
            );
            let value = fs::read_to_string(&display_file).unwrap();
            if let Some(n) = value.strip_suffix('\n') {
                break format!(":{}", n.parse::<u16>().unwrap());
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Xvfb did not allocate an isolated display");
    let screen = dir.join("Xvfb_screen0");
    assert!(!visible(&fs::read(&screen).unwrap(), false));

    let server = QuicServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let cert = server.certificate_der();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let descriptor = TransportDescriptorBuilder::quic(server.local_addr().unwrap().to_string())
        .certificate_fingerprint(
            ring::digest::digest(&ring::digest::SHA256, cert)
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
        )
        .build();
    let offer = SessionOfferBuilder::new("synthetic")
        .token("loopback-only")
        .expires_at(now + 60_000)
        .transport(descriptor)
        .build()
        .unwrap();
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join("offer.json"))
        .unwrap();
    serde_json::to_writer(file, &offer).unwrap();
    fs::write(dir.join("node.der"), cert).unwrap();
    let mut cli = Process(
        Command::new(env!("CARGO_BIN_EXE_ozma-appliance-native"))
            .current_dir(dir)
            .env("DISPLAY", display)
            .env("HOME", dir)
            .env_remove("XAUTHORITY")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::null())
            .args(["--kvma", "--offer", "offer.json", "--cert", "node.der"])
            .spawn()
            .unwrap(),
    );

    timeout(Duration::from_secs(15), async {
        let mut peer = server.accept().await.unwrap();
        let TransportEvent::Payload { channel, payload } = peer.recv().await else {
            panic!("missing Hello")
        };
        assert_eq!(channel, ChannelId::CONTROL);
        let hello: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["data"]["session_id"], "synthetic");
        assert_eq!(hello["data"]["token"], "loopback-only");
        #[cfg(feature = "kvma")]
        use ozma_protocol::scene::{
            DisplayCapabilities, ImagePlacement, ImageResource, SceneCommit,
        };
        #[cfg(feature = "kvma")]
        let caps: DisplayCapabilities =
            serde_json::from_value(hello["data"]["display"].clone()).unwrap();
        let spec = SessionSpec {
            client_id: ClientId::new("viewer"),
            principal: "test".into(),
            tracks: vec![],
            audio: Default::default(),
            input: Default::default(),
            privacy: Default::default(),
            transport: Default::default(),
            quality: None,
            ttl_seconds: 60,
        };
        let mut session = Session::new(
            SessionId::new("synthetic"),
            spec,
            PermissionSet::from_iter([Permission::View]),
            now,
        );
        session.state = SessionState::Streaming;
        session.started_at = Some(now);
        send(
            &peer,
            ControlMessage::HelloAck {
                session,
                wire_format: WireFormat::Json,
                protocol: Some(CURRENT_PROTOCOL_VERSION),
                #[cfg(feature = "kvma")]
                display: Some(caps.select(ChannelId::VIDEO.raw())),
                #[cfg(not(feature = "kvma"))]
                display: None,
            },
        )
        .await;
        let frame = VideoFragmentHeader::new(true, 0, 1, 0, 1).encode_into(RED);
        peer.send(ChannelId::VIDEO, Bytes::from(frame))
            .await
            .unwrap();
        #[cfg(not(feature = "kvma"))]
        let mut id = 1;
        while !visible(&fs::read(&screen).unwrap(), false) {
            #[cfg(not(feature = "kvma"))]
            {
                let next = VideoFragmentHeader::new(true, id, 1, 0, 1).encode_into(RED);
                peer.send(ChannelId::VIDEO, Bytes::from(next))
                    .await
                    .unwrap();
                id += 1;
            }
            assert!(
                cli.0.try_wait().unwrap().is_none(),
                "CLI exited before displaying video"
            );
            sleep(Duration::from_millis(40)).await;
        }
        #[cfg(feature = "kvma")]
        {
            let mut png = Vec::new();
            let mut enc = png::Encoder::new(&mut png, 1, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.write_header()
                .unwrap()
                .write_image_data(&[0, 255, 0, 255])
                .unwrap();
            let placement = ImagePlacement {
                node_id: 1,
                resource_id: 7,
                x: 600,
                y: 320,
                width: 80,
                height: 80,
            };
            send(
                &peer,
                ControlMessage::SceneCommit {
                    commit: SceneCommit {
                        revision: 1,
                        images: vec![placement],
                    },
                },
            )
            .await;
            peer.send_resource(Bytes::from(ImageResource { id: 7, png: &png }.encode()))
                .await
                .unwrap();
            while !visible(&fs::read(&screen).unwrap(), true) {
                assert!(
                    cli.0.try_wait().unwrap().is_none(),
                    "CLI exited before overlay"
                );
                sleep(Duration::from_millis(30)).await;
            }
            send(
                &peer,
                ControlMessage::SceneCommit {
                    commit: SceneCommit {
                        revision: 2,
                        images: vec![],
                    },
                },
            )
            .await;
            while !visible(&fs::read(&screen).unwrap(), false) {
                assert!(
                    cli.0.try_wait().unwrap().is_none(),
                    "CLI exited before clearing overlay"
                );
                sleep(Duration::from_millis(30)).await;
            }
        }
        assert!(cli.0.try_wait().unwrap().is_none(), "CLI exited before Bye");
        send(
            &peer,
            ControlMessage::Bye {
                reason: EndReason::AdminTerminated,
            },
        )
        .await;
        loop {
            if let Some(status) = cli.0.try_wait().unwrap() {
                assert!(status.success(), "CLI failed: {status}");
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        // QUIC CONNECTION_CLOSE is best-effort: the process can exit before
        // Quinn flushes it. Require successful Bye handling above and reject
        // any queued viewer traffic (including ReleaseAll) or transport error.
        match timeout(Duration::from_millis(500), peer.recv()).await {
            Ok(TransportEvent::Closed {
                reason: CloseReason::PeerClosed | CloseReason::Normal,
            }) => (),
            Err(_) => {
                eprintln!("CLI exited successfully on Bye; peer did not observe CONNECTION_CLOSE")
            }
            Ok(event) => panic!("unexpected viewer traffic: {event:?}"),
        }
        // Allow Xvfb to unlink its display socket before the fallback kill guard.
        assert!(Command::new("kill")
            .arg("-TERM")
            .arg(xvfb.0.id().to_string())
            .status()
            .unwrap()
            .success());
        while xvfb.0.try_wait().unwrap().is_none() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("KVMA handshake, visible video or graceful detach timed out");
}
