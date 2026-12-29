// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Run only on a disposable Xvfb. No camera, input, audio or desktop access.
#![cfg(target_os = "linux")]
use ozma_api::NodeBackend;
use ozma_auth::{ConsentPolicy, MachineClass};
use ozma_capture::{x11::X11CaptureConfig, CaptureRegistry};
use ozma_client::{ClientEvent, NativeClientConfig, NativeSessionClient, VideoAssembler};
use ozma_decode::{DecodeMeta, H264Decoder, VideoDecoder};
use ozma_node::{backend::SessionBackend, transport::QuicRuntime};
use ozma_protocol::{
    ClientId, EncoderBackend, NodeCapabilities, Permission, PermissionSet, SessionSpec, TrackId,
    TrackKind, TrackSpec,
};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use x11rb::{
    connection::Connection,
    protocol::xproto::{ConnectionExt, CreateGCAux, ImageFormat, Rectangle},
};

fn receiver() -> Box<dyn VideoDecoder> {
    #[cfg(feature = "ffmpeg-avc")]
    if std::env::var_os("OV_FFMPEG_AVC").is_some() {
        let decoder = ozma_decode::FfmpegAvc::new().unwrap();
        println!("ffmpeg_avc=1");
        return Box::new(decoder);
    }
    Box::new(H264Decoder::new().unwrap())
}

struct Clock(Instant);

impl tracing_subscriber::fmt::time::FormatTime for Clock {
    fn format_time(&self, w: &mut tracing_subscriber::fmt::format::Writer<'_>) -> std::fmt::Result {
        write!(w, "tick_us={}", self.0.elapsed().as_micros())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires dedicated OV_TEST_XVFB display and FFmpeg"]
async fn native_first_picture() {
    let origin = Instant::now();
    let offset = std::env::var("OV_PHASE_US")
        .ok()
        .map(|v| v.parse::<u64>().unwrap());
    tracing_subscriber::fmt()
        .with_timer(Clock(origin))
        .with_target(true)
        .with_ansi(false)
        .with_env_filter(if offset.is_some() {
            "ozma_video::startup=debug,ozma_video::phase=debug"
        } else {
            "ozma_video::startup=debug"
        })
        .init();
    let sessions = std::env::var("OV_PROCESS_SESSIONS")
        .map(|n| n.parse::<usize>().unwrap())
        .unwrap_or(1);
    assert!((1..=10).contains(&sessions));
    for index in 0..sessions {
        println!("process_session={index}");
        // Only the process and runtime survive; never carry offers, grants,
        // decoder references, or a previous capture into the next session.
        run_session(origin, offset).await;
    }
}

async fn run_session(origin: Instant, offset: Option<u64>) {
    let display = std::env::var("OV_TEST_XVFB").expect("use dedicated Xvfb");
    let (x, _) = x11rb::connect(Some(&display)).unwrap();
    let screens = &x.setup().roots;
    assert_eq!(screens.len(), 2, "requires isolated two-screen Xvfb");
    let source = screens[0].root;
    let viewer = screens[1].root;
    let (width, height) = (screens[0].width_in_pixels, screens[0].height_in_pixels);
    assert!(matches!((width, height), (640, 480) | (1920, 1080)));
    assert_eq!(
        (width, height),
        (screens[1].width_in_pixels, screens[1].height_in_pixels)
    );
    let paint = x.generate_id().unwrap();
    let gc = x.generate_id().unwrap();
    x.create_gc(paint, source, &CreateGCAux::new().foreground(0xffffff))
        .unwrap()
        .check()
        .unwrap();
    x.create_gc(gc, viewer, &CreateGCAux::new().foreground(0))
        .unwrap()
        .check()
        .unwrap();
    let area = [Rectangle {
        x: 0,
        y: 0,
        width,
        height,
    }];
    x.poly_fill_rectangle(source, paint, &area)
        .unwrap()
        .check()
        .unwrap();
    x.poly_fill_rectangle(viewer, gc, &area)
        .unwrap()
        .check()
        .unwrap();
    let fps = if std::env::var_os("OV_MOTION_60").is_some() {
        assert!(std::env::var_os("OV_MOTION_SECONDS").is_some());
        60
    } else {
        30
    };
    let mut capture = X11CaptureConfig::new(display)
        .with_identity("ov-test", "fixture")
        .with_dimensions(width.into(), height.into())
        .with_fps(fps);
    capture.fast_start = std::env::var_os("OV_FAST").is_some();
    let native = capture.fast_start;
    let expect_shared = native && std::env::var_os("OV_PRIVATE_JOIN").is_none();
    let mixed = std::env::var_os("OV_MIXED").is_some();
    let mut caps = NodeCapabilities::fake("video-start");
    caps.encode[0].backend = EncoderBackend::Software;
    let sharing = std::env::var_os("OV_SHARED").is_some();
    let registry = CaptureRegistry::new().with_x11_display(capture);
    caps.capture = registry.enumerate().unwrap();
    if fps == 60 {
        caps.encode = vec![ozma_encode::H264SoftwareEncoder::capability()];
    }
    let backend = SessionBackend::new(caps, ConsentPolicy::for_machine(MachineClass::Server))
        .with_capture_registry(registry);
    let local = std::env::var_os("OV_LOCAL_I420").is_some();
    let uncached = std::env::var_os("OV_ZERO_BUDGET").is_some();
    let backend = Arc::new(if sharing {
        let backend = backend.with_shared_x11("ov-test").unwrap();
        let backend = if let Ok(bytes) = std::env::var("OV_JOIN_BYTES") {
            let budget = ozma_video::join::JoinBudget {
                surface_bytes: bytes.parse().unwrap(),
                spacing: Duration::from_millis(300),
                max_age: Duration::from_millis(20),
                freshness: Duration::from_millis(100),
            };
            if let Ok(limit) = std::env::var("OV_CPU_LIMIT") {
                backend.with_x11_headroom(
                    budget,
                    ozma_video::join::Headroom {
                        max_millicores: limit.parse().unwrap(),
                        max_rss: std::env::var("OV_RSS_LIMIT")
                            .map_or(512 * 1024 * 1024, |n| n.parse().unwrap()),
                        min_available: 256 * 1024 * 1024,
                        max_stall: 100,
                    },
                )
            } else {
                backend.with_x11_join_budget(budget)
            }
        } else if std::env::var_os("OV_IMMEDIATE_JOIN").is_some() {
            backend.with_immediate_x11_join()
        } else {
            backend
        };
        let backend = if std::env::var_os("OV_PARALLEL_START").is_some() {
            backend.with_parallel_avc_start()
        } else {
            backend
        };
        let backend = if uncached {
            backend
        } else {
            backend.with_i420_budget(64 * 1024 * 1024)
        };
        if local {
            backend.with_encoder_local_i420()
        } else {
            backend
        }
    } else {
        backend
    });
    let runtime = QuicRuntime::bind_on("127.0.0.1:0".parse().unwrap()).unwrap();
    let certificate = runtime.certificate_der().to_vec();
    backend.configure_transport(runtime.endpoint(), runtime.fingerprint());
    let server = tokio::spawn(ozma_node::transport::run(runtime, backend.clone()));
    let spec = SessionSpec {
        client_id: ClientId::new("ov-client"),
        principal: "fixture".into(),
        tracks: vec![TrackSpec {
            track_id: TrackId::new("video0"),
            kind: TrackKind::Capture,
            source_id: Some("ov-test".into()),
            display: None,
            format: None,
            mode: None,
            hdr: false,
        }],
        audio: Default::default(),
        input: Default::default(),
        privacy: Default::default(),
        transport: Default::default(),
        quality: (fps == 60).then_some(ozma_protocol::QualityPreference {
            max_fps: fps,
            max_bitrate_kbps: 2000,
        }),
        ttl_seconds: 60,
    };
    assert_eq!(backend.effective_max_fps(&spec), fps);
    println!("admitted_fps={fps}");
    let start = Instant::now();
    let session = backend
        .manager()
        .create(
            spec.clone(),
            PermissionSet::from_iter([Permission::View]),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        )
        .unwrap();
    let session = backend.start_session(&session.id).unwrap();
    let offer = backend.session_offer(&session).unwrap();
    assert_eq!(offer.candidates.len(), 1);
    assert!(offer.candidates[0].endpoint.starts_with("127.0.0.1:"));
    let authorized = start.elapsed();
    eprintln!("offer ready {authorized:?}");
    let mut client = tokio::time::timeout(
        Duration::from_secs(8),
        NativeSessionClient::connect_with_config(&offer, &certificate, NativeClientConfig::new()),
    )
    .await
    .unwrap()
    .unwrap();
    let connected = start.elapsed();
    let mut assembler = VideoAssembler::new(8 * 1024 * 1024, 4);
    let mut decoder = receiver();
    let mut first = None;
    let mut displayed = None;
    let receive = async {
        loop {
            match client.recv_event().await.unwrap() {
                ClientEvent::Media(packet) if packet.kind == ozma_protocol::ChannelKind::Video => {
                    first.get_or_insert_with(|| start.elapsed());
                    let Some(frame) = assembler.push(&packet.payload).unwrap() else {
                        continue;
                    };
                    if displayed.is_none() {
                        assert!(frame.keyframe);
                    }
                    let assembled = start.elapsed();
                    let picture = decoder
                        .decode(
                            &frame.data,
                            DecodeMeta::new(frame.sequence, 0, frame.keyframe),
                        )
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(
                        (picture.width, picture.height),
                        (width.into(), height.into())
                    );
                    if let Some(time) = displayed {
                        if picture.to_rgb()[3 * (8 * usize::from(width) + 8)..][..3]
                            .iter()
                            .all(|&v| v < 30)
                        {
                            let gap: Duration = start.elapsed() - time;
                            println!("changed_us={}", gap.as_micros());
                            break;
                        }
                        continue;
                    }
                    let decoded = start.elapsed();
                    let mut pixels = picture.to_rgba();
                    for pixel in pixels.as_chunks_mut::<4>().0 {
                        pixel.swap(0, 2);
                    }
                    for (i, chunk) in pixels.chunks(usize::from(width) * 4 * 24).enumerate() {
                        x.put_image(
                            ImageFormat::Z_PIXMAP,
                            viewer,
                            gc,
                            width,
                            24,
                            0,
                            (24 * i) as i16,
                            0,
                            24,
                            chunk,
                        )
                        .unwrap();
                    }
                    let check = x
                        .get_image(ImageFormat::Z_PIXMAP, viewer, 8, 8, 1, 1, u32::MAX)
                        .unwrap()
                        .reply()
                        .unwrap();
                    assert!(
                        check.data[..3].iter().all(|&v| v > 225),
                        "missing source marker"
                    );
                    println!("authorized_us={} connected_us={} first_byte_us={} assembled_us={} decoded_us={} displayed_us={} sequence={}",authorized.as_micros(),connected.as_micros(),first.unwrap().as_micros(),assembled.as_micros(),decoded.as_micros(),start.elapsed().as_micros(),frame.sequence);
                    displayed = Some(start.elapsed());
                    x.change_gc(
                        paint,
                        &x11rb::protocol::xproto::ChangeGCAux::new().foreground(0),
                    )
                    .unwrap();
                    x.poly_fill_rectangle(source, paint, &area)
                        .unwrap()
                        .check()
                        .unwrap();
                }
                event @ (ClientEvent::Error { .. }
                | ClientEvent::Closed { .. }
                | ClientEvent::Bye { .. }) => panic!("{event:?}"),
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), receive)
        .await
        .unwrap();
    if let Ok(seconds) = std::env::var("OV_MOTION_SECONDS") {
        let seconds = seconds.parse::<u64>().unwrap();
        assert!((4..=45).contains(&seconds) && expect_shared && sharing && uncached);
        let mut other = spec.clone();
        other.client_id = ClientId::new("motion-second");
        let second = backend
            .manager()
            .create(
                other,
                PermissionSet::from_iter([Permission::View]),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
            )
            .unwrap();
        let second = backend.start_session(&second.id).unwrap();
        let mut sub = NativeSessionClient::connect_with_config(
            &backend.session_offer(&second).unwrap(),
            &certificate,
            NativeClientConfig::new(),
        )
        .await
        .unwrap();
        let mut assembly = VideoAssembler::new(8 * 1024 * 1024, 4);
        let first = next_picture(&mut sub, &mut assembly).await;
        assert!(first.keyframe);
        let mut independent = receiver();
        independent
            .decode(&first.data, DecodeMeta::new(0, first.sequence, true))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(backend.shared_video_counts().await, (1, 2));
        let loss = std::env::var_os("OV_DROP").is_some();
        let begin = Instant::now();
        let until = begin + Duration::from_secs(seconds);
        let cpu = process_cpu_us();
        let paint_motion = async {
            let mut interval =
                tokio::time::interval(Duration::from_nanos(1_000_000_000 / u64::from(fps)));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut old = 0;
            for i in 0..seconds * u64::from(fps) {
                interval.tick().await;
                if Instant::now() >= until {
                    break;
                }
                let pos = ((i * 17) % (width as u64 - 128)) as i16;
                for (left, color) in [(old, 0), (pos, 0xffffff)] {
                    x.change_gc(
                        paint,
                        &x11rb::protocol::xproto::ChangeGCAux::new().foreground(color),
                    )
                    .unwrap();
                    x.poly_fill_rectangle(
                        source,
                        paint,
                        &[Rectangle {
                            x: left,
                            y: 0,
                            width: 128,
                            height,
                        }],
                    )
                    .unwrap();
                }
                x.flush().unwrap();
                old = pos;
            }
        };
        let drain = async |c: &mut NativeSessionClient,
                           a: &mut VideoAssembler,
                           d: &mut Box<dyn VideoDecoder>,
                           index: u8| {
            let mut prev = None;
            let mut pending = None;
            let mut drops = 0;
            let mut recoveries = 0;
            let mut next_drop = begin + Duration::from_secs(1);
            let mut count = 0;
            while let Ok(event) = tokio::time::timeout_at(until.into(), c.recv_event()).await {
                if Instant::now() >= until {
                    break;
                }
                match event.unwrap() {
                    ClientEvent::Media(packet)
                        if packet.kind == ozma_protocol::ChannelKind::Video =>
                    {
                        let (header, _) =
                            ozma_protocol::media::VideoFragmentHeader::parse(&packet.payload)
                                .unwrap();
                        if index == 1
                            && loss
                            && pending.is_none()
                            && Instant::now() >= next_drop
                            && next_drop < until - Duration::from_millis(500)
                            && header.index == 0
                        {
                            pending = Some((header.frame_sequence, Instant::now()));
                            next_drop += Duration::from_secs(2);
                            drops += 1;
                            c.request_video_refresh().await.unwrap();
                            continue;
                        }
                        let Some(frame) = a.push(&packet.payload).unwrap() else {
                            continue;
                        };
                        if let Some((lost, _)) = pending {
                            if frame.sequence <= lost || !frame.keyframe {
                                continue;
                            }
                        }
                        assert!(prev.is_none_or(|n| n < frame.sequence));
                        let picture = d
                            .decode(
                                &frame.data,
                                DecodeMeta::new(0, frame.sequence, frame.keyframe),
                            )
                            .await
                            .unwrap()
                            .unwrap();
                        let now = Instant::now();
                        if let Some((_, at)) = pending.take() {
                            println!("recovery_us={}", now.duration_since(at).as_micros());
                            recoveries += 1;
                        }
                        let marker = picture.yuv.y[..width as usize]
                            .iter()
                            .position(|&v| v > 180)
                            .unwrap_or(width as usize);
                        println!(
                            "motion_view={index} motion_seq={} motion_tick={} marker={marker}",
                            frame.sequence,
                            now.duration_since(origin).as_micros()
                        );
                        prev = Some(frame.sequence);
                        count += 1;
                    }
                    ClientEvent::Closed { .. }
                    | ClientEvent::Error { .. }
                    | ClientEvent::Bye { .. } => panic!("motion viewer lost"),
                    _ => {}
                }
            }
            assert!(count > 0);
            assert_eq!(drops, recoveries);
            if index == 1 && loss {
                assert!(drops > 0);
            }
        };
        println!("motion_start={}", begin.duration_since(origin).as_micros());
        tokio::join!(
            paint_motion,
            drain(&mut client, &mut assembler, &mut decoder, 0),
            drain(&mut sub, &mut assembly, &mut independent, 1)
        );
        println!("motion_cpu={}", process_cpu_us() - cpu);
        sub.close().await.unwrap();
        client.close().await.unwrap();
        wait_count(&backend, 1, 0).await;
        tokio::time::timeout(Duration::from_secs(3), async {
            while backend.shared_capture_counts() != (1, 0)
                || !backend.shared_video_operations().is_empty()
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        server.abort();
        return;
    }
    if let Ok(count) = std::env::var("OV_FANOUT") {
        let count: usize = count.parse().unwrap();
        let explicit = std::env::var_os("OV_EXPLICIT_DEFAULTS").is_some();
        assert!((2..=64).contains(&count) && expect_shared && sharing && uncached);
        let mut newcomers = tokio::task::JoinSet::new();
        let barrier = Arc::new(tokio::sync::Barrier::new(count));
        let cpu = process_cpu_us();
        let begin = Instant::now();
        for i in 1..count {
            let backend = backend.clone();
            let barrier = barrier.clone();
            let certificate = certificate.clone();
            let mut other = spec.clone();
            other.client_id = ClientId::new(format!("fanout-{i}"));
            if explicit && i % 4 == 2 {
                other.quality = Some(ozma_protocol::QualityPreference {
                    max_fps: 30,
                    max_bitrate_kbps: 2000,
                });
            }
            if mixed && i % 2 == 1 {
                other.quality = Some(ozma_protocol::QualityPreference {
                    max_fps: 15,
                    max_bitrate_kbps: 1000,
                });
            }
            newcomers.spawn(async move {
                barrier.wait().await;
                let join = Instant::now();
                let session = backend
                    .manager()
                    .create(
                        other,
                        PermissionSet::from_iter([Permission::View]),
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap()
                            .as_secs(),
                    )
                    .unwrap();
                let session = backend.start_session(&session.id).unwrap();
                let offer = backend.session_offer(&session).unwrap();
                let mut sub = NativeSessionClient::connect_with_config(
                    &offer,
                    &certificate,
                    NativeClientConfig::new(),
                )
                .await
                .unwrap();
                let mut assembly = VideoAssembler::new(8 * 1024 * 1024, 4);
                let mut independent = receiver();
                let mut prev = None;
                for n in 0..4 {
                    let frame = next_picture(&mut sub, &mut assembly).await;
                    assert!(prev.map_or(frame.keyframe, |seq| frame.sequence > seq));
                    prev = Some(frame.sequence);
                    let decoded = independent
                        .decode(
                            &frame.data,
                            DecodeMeta::new(0, frame.sequence, frame.keyframe),
                        )
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(decoded.yuv.y[0] < 40);
                    if n == 0 {
                        println!(
                            "viewer={i} first_us={} first_seq={}",
                            join.elapsed().as_micros(),
                            frame.sequence
                        );
                    }
                }
                // Keep transport and decoder alive until every peer has joined.
                (sub, independent)
            });
        }
        barrier.wait().await;
        let mut peers = Vec::new();
        tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(result) = newcomers.join_next().await {
                peers.push(result.unwrap());
            }
        })
        .await
        .unwrap();
        let encoders = if mixed { 2 } else { 1 };
        assert_eq!(backend.shared_video_counts().await, (encoders, count));
        let work = backend.shared_video_work();
        assert_eq!(work.resident_joins, count as u64 - encoders);
        println!(
            "resident_joins={} keyframes={} outputs={} viewer_frames={}",
            work.resident_joins, work.keyframes, work.encoder_outputs, work.viewer_frames
        );
        assert_eq!(backend.shared_capture_counts(), (1, 1));
        assert_eq!(
            backend.shared_video_operations().len(),
            1 + 2 * encoders as usize + count
        );
        let elapsed = begin.elapsed().as_micros();
        let cpu_us = process_cpu_us() - cpu;
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let peak = status
            .lines()
            .find(|s| s.starts_with("VmHWM:"))
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap();
        println!(
            "viewers={count} encoders={encoders} wall_us={elapsed} cpu_us={cpu_us} peak_kib={peak}"
        );
        for (mut sub, _) in peers {
            sub.close().await.unwrap();
        }
        wait_count(&backend, encoders, 1).await;
        x.change_gc(
            paint,
            &x11rb::protocol::xproto::ChangeGCAux::new().foreground(0xffffff),
        )
        .unwrap();
        x.poly_fill_rectangle(source, paint, &area)
            .unwrap()
            .check()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let frame = next_picture(&mut client, &mut assembler).await;
                let picture = decoder
                    .decode(
                        &frame.data,
                        DecodeMeta::new(0, frame.sequence, frame.keyframe),
                    )
                    .await
                    .unwrap()
                    .unwrap();
                if picture.yuv.y[0] > 210 {
                    break;
                }
            }
        })
        .await
        .unwrap();
        client.close().await.unwrap();
        wait_count(&backend, encoders, 0).await;
        tokio::time::timeout(Duration::from_secs(3), async {
            while backend.shared_capture_counts() != (1, 0)
                || !backend.shared_video_operations().is_empty()
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        server.abort();
        return;
    }
    if std::env::var_os("OV_CHURN").is_some() {
        assert!(expect_shared && sharing && uncached && offset.is_some());
        let (stop, mut done) = tokio::sync::oneshot::channel::<()>();
        let incumbent = tokio::spawn(async move {
            let mut previous = None;
            loop {
                let frame = tokio::select! {
                    _=&mut done=>break,
                    frame=next_picture(&mut client,&mut assembler)=>frame,
                };
                let seq = frame.sequence;
                assert!(previous.is_none_or(|p| seq > p));
                previous = Some(seq);
                let picture = decoder
                    .decode(&frame.data, DecodeMeta::new(0, seq, frame.keyframe))
                    .await
                    .unwrap()
                    .unwrap();
                let luma = picture.yuv.y[0];
                println!(
                    "incumbent_seq={seq} decoded_tick={} luma={luma}",
                    origin.elapsed().as_micros()
                );
            }
            client.close().await.unwrap();
        });
        let cpu = process_cpu_us();
        let begin = Instant::now();
        println!("churn_start={}", begin.duration_since(origin).as_micros());
        for i in 0..20u64 {
            // Sweep a 30 Hz slot over 20 joins, with a common absolute clock.
            let at = begin + Duration::from_micros(i * 200_000 + (i * 7 % 20) * 1_000_000 / 600);
            tokio::time::sleep_until(at.into()).await;
            let white = i % 2 == 0;
            x.change_gc(
                paint,
                &x11rb::protocol::xproto::ChangeGCAux::new().foreground(if white {
                    0xffffff
                } else {
                    0
                }),
            )
            .unwrap();
            x.poly_fill_rectangle(source, paint, &area)
                .unwrap()
                .check()
                .unwrap();
            let join = Instant::now();
            let mut other = spec.clone();
            other.client_id = ClientId::new(format!("churn-{i}"));
            other.quality = Some(ozma_protocol::QualityPreference {
                max_fps: 15,
                max_bitrate_kbps: 1000,
            });
            let second = backend
                .manager()
                .create(
                    other,
                    PermissionSet::from_iter([Permission::View]),
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_secs(),
                )
                .unwrap();
            let second = backend.start_session(&second.id).unwrap();
            let offer = backend.session_offer(&second).unwrap();
            let mut sub = NativeSessionClient::connect_with_config(
                &offer,
                &certificate,
                NativeClientConfig::new(),
            )
            .await
            .unwrap();
            let mut assembly = VideoAssembler::new(8 * 1024 * 1024, 4);
            let mut independent = receiver();
            let frame = next_picture(&mut sub, &mut assembly).await;
            assert!(frame.keyframe);
            let first = independent
                .decode(&frame.data, DecodeMeta::new(0, frame.sequence, true))
                .await
                .unwrap()
                .unwrap();
            let elapsed = join.elapsed().as_micros();
            assert!(if white {
                first.yuv.y[0] > 210
            } else {
                first.yuv.y[0] < 40
            });
            assert_eq!(backend.shared_video_counts().await, (i + 2, 2));
            println!(
                "churn_join={i} request_tick={} join_us={elapsed} first_seq={}",
                join.duration_since(origin).as_micros(),
                frame.sequence
            );
            sub.close().await.unwrap();
            wait_count(&backend, i + 2, 1).await;
            assert_eq!(backend.shared_capture_counts(), (1, 1));
            assert_eq!(backend.shared_video_operations().len(), 4);
        }
        tokio::time::sleep_until((begin + Duration::from_secs(4)).into()).await;
        let end = origin.elapsed().as_micros();
        let cpu_us = process_cpu_us() - cpu;
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let peak = status
            .lines()
            .find(|s| s.starts_with("VmHWM:"))
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap();
        println!("churn_end={end} cpu_us={cpu_us} peak_kib={peak}");
        stop.send(()).unwrap();
        incumbent.await.unwrap();
        wait_count(&backend, 21, 0).await;
        tokio::time::timeout(Duration::from_secs(3), async {
            while backend.shared_capture_counts() != (1, 0)
                || !backend.shared_video_operations().is_empty()
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        server.abort();
        return;
    }
    if sharing {
        let before_delay = Instant::now();
        if let Some(delay) = offset.filter(|&v| v > 0) {
            tokio::time::sleep(Duration::from_micros(delay)).await;
        }
        let join = Instant::now();
        let mut other = spec.clone();
        other.client_id = ClientId::new("ov-second");
        if mixed {
            other.quality = Some(ozma_protocol::QualityPreference {
                max_fps: 15,
                max_bitrate_kbps: 1000,
            });
        }
        if !expect_shared && native {
            other.principal = "separate-fixture".into();
        }
        let second = backend
            .manager()
            .create(
                other,
                PermissionSet::from_iter([Permission::View]),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
            )
            .unwrap();
        let second = backend.start_session(&second.id).unwrap();
        let offer = backend.session_offer(&second).unwrap();
        let mut subscriber = NativeSessionClient::connect_with_config(
            &offer,
            &certificate,
            NativeClientConfig::new(),
        )
        .await
        .unwrap();
        let connected = join.elapsed();
        let mut assembly = VideoAssembler::new(8 * 1024 * 1024, 4);
        let mut independent = receiver();
        let joined = next_picture(&mut subscriber, &mut assembly).await;
        let assembled = join.elapsed();
        assert!(joined.keyframe);
        assert_eq!(joined.sequence > 0, expect_shared);
        let first = independent
            .decode(&joined.data, DecodeMeta::new(joined.sequence, 0, true))
            .await
            .unwrap()
            .unwrap();
        let decoded = join.elapsed();
        if let Some(delay) = offset {
            println!(
                "offset_us={delay} actual_delay_us={} join_tick_us={} join_assembled_us={}",
                join.duration_since(before_delay).as_micros(),
                join.duration_since(origin).as_micros(),
                assembled.as_micros()
            );
        }
        assert!(first.to_rgb()[..3].iter().all(|&v| v < 30));
        let starts = if expect_shared && !mixed { 1 } else { 2 };
        let acquisitions = if expect_shared { 1 } else { 2 };
        assert_eq!(
            backend.shared_capture_counts(),
            (acquisitions, acquisitions)
        );
        println!("capture_starts={acquisitions} encoder_starts={starts}");
        assert_eq!(backend.shared_video_counts().await, (starts, 2));
        use ozma_video::operations::Operation;
        let nodes = backend.shared_video_operations();
        let count = |predicate: fn(Operation) -> bool| {
            nodes.iter().filter(|n| predicate(n.operation)).count() as u64
        };
        assert_eq!(count(|o| matches!(o, Operation::Capture(_))), acquisitions);
        assert_eq!(count(|o| matches!(o, Operation::Avc { .. })), starts);
        assert_eq!(count(|o| o == Operation::Delivery), 2);
        let conversions = if local || uncached {
            starts
        } else {
            acquisitions
        };
        assert_eq!(count(|o| o == Operation::HostI420), conversions);
        let reserved_bytes = nodes.iter().map(|n| n.reserved_bytes).sum::<u64>();
        assert_eq!(
            reserved_bytes,
            if uncached {
                0
            } else {
                conversions * 9 * u64::from(width) * u64::from(height)
            }
        );
        println!("reserved_bytes={reserved_bytes}");
        if mixed {
            // Drain both clients concurrently. Compare source sequence spans
            // while both encoders are active; the second has half the ceiling.
            let measure = async |c: &mut NativeSessionClient,
                                 a: &mut VideoAssembler,
                                 d: &mut Box<dyn VideoDecoder>| {
                let mut begin = None;
                let mut last = 0;
                for _ in 0..7 {
                    let frame = next_picture(c, a).await;
                    begin.get_or_insert(frame.sequence);
                    assert!(frame.sequence > last);
                    last = frame.sequence;
                    d.decode(&frame.data, DecodeMeta::new(last, 0, frame.keyframe))
                        .await
                        .unwrap()
                        .unwrap();
                }
                last - begin.unwrap()
            };
            let cpu = process_cpu_us();
            let wall = Instant::now();
            let (full, half) = tokio::join!(
                measure(&mut client, &mut assembler, &mut decoder),
                measure(&mut subscriber, &mut assembly, &mut independent)
            );
            let wall_us = wall.elapsed().as_micros();
            let cpu_us = process_cpu_us() - cpu;
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            let peak_kib = status
                .lines()
                .find(|s| s.starts_with("VmHWM:"))
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap();
            println!("full_span={full} half_span={half} cpu_us={cpu_us} wall_us={wall_us} peak_kib={peak_kib}");
            let (converted, reused) = backend.i420_counts();
            println!("converted={converted} reused={reused}");
            assert_eq!(converted > 0, !uncached);
            assert_eq!(reused > 0, expect_shared && !local && !uncached);
            assert!(
                half >= 10,
                "15 fps encoder exceeded expected cadence: {half}"
            );
        }
        println!(
            "join_connected_us={} join_decoded_us={} join_sequence={}",
            connected.as_micros(),
            decoded.as_micros(),
            joined.sequence
        );
        client.close().await.unwrap();
        wait_count(&backend, starts, 1).await;
        x.change_gc(
            paint,
            &x11rb::protocol::xproto::ChangeGCAux::new().foreground(0xffffff),
        )
        .unwrap();
        x.poly_fill_rectangle(source, paint, &area)
            .unwrap()
            .check()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let frame = next_picture(&mut subscriber, &mut assembly).await;
                let picture = independent
                    .decode(
                        &frame.data,
                        DecodeMeta::new(frame.sequence, 0, frame.keyframe),
                    )
                    .await
                    .unwrap()
                    .unwrap();
                if picture.to_rgb()[..3].iter().all(|&v| v > 225) {
                    break;
                }
            }
        })
        .await
        .unwrap();
        subscriber.close().await.unwrap();
        wait_count(&backend, starts, 0).await;
        tokio::time::timeout(Duration::from_secs(3), async {
            while backend.shared_capture_counts() != (acquisitions, 0)
                || !backend.shared_video_operations().is_empty()
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    } else {
        client.close().await.unwrap();
    }
    server.abort();
}

fn process_cpu_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts points to writable storage for the duration of the call.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) },
        0
    );
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}

async fn wait_count(backend: &SessionBackend, starts: u64, n: usize) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while backend.shared_video_counts().await != (starts, n)
            || backend.active_shared_video_pipelines() != u64::from(n != 0)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

async fn next_picture(
    client: &mut NativeSessionClient,
    assembly: &mut VideoAssembler,
) -> ozma_client::VideoFrame {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match client.recv_event().await.unwrap() {
                ClientEvent::Media(packet) if packet.kind == ozma_protocol::ChannelKind::Video => {
                    if let Some(frame) = assembly.push(&packet.payload).unwrap() {
                        return frame;
                    }
                }
                ClientEvent::Closed { .. }
                | ClientEvent::Error { .. }
                | ClientEvent::Bye { .. } => panic!("subscriber disconnected"),
                _ => {}
            }
        }
    })
    .await
    .unwrap()
}
