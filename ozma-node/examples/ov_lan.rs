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
    use ozma_decode::{DecodeMeta, H264Decoder};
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
    let driven = args[5].ends_with("-driven");
    let observe = driven || args[5].ends_with("-observe");
    let count: usize = args[5]
        .strip_prefix("rotate-")
        .unwrap_or("3")
        .split('-')
        .next()
        .unwrap()
        .parse()?;
    ensure!((3..=8).contains(&count));
    let rotate = args[5] == "rotate" || args[5].starts_with("rotate-");
    ensure!(!rotate || seconds <= 35);
    let established = args[5] == "established";
    let incumbent = args[5] == "incumbent" || established;
    let paired_sender = args[5] == "paired" || incumbent;
    let mut tls_prepare_us = 0;
    let background_tls = std::env::var("OV_PREPARE_TLS").as_deref() == Ok("background");
    if background_tls {
        ozma_transport::quic::prepare_session_tls_in_background();
    } else if std::env::var_os("OV_PREPARE_TLS").is_some() {
        let started = Instant::now();
        ozma_transport::quic::prepare_session_tls()?;
        tls_prepare_us = started.elapsed().as_micros();
    }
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
                NativeSessionClient::connect_with_config(&offer, &cert, NativeClientConfig::new()),
            )
            .await??;
            let connected = start.elapsed().as_micros();
            let transport_us = client.transport_setup_duration().as_micros();
            if rotate {
                return handoff(client, offer, cert, start, connected, seconds, count).await;
            }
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
                    .decode_low_delay(
                        &frame.data,
                        DecodeMeta::new(0, frame.sequence, frame.keyframe),
                    )
                    .await?;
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
                json!({"index":index,"tls_prepare_us":if index==0 {tls_prepare_us}else{0},"transport_us":transport_us,"connected_us":connected,"first_packet_us":first_packet,"assembled_us":first_assembly,"first_us":frames[0].1,"elapsed_us":elapsed,"frames":frames,"recoveries_us":recoveries,"pending":pending.is_some(),"video_bytes":bytes})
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
    let sparse = std::env::var_os("OV_SPARSE_PAINT").is_some();
    let damage = std::env::var_os("OV_DAMAGE").is_some();
    let mut previous = None;
    let mut paint = |pos: i16| -> anyhow::Result<()> {
        let (left, width) = if sparse {
            previous.map_or((0, 1920), |p| (p, 128))
        } else {
            (0, 1920)
        };
        previous = Some(pos);
        for (gc, left, width) in [(black, left, width), (white, pos, 128)] {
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
        let resume = std::env::var_os("OV_RESUME_DISPATCH").is_some();
        capture.resume_on_dispatch = resume;
        let reuse_rows = std::env::var_os("OV_RGB_ROWS").is_some();
        capture.reuse_rgb_rows = reuse_rows;
        let shm = ozma_capture::x11::ShmReads::default();
        if std::env::var_os("OV_SHM").is_some() {
            capture.shm_reads = Some(shm.clone());
        }
        let registry = CaptureRegistry::new().with_x11_display(capture);
        let mut caps = NodeCapabilities::fake("ov-lan");
        caps.capture = registry.enumerate()?;
        caps.encode = vec![ozma_encode::H264SoftwareEncoder::capability()];
        let origin = Instant::now();
        let (sink, mut samples) = tokio::sync::mpsc::channel(64);
        let (phase_tx, mut phase_rx) = tokio::sync::mpsc::channel(18000);
        let trace_phases = std::env::var_os("OV_READ_PHASES").is_some();
        let (events, mut timings) = tokio::sync::mpsc::channel(if rotate { 640 } else { 128 });
        let (notice, updates) = tokio::sync::watch::channel(origin);
        let backend = SessionBackend::new(caps, ConsentPolicy::for_machine(MachineClass::Server))
            .with_capture_registry(registry)
            .with_shared_x11("ov-lan")?
            .with_x11_read_times(sink)
            .with_avc_timing(events)
            .with_parallel_avc_start();
        let backend = if trace_phases {
            backend.with_x11_read_phases(phase_tx)
        } else {
            backend
        };
        let backend = if std::env::var_os("OV_OVERLAP_CAPTURE").is_some() {
            backend.with_avc_capture_overlap()
        } else {
            backend
        };
        let provider = std::env::var("OV_AVC_PROVIDER").unwrap_or_else(|_| "cpu".into());
        let (damage_tx, mut damage_rx) = tokio::sync::mpsc::channel(18000);
        let incremental = std::env::var_os("OV_INCREMENTAL_I420").is_some();
        let (i420_tx, mut i420_rx) = tokio::sync::mpsc::channel(18000);
        let isolated = std::env::var_os("OV_ISOLATE_CPU").is_some();
        let extended = std::env::var_os("OV_EXTENDED_HOLD").is_some();
        let backend = if extended {
            backend.with_extended_avc_hold()
        } else {
            backend
        };
        let backend = if isolated {
            backend.with_isolated_cpu_avc()
        } else {
            backend
        };
        #[cfg(feature = "resident-nvenc")]
        let (auto_tx, mut auto_rx) = tokio::sync::mpsc::channel(36020);
        let backend = match provider.as_str() {
            #[cfg(feature = "resident-nvenc")]
            "auto:0" | "auto:1" | "auto:unavailable" | "auto:fault" => backend.with_adaptive_avc(
                "ov-lan",
                match provider.as_str() {
                    "auto:0" | "auto:fault" => 0,
                    "auto:1" => 1,
                    _ => 255,
                },
                auto_tx,
            )?,
            #[cfg(feature = "resident-nvenc")]
            "resident:0" | "resident:1" => {
                backend.with_shared_avc_provider(
                    "ov-lan",
                    ozma_encode::registry::AvcProvider::ResidentNvenc(
                        if provider == "resident:0" { 0 } else { 1 },
                    ),
                )?
            }
            "cpu" if std::env::var_os("OV_DIRECT_BGRA").is_some() => backend
                .with_shared_avc_provider("ov-lan", ozma_encode::registry::AvcProvider::Software)?
                .with_direct_x11_bgra("ov-lan")?,
            "cpu" => backend,
            "cuda:0" | "cuda:1" => backend.with_shared_avc_provider(
                "ov-lan",
                ozma_encode::registry::AvcProvider::Nvenc(if provider == "cuda:0" { 0 } else { 1 }),
            )?,
            _ => anyhow::bail!("unknown AVC provider"),
        };
        let backend = if damage {
            backend.with_x11_damage("ov-lan", 1920 * 1080 * 4 + 32, damage_tx)?
        } else {
            backend
        };
        let backend = if incremental {
            backend.with_incremental_i420("ov-lan", 3_110_400, i420_tx)?
        } else {
            backend
        };
        #[cfg(feature = "resident-nvenc")]
        let backend = if provider == "auto:fault" {
            backend.with_adaptive_test_failure(std::num::NonZeroU32::new(120).unwrap())?
        } else {
            backend
        };
        let backend = Arc::new(if driven {
            backend.with_x11_updates("ov-lan", updates)?
        } else {
            backend
        });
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
            let mut other = spec.clone();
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
        let mut grants = vec![session.id.clone()];
        println!("{}", serde_json::to_string(&(offer, &cert))?);
        std::io::stdout().flush()?;
        let period = Duration::from_secs_f64(1. / fps as f64);
        let mut timer = tokio::time::interval(period);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let issued = Instant::now();
        let stop =
            issued + Duration::from_secs(seconds * if rotate { count as u64 } else { 1 } + 10);
        let mut painted = Vec::new();
        let mut confirmed = Vec::new();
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
            if rotate
                && grants.len() < count
                && issued.elapsed().as_secs() >= seconds * grants.len() as u64
            {
                ensure!(starts == 1 && viewers == 1);
                let fresh = backend.manager().create(
                    spec.clone(),
                    PermissionSet::from_iter([Permission::View]),
                    SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
                )?;
                ensure!(!grants.contains(&fresh.id));
                let fresh = backend.start_session(&fresh.id)?;
                let mut next = backend.session_offer(&fresh)?;
                next.candidates
                    .retain(|c| c.endpoint == endpoint && c.relay.is_none());
                ensure!(next.candidates.len() == 1 && next.transports.len() == 1);
                next.transports[0].candidates.clone_from(&next.candidates);
                grants.push(fresh.id);
                println!("{}", serde_json::to_string(&next)?);
                std::io::stdout().flush()?;
            }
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
            if observe {
                // Round-trip on the painter's X connection. No receiver feedback.
                x.get_input_focus()?.reply()?;
                let at = Instant::now();
                confirmed.push((n, pos, at.duration_since(origin).as_micros()));
                if driven {
                    notice.send_replace(at);
                }
            }
            n += 1;
        }
        if rotate {
            ensure!(grants.len() == count && backend.shared_video_counts().await == (1, 0));
            ensure!(backend.shared_video_work().resident_joins == (count - 1) as u64);
            for id in &grants {
                ensure!(
                    backend
                        .get_session(id)
                        .is_some_and(|s| s.state.is_terminal()),
                    "grant still active"
                );
            }
        }
        server.abort();
        let _ = server.await;
        let w = backend.shared_video_work();
        let mut join = None;
        let mut handoffs = Vec::new();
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
                    if rotate {
                        handoffs.push((minimum, at.duration_since(origin).as_micros()));
                    } else {
                        ensure!(join
                            .replace((minimum, at.duration_since(origin).as_micros()))
                            .is_none());
                    }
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
        if rotate {
            ensure!(handoffs.len() == count - 1);
            let mut report = json!({"handoffs":handoffs,"terminal_grants":grants.len(),"encoders":1,"resident_joins":w.resident_joins,"captures":w.capture_frames,"outputs":w.encoder_outputs,"keyframes":w.keyframes,"bytes":w.encoder_bytes,"drained":true});
            if observe {
                if trace_phases {
                    reads.clear();
                    let mut phases = Vec::new();
                    let mut scheduling = Vec::new();
                    while let Ok((seq, marks, times)) = phase_rx.try_recv() {
                        scheduling.push((seq, times));
                        let [start, a, b, c, d, e, end] =
                            marks.map(|t| t.duration_since(origin).as_micros());
                        reads.push((seq, start, end));
                        phases.push((seq, a, b, c, d, e));
                    }
                    ensure!(
                        reads.len() == w.capture_frames as usize,
                        "incomplete read phase trace"
                    );
                    report["read_phases"] = json!(phases);
                    report["read_scheduling"] = json!(scheduling);
                }
                report["reads"] = json!(reads);
                report["updates"] = json!(confirmed);
                report["driven"] = json!(driven);
            }
            report["provider"] = json!(provider);
            report["bgra_sources"] = json!(backend.direct_bgra_sources());
            report["sparse_paint"] = json!(sparse);
            if damage {
                let mut transfers = Vec::new();
                while let Ok(row) = damage_rx.try_recv() {
                    transfers.push(row);
                }
                ensure!(
                    transfers.len() == w.capture_frames as usize,
                    "missing damage trace"
                );
                report["damage_reads"] = json!(transfers);
                if incremental {
                    let mut operations = Vec::new();
                    while let Ok(row) = i420_rx.try_recv() {
                        operations.push(row);
                    }
                    ensure!(
                        operations.len() >= w.encoder_outputs as usize && !operations.is_empty(),
                        "incomplete I420 trace"
                    );
                    report["i420_events"] = json!(operations);
                }
            }
            report["resume_on_dispatch"] = json!(resume);
            report["reuse_rgb_rows"] = json!(reuse_rows);
            report["stages"] = json!(backend.shared_avc_stages());
            report["hold_ms"] = json!(if extended { 9 } else { 4 });
            ensure!(
                report["stages"]["pipelines"] == 1,
                "incomplete pipeline accounting"
            );
            report["overlap_count"] = json!(backend.avc_overlap_count());
            report["shm_reads"] = json!(shm.count());
            if isolated {
                tokio::time::timeout(Duration::from_secs(2), async {
                    while backend.avc_cpu_workers().1 != 0 {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                })
                .await?;
                ensure!(backend.avc_cpu_workers() == (1, 0));
                report["cpu_workers"] = json!(backend.avc_cpu_workers());
            }
            #[cfg(feature = "resident-nvenc")]
            if provider.starts_with("auto:") {
                use ozma_node::transport::ProviderEvent;
                let releasing = Instant::now();
                backend.wait_for_adaptive_release().await?;
                report["release_wait_us"] = json!(releasing.elapsed().as_micros());
                let mut outputs = Vec::new();
                let mut published = std::collections::BTreeSet::new();
                let mut decisions = Vec::new();
                while let Ok(event) = auto_rx.try_recv() {
                    match event {
                        ProviderEvent::Probe(rows) => report["auto_probe"] = json!(rows),
                        ProviderEvent::Fault(seq) => report["auto_fault"] = json!(seq),
                        ProviderEvent::Published(seq) => {
                            ensure!(published.insert(seq));
                        }
                        ProviderEvent::Output(seq, id, key, us) => outputs.push((seq, id, key, us)),
                        ProviderEvent::Decision(reason, cpu, gpu) => {
                            decisions.push((reason, cpu, gpu))
                        }
                    }
                }
                let (emitted, discarded): (Vec<_>, Vec<_>) =
                    outputs.into_iter().partition(|e| published.contains(&e.0));
                ensure!(
                    published.len() == w.encoder_outputs as usize
                        && emitted.len() == published.len()
                );
                report["auto_events"] = json!(emitted);
                report["auto_unpublished"] = json!(discarded);
                report["auto_decisions"] = json!(decisions);
            }
            println!("{report}");
            return Ok(());
        }
        println!(
            "{}",
            json!({"shm_reads":shm.count(),"overlap_count":backend.avc_overlap_count(),"tls_prepare_us":if round==0 {tls_prepare_us}else{0},"join":join,"keys":keys,"resident_joins":w.resident_joins,"captures":w.capture_frames,"outputs":w.encoder_outputs,"keyframes":w.keyframes,"bytes":w.encoder_bytes,"refreshes":w.refresh_requests,"drained":true,"paint_flushes":painted,"reads":reads,"aligned":phase_set})
        );
        std::io::stdout().flush()?;
    }
    Ok(())
}

// Keep the old receiver active through the successor's first independent decode.
#[cfg(target_os = "linux")]
async fn handoff(
    active: ozma_client::NativeSessionClient,
    initial: ozma_protocol::SessionOffer,
    cert: Vec<u8>,
    start: std::time::Instant,
    connected: u128,
    seconds: u64,
    count: usize,
) -> anyhow::Result<()> {
    use anyhow::ensure;
    use ozma_client::{handoff::AvcHandoff, NativeClientConfig, NativeSessionClient};
    use ozma_protocol::SessionOffer;
    use std::time::{Duration, Instant};
    let mut ids = vec![initial.session_id];
    let mut frames = Vec::new();
    let mut switches = Vec::new();
    let transport_us = active.transport_setup_duration().as_micros();
    let mut receiver = AvcHandoff::new(active)?;
    let mut last = None;
    let mut last_at = start;
    for index in 0..count {
        // Abort a late handoff well before the outgoing 60-second grant expires.
        let deadline = start
            + Duration::from_secs(
                seconds * (index + 1) as u64 + if index < count - 1 { 8 } else { 0 },
            );
        let replacement = async {
            if index == count - 1 {
                std::future::pending::<()>().await;
            }
            let next = tokio::task::spawn_blocking(|| -> anyhow::Result<SessionOffer> {
                let mut line = String::new();
                std::io::stdin().read_line(&mut line)?;
                Ok(serde_json::from_str(&line)?)
            })
            .await??;
            ensure!(
                !ids.contains(&next.session_id)
                    && next.candidates.len() == 1
                    && next.candidates[0].endpoint == initial.candidates[0].endpoint
                    && next.candidates[0].relay.is_none()
            );
            ids.push(next.session_id.clone());
            let requested = Instant::now();
            let client =
                NativeSessionClient::connect_with_config(&next, &cert, NativeClientConfig::new())
                    .await?;
            Ok::<_, anyhow::Error>((client, requested))
        };
        tokio::pin!(replacement);
        let mut incoming = None;
        loop {
            let frame = tokio::select! {
                _=tokio::time::sleep_until(deadline.into())=>{ensure!(index==count-1);break;},
                result=&mut replacement,if incoming.is_none()=>{
                    let (client,requested)=result?;
                    receiver.stage(client)?;
                    incoming=Some(requested);
                    continue;
                },
                e=receiver.recv()=>e?,
            };
            let new = frame.switched;
            let pic = frame.picture;
            let now = frame.decoded_at;
            ensure!((pic.width, pic.height) == (1920, 1080));
            let marker = pic.yuv.y[..1920]
                .iter()
                .position(|v| *v > 180)
                .unwrap_or(1920);
            if new {
                let requested = incoming.take().unwrap();
                ensure!(last.is_some() && marker < 1920);
                switches.push((
                    frame.sequence,
                    now.duration_since(requested).as_micros(),
                    last.unwrap(),
                    now.duration_since(last_at).as_micros(),
                ));
            }
            if frame.emit {
                ensure!(frames.len() < 18000);
                frames.push((
                    frame.sequence,
                    now.duration_since(start).as_micros(),
                    marker,
                    frame.decode_time.as_micros(),
                    frame.keyframe,
                ));
                last = Some(frame.sequence);
                last_at = now;
            }
            if new {
                break;
            }
        }
    }
    ensure!(switches.len() == count - 1 && last_at.elapsed() < Duration::from_secs(1));
    let bytes = receiver.video_bytes();
    receiver.close().await?;
    println!(
        "{}",
        serde_json::json!({"switches":switches,"frames":frames,"first_us":frames[0].1,"transport_us":transport_us,"connected_us":connected,"elapsed_us":start.elapsed().as_micros(),"video_bytes":bytes,"pending":false,"recoveries_us":[]})
    );
    Ok(())
}
