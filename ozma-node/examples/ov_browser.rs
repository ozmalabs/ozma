// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Test-only node. Pipe stdout to the local browser harness: it contains a session offer.
#[path = "ov_browser/reports.rs"]
mod reports;
#[cfg(all(target_os = "linux", feature = "webtransport"))]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use ozma_api::NodeBackend;
    use ozma_auth::{ConsentPolicy, MachineClass};
    use ozma_capture::{x11::X11CaptureConfig, CaptureRegistry};
    use ozma_node::{
        backend::SessionBackend,
        transport::{run_webtransport, WebTransportRuntime},
    };
    use ozma_protocol::{
        ClientId, EncoderBackend, NodeCapabilities, Permission, PermissionSet, SessionSpec,
        TrackId, TrackKind, TrackSpec,
    };
    use std::{
        sync::Arc,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };
    let display = std::env::var("OV_TEST_XVFB")?;
    let mut capture = X11CaptureConfig::new(display)
        .with_identity("ov-browser", "fixture")
        .with_dimensions(640, 480)
        .with_fps(30);
    capture.fast_start = true;
    let mut caps = NodeCapabilities::fake("browser-test");
    caps.encode[0].backend = EncoderBackend::Software;
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let backend = Arc::new(
        SessionBackend::new(caps, ConsentPolicy::for_machine(MachineClass::Server))
            .with_video_reports(tx)
            .with_capture_registry(CaptureRegistry::new().with_x11_display(capture)),
    );
    let runtime = WebTransportRuntime::bind_on("127.0.0.1:0".parse()?)?;
    backend.configure_transport("127.0.0.1:1", "unused");
    backend.configure_webtransport_with_certificate(
        runtime.endpoint(),
        runtime.fingerprint().to_string(),
        runtime.certificate_der(),
    );
    let spec = SessionSpec {
        client_id: ClientId::new("ov-browser"),
        principal: "fixture".into(),
        tracks: vec![TrackSpec {
            track_id: TrackId::new("video0"),
            kind: TrackKind::Capture,
            source_id: Some("ov-browser".into()),
            display: None,
            format: None,
            mode: None,
            hdr: false,
        }],
        audio: ozma_protocol::AudioSpec {
            enabled: false,
            mic: true,
            format: ozma_protocol::AudioFormat::opus(),
        },
        input: Default::default(),
        privacy: Default::default(),
        transport: Default::default(),
        quality: None,
        ttl_seconds: 60,
    };
    let session = backend.manager().create(
        spec,
        PermissionSet::from_iter([Permission::View, Permission::Control, Permission::Mic]),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    )?;
    let session = backend.start_session(&session.id)?;
    let offer = backend.session_offer(&session)?;
    println!(
        "{}",
        serde_json::json!({"offer":offer,"der":runtime.certificate_der()})
    );
    let server = tokio::spawn(run_webtransport(runtime, backend.clone()));
    let hub = backend.client_capture(&session.id);
    let mut verified = false;
    for _ in 0..1200 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if hub.latest_audio().is_some()
            && hub.report().audio.samples >= 5760
            && backend
                .client_capture_ppm(&session.id)
                .is_some_and(|p| p.starts_with(b"P6") && p.len() > 1024)
        {
            println!("camera and microphone decoded");
            verified = true;
            break;
        }
    }
    anyhow::ensure!(verified, "missing decoded camera or microphone");
    let mut lease = reports::BrowserLease::default();
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    };
    let ozma_node::backend::VideoObservation {
        session: id,
        body,
        reply,
    } = tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing telemetry"))?;
    anyhow::ensure!(
        id == session.id && backend.manager().allows_video(&id, &session.spec.client_id)
    );
    let observation: serde_json::Value = serde_json::from_slice(&body)?;
    // Browser wall time can be rounded up to the next clock tick. Defer only
    // this optional admission; never grant early or extend the expiry.
    if let Some(stamp) = observation["observedMs"].as_u64() {
        let ahead = stamp.saturating_sub(now());
        if (1..=5).contains(&ahead) {
            tokio::time::sleep(Duration::from_millis(ahead)).await;
        }
    }
    anyhow::ensure!(backend.manager().allows_video(&id, &session.spec.client_id));
    lease.update(&observation, now())?;
    anyhow::ensure!(lease.permits(now()) && lease.update(&observation, now()).is_err());
    use sha2::{Digest, Sha256};
    // Sample a small grayscale monitor from the actual decoded camera. The
    // browser compares every reconstructed byte against a separate test digest.
    let expiry = UNIX_EPOCH + Duration::from_millis(observation["expiresMs"].as_u64().unwrap());
    let mut encoder = ozma_video::live::LiveEncoder::new(32, 24, 1).unwrap();
    let mut previous = None;
    let mut digest = Sha256::new();
    let mut counts = [0u32; 3];
    let mut wire_bytes = 0;
    let mut pictures = 0;
    while pictures < 12 {
        anyhow::ensure!(
            lease.permits(now()) && backend.manager().allows_video(&id, &session.spec.client_id)
        );
        let frame = hub
            .latest_frame()
            .ok_or_else(|| anyhow::anyhow!("camera stopped"))?;
        if previous.is_some_and(|n| frame.sequence <= n) {
            tokio::time::sleep(Duration::from_millis(5)).await;
            continue;
        }
        previous = Some(frame.sequence);
        let mut rgba = Vec::with_capacity(3072);
        let w = frame.width as usize;
        for y in 0..24 {
            for x in 0..32 {
                let luma = frame.yuv.y[(y * frame.height as usize / 24) * w + x * w / 32];
                rgba.extend([luma, luma, luma, 255]);
            }
        }
        let payload = encoder
            .schedule(&rgba, pictures == 6, 4096)
            .map_err(|e| anyhow::anyhow!("scheduling failed: {e:?}"))?
            .ok_or_else(|| anyhow::anyhow!("picture exceeds transport budget"))?;
        anyhow::ensure!(payload.len() <= 4096 && lease.permits(now()));
        counts[payload[4] as usize] += 1;
        wire_bytes += payload.len();
        digest.update(&rgba);
        reply.send((expiry, payload)).await?;
        pictures += 1;
    }
    drop(reply);
    println!(
        "{}",
        serde_json::json!({"sha256":format!("{:x}",digest.finalize()),"operations":counts,"wire_bytes":wire_bytes})
    );
    let command = || -> std::io::Result<String> {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        Ok(line)
    };
    anyhow::ensure!(command()?.trim() == "revoke");
    let report = hub.report();
    anyhow::ensure!(report.video.decode_errors == 0 && report.audio.decode_errors == 0);
    println!(
        "{}",
        serde_json::json!({"decoded_camera":report.video.frames,"decoded_samples":report.audio.samples,"mic_packets":report.audio.packets,
            "received_camera":report.video.packets,"last_sequence":report.video.last_sequence,
            "width":report.video.width,"height":report.video.height})
    );
    // Local close can finish before the fixture's administrative cleanup.
    // Only accept a failed stop if the same session is already terminal.
    if let Err(error) = backend.stop_session(&session.id, ozma_protocol::EndReason::AdminTerminated)
    {
        if backend.manager().get(&session.id)?.state != ozma_protocol::SessionState::Ended {
            return Err(error.into());
        }
    }
    lease.revoke();
    anyhow::ensure!(!lease.permits(now()));
    anyhow::ensure!(!backend
        .manager()
        .allows_video(&session.id, &session.spec.client_id));
    println!("revoked");
    anyhow::ensure!(command()?.trim() == "done");
    tokio::time::timeout(Duration::from_secs(3), async {
        while hub.latest_frame().is_some() || hub.latest_audio().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    server.abort();
    Ok(())
}

#[cfg(not(all(target_os = "linux", feature = "webtransport")))]
fn main() {
    panic!("requires Linux and webtransport");
}
