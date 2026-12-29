// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Disposable two-host qualification. Sender stdout carries a short-lived
//! view-only offer: pipe its first line directly to the trusted receiver.
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    use ozma_api::NodeBackend;
    use ozma_auth::{ConsentPolicy, MachineClass};
    use ozma_capture::{x11::X11CaptureConfig, CaptureRegistry};
    use ozma_client::{ClientEvent, NativeClientConfig, NativeSessionClient, VideoAssembler};
    use ozma_decode::{DecodeMeta, H264Decoder, VideoDecoder};
    use ozma_node::{backend::SessionBackend, transport::QuicRuntime};
    use ozma_protocol::{
        ClientId, NodeCapabilities, Permission, PermissionSet, SessionOffer, SessionSpec, TrackId,
        TrackKind, TrackSpec,
    };
    use serde_json::json;
    use std::{
        io::Write,
        net::Ipv4Addr,
        sync::Arc,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };
    use x11rb::{
        connection::Connection,
        protocol::xproto::{ConnectionExt, CreateGCAux, Rectangle},
    };
    let args: Vec<_> = std::env::args().collect();
    ensure!(args.len() == 6);
    let ip: Ipv4Addr = args[2].parse()?;
    let fps: u32 = args[3].parse()?;
    let seconds: u64 = args[4].parse()?;
    let loss = matches!(args[5].as_str(), "loss" | "aligned-loss");
    let aligned = args[5].starts_with("aligned-");
    ensure!(ip.is_private() && matches!(fps, 30 | 60) && (4..=45).contains(&seconds));
    let startup = args[5] == "startup";
    let established = args[5] == "established";
    let incumbent = args[5] == "incumbent" || established;
    let paired_sender = args[5] == "paired" || incumbent;
    if args[1] == "receive" {
        for index in 0..if startup { 2 } else { 1 } {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            let (offer, cert): (SessionOffer, Vec<u8>) = serde_json::from_str(&line)?;
            ensure!(
                offer.candidates.len() == 1
                    && offer.candidates[0]
                        .endpoint
                        .parse::<std::net::SocketAddr>()?
                        .ip()
                        == ip
            );
            let start = Instant::now();
            let mut client = tokio::time::timeout(
                Duration::from_secs(8),
                NativeSessionClient::connect_with_config(&offer, cert, NativeClientConfig::new()),
            )
            .await??;
            let connected = start.elapsed().as_micros();
            let mut assembly = VideoAssembler::new(8 * 1024 * 1024, 4);
            let mut decoder = H264Decoder::new()?;
            let mut frames = Vec::new();
            let mut pending = None;
            let mut recoveries = Vec::new();
            let mut until = start + Duration::from_secs(6);
            let mut next = until;
            let mut bytes = 0usize;
            let mut first_packet = None;
            let mut first_assembly = None;
            while let Ok(event) = tokio::time::timeout_at(until.into(), client.recv_event()).await {
                let packet = match event? {
                    ClientEvent::Media(p) if p.kind == ozma_protocol::ChannelKind::Video => p,
                    ClientEvent::Error { .. }
                    | ClientEvent::Bye { .. }
                    | ClientEvent::Closed { .. } => anyhow::bail!("viewer closed"),
                    _ => continue,
                };
                bytes += packet.payload.len();
                first_packet.get_or_insert(start.elapsed().as_micros());
                let (header, _) = ozma_protocol::media::VideoFragmentHeader::parse(&packet.payload)
                    .context("video header")?;
                if loss
                    && pending.is_none()
                    && header.index == 0
                    && Instant::now() >= next
                    && next + Duration::from_millis(500) < until
                {
                    pending = Some((header.frame_sequence, Instant::now()));
                    next += Duration::from_secs(2);
                    client.request_video_refresh().await?;
                    continue;
                }
                let Some(frame) = assembly.push(&packet.payload)? else {
                    continue;
                };
                if pending.is_some_and(|(lost, _)| frame.sequence <= lost || !frame.keyframe) {
                    continue;
                }
                if frames.is_empty() {
                    ensure!(frame.keyframe);
                }
                let before = Instant::now();
                first_assembly.get_or_insert(before.duration_since(start).as_micros());
                let picture = decoder
                    .decode(
                        &frame.data,
                        DecodeMeta::new(0, frame.sequence, frame.keyframe),
                    )
                    .await?
                    .context("missing decoded picture")?;
                let now = Instant::now();
                ensure!((picture.width, picture.height) == (1920, 1080));
                if frames.is_empty() {
                    until = now + Duration::from_secs(seconds);
                    next = now + Duration::from_secs(1);
                }
                if let Some((_, at)) = pending.take() {
                    recoveries.push(now.duration_since(at).as_micros());
                }
                let marker = picture.yuv.y[..1920]
                    .iter()
                    .position(|&v| v > 180)
                    .unwrap_or(1920);
                frames.push((
                    frame.sequence,
                    now.duration_since(start).as_micros(),
                    marker,
                    now.duration_since(before).as_micros(),
                    frame.keyframe,
                ));
                ensure!(frames.len() <= 3000);
                if startup {
                    ensure!(marker < 1920, "missing startup marker");
                    break;
                }
            }
            ensure!(!frames.is_empty());
            let elapsed = start.elapsed().as_micros();
            client.close().await?;
            println!(
                "{}",
                json!({"index":index,"connected_us":connected,"first_packet_us":first_packet,"assembled_us":first_assembly,"first_us":frames[0].1,"elapsed_us":elapsed,"frames":frames,"recoveries_us":recoveries,"pending":pending.is_some(),"video_bytes":bytes})
            );
            std::io::stdout().flush()?;
        }
        return Ok(());
    }
    ensure!(args[1] == "send");
    let display = std::env::var("OV_TEST_XVFB")?;
    ensure!(display.starts_with(':') && display == std::env::var("DISPLAY")?);
    let (x, index) = x11rb::connect(Some(&display))?;
    let screen = &x.setup().roots[index];
    ensure!(screen.width_in_pixels == 1920 && screen.height_in_pixels == 1080);
    let root = screen.root;
    let black = x.generate_id()?;
    let white = x.generate_id()?;
    for (gc, c) in [(black, 0), (white, 0xffffff)] {
        x.create_gc(gc, root, &CreateGCAux::new().foreground(c))?
            .check()?;
    }
    let paint = |pos: i16| -> anyhow::Result<()> {
        for (gc, left, width) in [(black, 0, 1920), (white, pos, 128)] {
            x.poly_fill_rectangle(
                root,
                gc,
                &[Rectangle {
                    x: left,
                    y: 0,
                    width,
                    height: 1080,
                }],
            )?;
        }
        x.flush()?;
        Ok(())
    };
    for round in 0..if paired_sender { 2 } else { 1 } {
        if round == 1 {
            let mut request = String::new();
            std::io::stdin().read_line(&mut request)?;
            ensure!(request == "next\n");
        }
        paint(0)?;
        let mut capture = X11CaptureConfig::new(display.clone())
            .with_identity("ov-lan", "fixture")
            .with_dimensions(1920, 1080)
            .with_fps(fps);
        capture.fast_start = true;
        let registry = CaptureRegistry::new().with_x11_display(capture);
        let mut caps = NodeCapabilities::fake("ov-lan");
        caps.capture = registry.enumerate()?;
        caps.encode = vec![ozma_encode::H264SoftwareEncoder::capability()];
        let origin = Instant::now();
        let (sink, mut samples) = tokio::sync::mpsc::channel(64);
        let (events, mut timings) = tokio::sync::mpsc::channel(128);
        let backend = Arc::new(
            SessionBackend::new(caps, ConsentPolicy::for_machine(MachineClass::Server))
                .with_capture_registry(registry)
                .with_shared_x11("ov-lan")?
                .with_x11_read_times(sink)
                .with_avc_timing(events)
                .with_parallel_avc_start(),
        );
        let runtime = QuicRuntime::bind_on((ip, 0).into())?;
        let cert = runtime.certificate_der().to_vec();
        backend.configure_transport(runtime.endpoint(), runtime.fingerprint());
        let server = tokio::spawn(ozma_node::transport::run(runtime, backend.clone()));
        let spec = SessionSpec {
            client_id: ClientId::new("ov-viewer"),
            principal: "fixture".into(),
            tracks: vec![TrackSpec {
                track_id: TrackId::new("video0"),
                kind: TrackKind::Capture,
                source_id: Some("ov-lan".into()),
                display: None,
                format: None,
                mode: None,
                hdr: false,
            }],
            audio: Default::default(),
            input: Default::default(),
            privacy: Default::default(),
            transport: Default::default(),
            quality: Some(ozma_protocol::QualityPreference {
                max_fps: fps,
                max_bitrate_kbps: 2000,
            }),
            ttl_seconds: 60,
        };
        ensure!(backend.effective_max_fps(&spec) == fps);
        let session = backend.manager().create(
            spec.clone(),
            PermissionSet::from_iter([Permission::View]),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        )?;
        let session = backend.start_session(&session.id)?;
        // Host discovery can advertise other interfaces. This fixture binds and
        // authorizes only the exact LAN socket selected by the operator's route.
        let mut offer = backend.session_offer(&session)?;
        ensure!(offer.transports.len() == 1);
        let endpoint = offer.transports[0]
            .endpoint
            .as_deref()
            .context("missing direct endpoint")?
            .trim_start_matches("quic://")
            .to_owned();
        ensure!(endpoint.parse::<std::net::SocketAddr>()?.ip() == ip);
        offer
            .candidates
            .retain(|c| c.endpoint == endpoint && c.relay.is_none());
        ensure!(
            offer.candidates.len() == 1,
            "bound endpoint missing from candidate set"
        );
        offer.transports[0].candidates.clone_from(&offer.candidates);
        // A real, independently authorised subscriber owns this live encoder.
        // Only the second request joins it. Never send the incumbent's offer.
        let mut owner = None;
        if incumbent && round == 1 {
            let mut other = spec;
            other.client_id = ClientId::new("ov-incumbent");
            let live = backend.manager().create(
                other,
                PermissionSet::from_iter([Permission::View]),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            )?;
            let live = backend.start_session(&live.id)?;
            let mut local = backend.session_offer(&live)?;
            local
                .candidates
                .retain(|c| c.endpoint == endpoint && c.relay.is_none());
            ensure!(local.candidates.len() == 1);
            local.transports[0].candidates.clone_from(&local.candidates);
            let mut client =
                NativeSessionClient::connect_with_config(&local, &cert, NativeClientConfig::new())
                    .await?;
            let mut assembly = VideoAssembler::new(8 * 1024 * 1024, 4);
            let mut seen = 0;
            tokio::time::timeout(Duration::from_secs(4), async {
                loop {
                    if let ClientEvent::Media(p) = client.recv_event().await? {
                        if p.kind == ozma_protocol::ChannelKind::Video {
                            if let Some(frame) = assembly.push(&p.payload)? {
                                if seen == 0 {
                                    ensure!(frame.keyframe);
                                }
                                seen += 1;
                                if !established || seen == 12 {
                                    break;
                                }
                                paint((seen * 17) as i16)?;
                            }
                        }
                    }
                }
                Ok::<_, anyhow::Error>(())
            })
            .await??;
            owner = Some(client);
        }
        println!("{}", serde_json::to_string(&(offer, cert))?);
        std::io::stdout().flush()?;
        let period = Duration::from_secs_f64(1. / fps as f64);
        let mut timer = tokio::time::interval(period);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let stop = Instant::now() + Duration::from_secs(seconds + 10);
        let mut painted = Vec::new();
        let mut reads = Vec::new();
        let mut phase_set = false;
        let mut n = 0;
        let mut released = false;
        loop {
            ensure!(Instant::now() < stop, "sender deadline");
            tokio::select! {
                Some((seq,start,end))=samples.recv()=>{
                    reads.push((seq,start.saturating_duration_since(origin).as_micros(),end.saturating_duration_since(origin).as_micros()));
                    // Adjust only the synthetic painter, once, without receiver feedback.
                    if aligned && !phase_set && seq>=3 {
                        let mut due=start+period/2;
                        while due<=Instant::now() { due+=period; }
                        timer.reset_at(due.into());
                        phase_set=true;
                    }
                    continue;
                }
                _=timer.tick()=>{}
            }
            let (starts, viewers) = backend.shared_video_counts().await;
            if owner.is_some() && viewers == 1 && backend.shared_video_work().resident_joins == 1 {
                ensure!(starts == 1);
                owner.take().unwrap().close().await?;
                released = true;
            }
            if starts > 0 && viewers == 0 && backend.shared_video_operations().is_empty() {
                break;
            }
            let pos = ((n * 17) % 1792) as i16;
            paint(pos)?;
            painted.push((pos, origin.elapsed().as_micros()));
            n += 1;
        }
        server.abort();
        let _ = server.await;
        let w = backend.shared_video_work();
        let mut join = None;
        let mut keys = Vec::new();
        let mut encoder_id = None;
        while let Ok(event) = timings.try_recv() {
            use ozma_node::transport::AvcTiming;
            let id = match event {
                AvcTiming::Join {
                    encoder,
                    minimum,
                    at,
                } => {
                    ensure!(join
                        .replace((minimum, at.duration_since(origin).as_micros()))
                        .is_none());
                    encoder
                }
                AvcTiming::Key {
                    encoder,
                    sequence,
                    at,
                } => {
                    keys.push((sequence, at.duration_since(origin).as_micros()));
                    encoder
                }
            };
            ensure!(*encoder_id.get_or_insert(id) == id);
        }
        ensure!(join.is_some() == released);
        ensure!(released == (incumbent && round == 1));
        println!(
            "{}",
            json!({"join":join,"keys":keys,"resident_joins":w.resident_joins,"captures":w.capture_frames,"outputs":w.encoder_outputs,"keyframes":w.keyframes,"bytes":w.encoder_bytes,"refreshes":w.refresh_requests,"drained":true,"paint_flushes":painted,"reads":reads,"aligned":phase_set})
        );
        std::io::stdout().flush()?;
    }
    Ok(())
}
