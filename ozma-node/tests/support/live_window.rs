//! Opt-in C4 fixture. Uses the native backend in-process so no network API
//! can invoke focus transfer. A dedicated Xvfb receives test-only XTEST input.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;

use super::*;
use ozma_capture::x11::X11CaptureConfig;
use ozma_input::{HeldInput, InputSink, SubmitReport};
use ozma_node::transport::WebTransportRuntime;
use ozma_protocol::ApiError;

struct XvfbKeySink(Mutex<XvfbInput>);

struct XvfbInput {
    child: Child,
    commands: ChildStdin,
    replies: BufReader<ChildStdout>,
    held: bool,
}

impl Drop for XvfbInput {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl XvfbKeySink {
    fn new() -> Self {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../ozma-protocol/examples/browser-scene/fixture_input.py");
        let mut child = Command::new("python3")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start XTEST helper");
        let mut input = XvfbInput {
            commands: child.stdin.take().unwrap(),
            replies: BufReader::new(child.stdout.take().unwrap()),
            child,
            held: false,
        };
        let mut reply = String::new();
        input.replies.read_line(&mut reply).unwrap();
        assert_eq!(reply.trim_end(), "ready", "XTEST helper startup");
        Self(Mutex::new(input))
    }

    fn set(&self, down: bool) -> Result<SubmitReport, ApiError> {
        let mut input = self.0.lock().unwrap();
        if down == input.held {
            return Ok(SubmitReport::noop());
        }
        writeln!(input.commands, "{}", if down { "down" } else { "up" })
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let mut reply = String::new();
        input
            .replies
            .read_line(&mut reply)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        if reply.trim_end() != "ok" {
            return Err(ApiError::internal("test XTEST sink failed"));
        }
        input.held = down;
        Ok(SubmitReport {
            reports_written: 1,
            state_changed: true,
        })
    }
}

impl InputSink for XvfbKeySink {
    fn submit_report(&self, event: &InputEvent) -> Result<SubmitReport, ApiError> {
        match event {
            InputEvent::Key { code: 4, down, .. } => self.set(*down),
            // Setup negative control: record both KeyB edges at the actual
            // sink boundary. Never send them to XTEST or mutate held KeyA.
            InputEvent::Key { code: 5, down, .. } if std::env::var_os("C4_SETUP_UI").is_some() => {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open("sink-only.edges")
                    .and_then(|mut file| file.write_all(if *down { b"D" } else { b"U" }))
                    .map_err(|e| ApiError::internal(e.to_string()))?;
                Ok(SubmitReport::noop())
            }
            InputEvent::ReleaseAll => self.set(false),
            _ => Err(ApiError::invalid("the Xvfb fixture only handles KeyA")),
        }
    }

    fn release_all(&self) -> Result<(), ApiError> {
        self.set(false).map(|_| ())
    }

    fn held(&self) -> HeldInput {
        let mut snapshot = HeldInput::default();
        if self.0.lock().unwrap().held {
            snapshot.keys.insert(4);
        }
        snapshot
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "run through run_window_fixture.sh with C4_LIVE_CONTROL_TEST set"]
async fn live_window_target_observes_handoff() {
    let epoch_ms = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            * 1000.0
    };
    let scratch = PathBuf::from(std::env::var_os("C4_LIVE_CONTROL_DIR").unwrap());
    let token = std::env::var("OZMA_API_TOKEN").unwrap();
    let display = std::env::var("DISPLAY").unwrap();
    let hub = Arc::new(BrowserSceneHub::new());
    let setup = std::env::var_os("C4_SETUP_UI").is_some();
    let mut caps = NodeCapabilities::fake("c4-xvfb-fixture");
    if setup {
        caps.encode[0].backend = ozma_protocol::EncoderBackend::Software;
    }
    let backend = Arc::new(
        SessionBackend::new(caps, ConsentPolicy::for_machine(MachineClass::Server))
            .with_capture_registry(
                CaptureRegistry::new().with_x11_display(
                    X11CaptureConfig::new(display)
                        .with_dimensions(640, 480)
                        .with_fps(30),
                ),
            )
            .with_scene_producer(hub.clone())
            .with_input_sink(Arc::new(XvfbKeySink::new())),
    );
    let quic = QuicRuntime::bind_on(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    let web = WebTransportRuntime::bind_on(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    if setup {
        backend.configure_webtransport_with_certificate(
            web.endpoint(),
            web.fingerprint(),
            web.certificate_der(),
        );
    }
    let address = quic.local_addr();
    let cert = quic.certificate_der().to_vec();
    let browser_cert = base64::engine::general_purpose::STANDARD.encode(web.certificate_der());
    let browser_endpoint = web.endpoint();
    let browser_fingerprint = web.fingerprint().to_owned();
    backend.configure_transport(quic.endpoint(), quic.fingerprint());
    if setup && std::env::var_os("C4_LIFECYCLE").is_some() {
        // Append only the event kind and wall clock for cross-process tracing.
        let mut events = backend.manager().subscribe();
        let mut log = std::fs::File::create(scratch.join("session.clock")).unwrap();
        tokio::spawn(async move {
            use ozma_protocol::SessionEvent;
            while let Ok(event) = events.recv().await {
                let label = match event {
                    SessionEvent::InputReleased { .. } => "manager_release",
                    SessionEvent::Ended { .. } => "manager_end",
                    _ => continue,
                };
                writeln!(log, "{label} {}", epoch_ms()).unwrap();
            }
        });
    }
    tokio::spawn(ozma_node::transport::run(quic, backend.clone()));
    tokio::spawn(ozma_node::transport::run_webtransport(web, backend.clone()));

    // The controller checks this descriptor against the admitted H3 offer.
    // Keep it behind the same bearer middleware as the normal node API.
    let descriptor = setup.then(|| {
        let node = backend.clone();
        axum::Router::new().route(
            "/api/v1/webtransport",
            axum::routing::get(move || async move {
                axum::Json(node.webtransport_info().expect("configured WebTransport"))
            }),
        )
    });
    let api = ozma_api::router::router_with_sinks_and_extra(
        backend.clone(),
        Some(hub),
        None,
        Some(token),
        descriptor,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:7382")
        .await
        .unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            api.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    std::fs::write(scratch.join("listener.ready"), b"").unwrap();
    if setup {
        timeout(
            Duration::from_secs(150),
            wait_for_file(&scratch.join("setup.done")),
        )
        .await
        .expect("Setup browser fixture did not finish");
        return;
    }

    timeout(Duration::from_secs(60), async {
        wait_for_file(&scratch.join("publisher.ready")).await;
        let create = |id| {
            let mut request = spec();
            request.client_id = ClientId::new(id);
            request.tracks[0].source_id = Some("x11".into());
            request.input.keyboard = true;
            request.ttl_seconds = 120;
            let session = backend.create_session(request).unwrap();
            assert_eq!(session.state, ozma_protocol::SessionState::PendingConsent);
            assert!(backend.start_session(&session.id).is_err());
            session
        };
        let original = create("c4-native-scene");
        let replacement = create("c4-browser-video");
        // Local consent through the actual node HTTP route, including its
        // loopback/same-origin check. No additional handoff endpoint is served.
        let http = reqwest::Client::new();
        let approve_and_start = async |session_id: ozma_protocol::SessionId| {
            http.post(format!(
                "http://127.0.0.1:7382/api/v1/local/consent/{}/approve",
                session_id
            ))
            .header("Origin", "http://127.0.0.1:7382")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
            backend.start_session(&session_id).unwrap();
            epoch_ms()
        };
        approve_and_start(original.id.clone()).await;
        let original_started = std::time::Instant::now();
        let (mut old, _) = connect_presentation(address, &cert, &backend, &original, true).await;
        let mut native_scene = NativeScene::new();
        native_scene.startup = Some(original_started);
        native_scene
            .receiver
            .receive_resource(&old.recv_resource().await.unwrap())
            .unwrap();
        let browser_started = approve_and_start(replacement.id.clone()).await;
        let mut offer = backend.session_offer(&replacement).unwrap();
        // Legacy native sessions are accepted on the same listener, but only
        // Setup offers advertise HTTP/3. Supply the real descriptor in this
        // test harness, retaining the node-issued, session-bound token.
        let transport = &mut offer.transports[0];
        transport.endpoint = Some(browser_endpoint);
        transport.alpn = Some("h3".into());
        transport.certificate_fingerprint = Some(browser_fingerprint);
        std::fs::write(scratch.join("offers.json"), serde_json::to_vec(&serde_json::json!({
            "source_session": original.id, "replacement": offer, "browser_certificate": browser_cert,
            "browser_started_ms": browser_started,
        })).unwrap()).unwrap();
        wait_for_observer(&mut old, &mut native_scene, &scratch, "overlap").await;

        let key = |down| InputEvent::Key {
            code: 4,
            down,
            modifiers: Default::default(),
        };
        probe_input(&mut old, key(true), true).await;
        eprintln!("source key accepted; waiting for publisher observation");
        wait_for_observer(&mut old, &mut native_scene, &scratch, "source_held").await;
        eprintln!("publisher observed held key; transferring focus");
        assert!(backend.input_sink().held().has_key(4));
        backend
            .transfer_native_focus(&original.id, &replacement.id, Video)
            .unwrap();
        eprintln!("focus transferred; checking stale source");
        assert!(backend.input_sink().held().is_empty());
        probe_input(&mut old, key(true), false).await;
        std::fs::write(scratch.join("stale_rejected"), b"").unwrap();
        wait_for_observer(&mut old, &mut native_scene, &scratch, "browser_verified").await;
        assert!(backend.input_sink().held().is_empty());
        old.close().await.unwrap();

        let returning = create("c4-native-return");
        let native_started = approve_and_start(returning.id.clone()).await;
        let (mut native, _) = connect_presentation(address, &cert, &backend, &returning, true).await;
        let mut scene = NativeScene::new();
        scene.receiver.receive_resource(&native.recv_resource().await.unwrap()).unwrap();
        std::fs::write(scratch.join("reverse.json"), serde_json::to_vec(&serde_json::json!({
            "session": returning.id, "native_started_ms": native_started,
        })).unwrap()).unwrap();
        wait_for_observer(&mut native, &mut scene, &scratch, "reverse_ready").await;
        // The generic input probe consumes unrelated control records while
        // waiting for its reply. Let the scene observer receive the initial
        // commit before probing input on the replacement.
        probe_input(&mut native, key(true), false).await;
        assert!(backend.input_sink().held().has_key(4));
        backend.transfer_native_focus(&replacement.id, &returning.id, Scene).unwrap();
        assert!(backend.input_sink().held().is_empty());
        std::fs::write(scratch.join("reverse_transferred"), b"").unwrap();
        wait_for_observer(&mut native, &mut scene, &scratch, "reverse_stale_rejected").await;
        for (down, phase, nonce) in [(true, "reverse_down", 43), (false, "reverse_up", 44)] {
            scene.input_sample = Some(InputSample {
                down, nonce, sent: std::time::Instant::now(), presented_ms: None, acknowledged: false,
            });
            send(&native, ControlMessage::InputLatency { event: key(down), client_sent_micros: 0, nonce }).await;
            while !scene.input_sample.as_ref().is_some_and(|sample| sample.acknowledged && sample.presented_ms.is_some()) {
                scene.step(&mut native, &scratch).await;
            }
            let elapsed = scene.input_sample.take().unwrap().presented_ms.unwrap();
            let result = scratch.join(format!("{phase}.ms"));
            tokio::fs::write(result.with_extension("next"), elapsed.to_string()).await.unwrap();
            tokio::fs::rename(result.with_extension("next"), result).await.unwrap();
            wait_for_observer(&mut native, &mut scene, &scratch, phase).await;
        }
        assert!(backend.input_sink().held().is_empty());
        native.close().await.unwrap();
    })
    .await
    .expect("live app handoff timed out");
}

async fn wait_for_file(path: &std::path::Path) {
    while !path.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

struct NativeScene {
    receiver: SceneReceiver,
    decoder: H264Decoder,
    assembler: VideoAssembler,
    input_sample: Option<InputSample>,
    startup: Option<std::time::Instant>,
}

struct InputSample {
    down: bool,
    nonce: u64,
    sent: std::time::Instant,
    presented_ms: Option<f64>,
    acknowledged: bool,
}

impl NativeScene {
    fn new() -> Self {
        Self {
            receiver: SceneReceiver::new(
                ozma_protocol::scene::SceneSnapshot {
                    revision: 0,
                    full_display: ozma_protocol::scene::VideoSurface {
                        id: 1,
                        channel: ChannelId::VIDEO.raw(),
                    },
                },
                4 * 1024 * 1024,
            ),
            decoder: H264Decoder::new().unwrap(),
            assembler: VideoAssembler::default(),
            input_sample: None,
            startup: None,
        }
    }

    async fn step(&mut self, old: &mut QuicTransport, output: &std::path::Path) {
        match old.recv().await {
            TransportEvent::Payload {
                channel: ChannelId::CONTROL,
                payload,
            } => match serde_json::from_slice(&payload).unwrap() {
                ControlMessage::SceneCommit { commit } => {
                    self.receiver.receive_commit(commit);
                }
                ControlMessage::InputLatencyAck { nonce, .. } => {
                    if let Some(sample) = self
                        .input_sample
                        .as_mut()
                        .filter(|sample| sample.nonce == nonce)
                    {
                        sample.acknowledged = true;
                    }
                }
                ControlMessage::Error { error } if self.input_sample.is_some() => {
                    panic!("native return input rejected: {error:?}")
                }
                _ => {}
            },
            TransportEvent::Datagram {
                channel: ChannelId::VIDEO,
                payload,
            } => {
                let Some(frame) = self.assembler.push(&payload).unwrap() else {
                    return;
                };
                let meta = DecodeMeta::new(0, frame.sequence, frame.keyframe);
                if let Ok(Some(picture)) = self.decoder.decode(&frame.data, meta).await {
                    // The verifier requests occasional snapshots. Keep decoding
                    // continuously without writing every frame to its filesystem.
                    let sampling = self
                        .input_sample
                        .as_mut()
                        .filter(|sample| sample.presented_ms.is_none());
                    let snapshot_requested = sampling.is_none()
                        && output.join("native.snapshot").exists()
                        && !output.join("native.rgba").exists();
                    if sampling.is_none() && !snapshot_requested && self.startup.is_none() {
                        return;
                    }
                    assert_eq!((picture.width, picture.height), (640, 480));
                    let mut rgba = picture.to_rgba();
                    ozma_client::scene_render::composite_over_video(
                        &self.receiver,
                        picture.width,
                        picture.height,
                        &mut rgba,
                    )
                    .unwrap();
                    let pixel = |x, y| {
                        let offset = (y * picture.width as usize + x) * 4;
                        &rgba[offset..offset + 3]
                    };
                    let scene_ready = pixel(75, 152) == [21, 94, 117];
                    if let Some(sample) = sampling {
                        let [r, g, _] = pixel(40, 460) else {
                            unreachable!()
                        };
                        let changed = if sample.down {
                            *g > 160 && *r < 75
                        } else {
                            *r > 100 && *g < 75
                        };
                        if changed && scene_ready {
                            sample.presented_ms =
                                Some(sample.sent.elapsed().as_secs_f64() * 1000.0);
                        }
                        return;
                    }
                    if scene_ready {
                        if let Some(started) = self.startup.take() {
                            std::fs::write(
                                output.join("native-startup.ms"),
                                (started.elapsed().as_secs_f64() * 1000.0).to_string(),
                            )
                            .unwrap();
                        }
                    }
                    if !snapshot_requested {
                        return;
                    }
                    tokio::fs::write(output.join("native.next.rgba"), rgba)
                        .await
                        .unwrap();
                    tokio::fs::rename(output.join("native.next.rgba"), output.join("native.rgba"))
                        .await
                        .unwrap();
                }
            }
            TransportEvent::Closed { reason } => panic!("native source closed: {reason:?}"),
            _ => {}
        }
    }
}

async fn wait_for_observer(
    old: &mut QuicTransport,
    scene: &mut NativeScene,
    scratch: &std::path::Path,
    phase: &str,
) {
    let ready = scratch.join(phase);
    tokio::select! {
        _ = wait_for_file(&ready) => {},
        _ = async { loop { scene.step(old, scratch).await; tokio::task::yield_now().await; } } => unreachable!(),
    }
}
