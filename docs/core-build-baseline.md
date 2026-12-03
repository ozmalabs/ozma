# Core build baseline (C0)

**Verdict: PARTIAL.** The Python controller and Rust desktop node delivered a decoded X11 picture and accepted a control probe on isolated loopback. The browser/tray journey, target-observed input, permanent USB and the MCU target still need qualification.

Baseline: `origin/main` at `e80ffcb1f35d2c4fb0cc8ebe19166a88af7a0bca`; SDK `v0.1.0-dev.9` at `581fa16066141bfe6ca9c2a9ae97cba6837cf123`; session protocol **1.0**; Device IR runtime ABI **7**. Host: x86_64 Linux `6.8.0-147-generic`, Rust/Cargo `1.100.1` (rustup; default system PATH picked `1.75.0`), CPython `3.12.3`, uv `0.12.22`, Node `20.5.1`/npm `9.8.0`, FFmpeg `6.1.1`, QEMU `8.2.2`. Rust resolves the vendored protobuf compiler; the Python run used protobuf `7.36.2`, FastAPI `0.165.0`, Starlette `1.10.0`, Pydantic `2.14.4`, pytest `9.2.0`, pytest-asyncio `1.5.0`, HTTPX `0.29.0`, and jsonschema `4.26.0` in a separate venv.

## Normal entry points

| Area | Entry and observed contract |
|---|---|
| Setup and graph | Dashboard or `ozma-desktop/src/main.rs` opens `/ui/setup`. `SetupPage.tsx` (`checkSetup`) calls `GET /api/v1/routing/feasibility` and `/explain` with source, destination and intent. `controller/state.py::AppState` owns `RoutingGraph`, `GraphBuilder`, `Router`, measurements and cache; node add/remove and rebuild mutate the graph. `controller/api.py` reads graph ports by direction/media and calls the router. An expert-selected source changes the check; session access originates from the signed-in controller. A saved scenario profile grants nothing. |
| Request, admission and data | `SetupPage.tsx::requestAccess` checks `/api/v1/nodes/{id}/session-availability`, then posts to `/api/v1/nodes/{id}/sessions`; it sends `screen0`, quality ceilings, audio, input, privacy, transport and TTL. No selected pipeline or graph revision crosses the boundary. `controller/api.py` checks scope/node use, derives principal/client ID, and proxies JSON via the node bearer to `/api/v1/transport` and `/api/v1/sessions{,/…}`; it checks session ownership on inspect/start/stop. `ozma-api/src/router.rs` dispatches to `ozma-node/src/backend.rs::SessionBackend`, which derives permissions and forces local consent for control. Approve/deny via target-local `/api/v1/local/consent` (tray opens it on Windows), then Setup inspects and starts. `Ready` is lifecycle only: the separate client attaches with an offer/token and pinned cert, JSON `Hello`/`HelloAck` select JSON/protobuf control, and QUIC/WebTransport carry media/input. Preserve registration and legacy HID/API compatibility in `ozma-node/src/controller_compat.rs`; they do not carry the native session plan. |
| Input and focus | `ozma-session/src/lib.rs` arbitrates the session control owner and validates `submit_input`; `ozma-node/src/transport.rs` applies eligible input through the selected sink and releases held input on teardown. A session owner or received ack is insufficient evidence of cross-endpoint focus or target application input. The node's QMP, uinput and USB gadget sinks are different proof surfaces. |
| App and displays | `/ui/apps` and `/ui/apps/:appId/windows/:windowId` use `RemoteAppsPage.tsx` / `RemoteAppWindowPage.tsx` → `controller/ozma_apps.py::OzmaAppRegistry` → `GET /api/v1/apps/{app_id}/remote-display-ir` plus `/windows/placement` and `/action` under that resource. `org.ozma.application-graph/1` projects stable definition/window IDs (implicit `main`); placement, targets and frame cache are app-scoped today. Physical Scene and Remote UI IR, canonical JSON definitions/field IDs and protobuf Display-channel snapshots live in `ozma-display-ir`, `ozma-display-definition` and `ozma-display-protocol`. The App Graph feed and the node `SceneProducer`/`BrowserSceneHub` are separate entries. Browser fixture scroll and replay already produce placement/resource revisions; replay does not ingest browser video pixels or transfer live app state. |
| Device IR | `examples/device/si7021.device.json` → `ozma-device-compile` validation/package → node embedded catalog (`ozma-node/build.rs`) or explicit `--device-ir-artifact` (ABI/digest/model/signature-policy checks in `device_registry.rs`) → node selection in `main.rs` and `DeviceIrSensor` / `DeviceIrRuntime` with explicit host bindings and allowlists. A matching model, packaged artifact and usable provider are separate observations. |

## Fixture and budget decisions

- **Alpha:** one Linux client/controller with the existing Python API and React Setup; one Rust desktop target on a separate X display (`Xvfb :193`, `640×480@30`, H.264 software, 2 Mbps max). Keep QEMU `--profile vm --capture-provider qmp` with a single node-owned QMP socket as the target alternative when target-observed input is easier through the guest. Use a fresh lab bearer for controller→node, target-local approval, and an offer from the Setup-originated session. Test video-only and authorized control separately; no microphone, USB or power grants. Verify the target shows a locally generated marker and verify the effect of an authorized key in the target app. A rendered video frame and an input `ReleaseAll` acknowledgement are separate evidence. Windows tray coverage needs a supported Windows target. Permanent USB acceptance is a separate wired SBC/target fixture: label USB bus/port, monitor gadget/host enumeration across switches and confirm the physical link stays fixed; VM/desktop results cannot satisfy that gate.
- **C3/C4 app and output:** use the existing `ozma-protocol/examples/browser-scene` scroll stage as the first stateful workload: keep scroll offset, advancing video time and logical `main` window visible and observable; run two independent browser contexts of the same definition at different scroll offsets for C3. Keep the browser app host fixed. Endpoint A is the native QUIC scene client/reference compositor (`ozma-client/examples/scene_rgba.rs`), endpoint B is the video-only browser canvas (`ozma-web`, WebTransport + WebCodecs, use Chromium with H.264). Publish the app/window through the existing registry and bind the same instance to both endpoints; the fixture does not already join the registry, live browser scene and captured video. A flattened video path must preserve scroll/input for this workload; report semantic action/accessibility loss explicitly. Preload the resource on A and require the expected marker/revision on B before changing ownership. Failed preparation and a view-only mirror must keep the original endpoint usable.
- **C4 budgets (acceptance targets, no baseline latency claim):** same wired LAN (or label loopback), 640×480 at 30 fps, 2 Mbps max; at least 30 successful trials per endpoint/direction with p50/p95/max and timeout/failed trial counts. From accepted start to first decoded, composited frame with the expected marker: **p95 ≤2 s**, hard timeout **5 s**; track QUIC connect separately. At handoff, from last usable frame on old endpoint to first usable frame on new endpoint, zero when they overlap: **p95 ≤250 ms**, no gap **>500 ms**. From an authorized scroll/key send to the corresponding changed frame at the viewer: **p95 ≤150 ms** and **0** post-transfer actions by the prior owner; advance a visible sequence/scroll marker and account for every key down/up. Record software render callbacks on one observer clock when possible; use a shared clock or filmed endpoints for cross-device/physical-display claims. Separately record capture/encode, decode and displayed boundaries; incoming encoded-payload timing cannot satisfy a render budget.
- **C5a:** shortlist a standard HID keyboard, compound USB-C dock and Si7021 I²C sensor (`0x40`); acquire/record VID/PID, serial or physical connection identity, and actual port/driver observations only on fixture devices. For Si7021 use the node's compiled-artifact I²C sensor path with explicit binding and `--i2c-allow BUS:0x40`; known transcript outputs are 5650 hundredths %RH and 2466 hundredths °C. Renode model quantization yields 2465, see [Si7021 evidence](device-ir-si7021-acceptance.md).
- **C5b target:** Espressif **ESP32-S3-DevKitC-1** (`esp32-s3-devkitc-1` is already named in `firmware/esp32_screen/platformio.ini`) plus Si7021 on a dedicated 3.3 V I²C binding. Start with the host-verified identity/read/convert feature in a sensor-only profile, no USB/mesh/display. 100 kHz I²C, 1 Hz collection, proposed **≤100 ms p95** from sample command to published scalar over 100 samples; bounded API failure when device/HAL is denied or absent. Board profile has no portable Core target proof. Record board revision/flash/PSRAM, SDK and toolchain versions, pin map and pull-ups, ABI 7 compatibility, binary/peak memory/stack, programming and recovery before claiming board support. Compare exact transcript semantics before comparing physical measurements. The tty listed by the host is unidentified; no programming was performed.
- **C6 topology:** reuse the two previously paired Rust nodes, with a directly connected isolated underlay and a separate source/target presentation binding. Reuse the [documented WireGuard two-netns setup](phase4-mesh-live-report.md) as dataplane precedent. Deliberately make both coordinator and Connect unreachable before a **new** local admission; record cache/grant expiry, ownership/release and reconnect behavior. An already-established tunnel or session is not the offline test.

## Executed checks

From the worktree root:

```sh
git submodule update --init sdk
uv venv --python /usr/bin/python3.12 /tmp/opencode/ozma-c0-venv
PY=/tmp/opencode/ozma-c0-venv/bin/python
uv pip install --python "$PY" -r controller/requirements.txt pytest pytest-asyncio jsonschema
"$PY" -m pytest -q tests/unit/test_routing \
  tests/unit/controller/test_setup_profiles.py tests/unit/controller/test_ozma_apps.py \
  tests/unit/controller/test_display_ir.py tests/unit/controller/test_display_runtime.py
"$PY" -m pytest -q tests/unit/controller/test_node_api_token_proxy.py -k native_session
(cd controller/ui && npm ci && npm run typecheck && npm run build)

export PATH="$HOME/.cargo/bin:$PATH"
CARGO_TARGET_DIR=/tmp/opencode/ozma-c0-transport-target CARGO_BUILD_JOBS=3 \
  cargo test --locked --offline --no-fail-fast -p ozma-session -p ozma-transport \
  -p ozma-display-definition -p ozma-display-ir -p ozma-device-ir
CARGO_BUILD_JOBS=6 cargo test --locked -p ozma-node --test quic_session \
  --test scene_reconnect -p ozma-client --test cli_probe --no-fail-fast
```

| C0 exit criterion | Verdict | Result and limit |
|---|---|---|
| Exact versions, normal entry points, plan/authority gaps | **PASS** | Pinned above. The graph, session grant, app definition, presentation and verified provider are each distinct. |
| Controller routing, Setup and app/display | **PASS** (host) | **595 passed** plus **7 passed / 393 deselected** for the native proxy; one Starlette test-client deprecation in each run. `npm ci`, typecheck and production build succeeded. The routing/API unit suite includes fixture endpoints; the proxy tests use a fake node. |
| Rust session, display and Device IR | **PASS** (host) | **18** session, **63** display and **93** Device IR tests passed. Two Renode-dependent Device IR tests were ignored (Renode unavailable). Simulated buses do not verify the Linux bus, sensor or board. |
| QUIC transport | **PASS** (new loopback) | **63** transport tests and **1** doc-test passed, including real UDP/QUIC stream/datagram and fake TURN relay loopback. The initial combined command without the dependency fix failed at `cloned_senders_cannot_interleave_reliable_frames`: `jsonschema 0.64.1` defaults pulled `aws-lc-rs` into the same Rustls process as QUIC's `ring`. Standalone `cargo test --locked -p ozma-transport --no-fail-fast` passed before the fix. C0 disables unused default features on the local-only schema test dependency and refreshes `Cargo.lock`; the locked combined rerun passed. |
| Native node/client and scene | **PASS** (new loopback, synthetic media/input) | **23 passed**: 10 node `quic_session`, 10 client `quic_session`, 1 node `scene_reconnect`, 2 real CLI `probe` tests against a fake node. Includes JSON and protobuf, input authorization/view-only denial, release, and scene resource replay. Fake payloads/recording sinks do not prove rendered picture or OS input. |
| Decoded picture and authorized input | **PARTIAL** (new live software fixture) | Real desktop X11 capture and H.264 decode passed via the Setup HTTP session endpoints. The control session accepted `ReleaseAll` through the recording sink; no app saw a key or pointer event. No physical display or C4 handoff timing was measured. |
| Physical lab gates | **BLOCKED** | No configured Windows target, wired gadget/receiver (`/dev/hidg*` and `/sys/class/udc` absent), verified Si7021/dock lab or identified/authorized ESP32-S3. The available VM/desktop toolchain and documented mesh/browser evidence are useful fixtures for later stages. |

Previously [documented browser picture/WebTransport](../web/README.md) and [live mesh data traffic](phase4-mesh-live-report.md) were not rerun in C0. Neither documents a Setup-originated browser session, permanent USB, or a new offline session with handoff. Device IR transcript tests are simulated I/O; the Xvfb run captures a real software-rendered window and uses real network/codec paths.

### Live software fixture, 2026-12-03

Executed `unshare -Urn bash /tmp/opencode/ozma-c0-live/run.sh` (local harness in `/tmp/opencode/ozma-c0-live/`; controller, node and app logs there). The namespace had only `lo`; `run.sh` ran `ip link set lo up`, isolated HOME/XDG state, started `Xvfb :193 -screen 0 640x480x24 -nolisten tcp` and `DISPLAY=:193 xmessage -geometry 500x240+66+75 'OZMA C0 LIVE X11 PICTURE'`. Uvicorn served real `controller/api.py::build_app(AppState, ScenarioManager)` on `127.0.0.1:7380` with a fixture-only node bearer. Node launch from the built worktree used:

```sh
ozma-node --name c0-xvfb --profile desktop --capture-provider x11 \
  --x11-display :193 --x11-width 640 --x11-height 480 --x11-fps 30 \
  --input-provider fake-recording --register-url http://127.0.0.1:7380 \
  --register-host 127.0.0.1 --api-token "$FIXTURE_TOKEN"
```

Direct registration, `/api/v1/graph` and `/session-availability` succeeded. Starting with an empty controller and a fresh registration, both `/routing/{feasibility,explain}?source=controller&destination=target:c0-xvfb._ozma._udp.local.&intent=desktop` returned **404** (`Source device not found: controller`): incremental graph updates added `node:` and `target:` devices only. After `POST /api/v1/nodes/{id}/activate` triggered the full rebuild, both returned **200**, with HID/video/audio infeasible and no pipelines; the native picture path below still worked. Direct navigation to `/ui/setup` returned **404** while `/ui/` returned **200**: Python mounts static files without a SPA fallback; the React route exists. The session probes used Setup's APIs and payload without browser automation or tray review. C2 inherits both cold-start gaps and the graph/runtime mismatch.

For both view-only and control, the harness posted Setup's `screen0` spec to `/api/v1/nodes/{id}/sessions` (`30` fps, `2000` kbps, no audio/clipboard, owner-only, consent `always`), posted target-local `/api/v1/local/consent/{sid}/approve` from the matching Origin, then posted `/api/v1/nodes/{id}/sessions/{sid}/start`. Both progressed `pending_consent → preparing → streaming → ended`. Run the following separately against each matching offer with the CLI's fixture-only `OZMA_CONTROLLER_TOKEN`:

```sh
ozma-client --json probe --offer offer.json --node http://127.0.0.1:7382 \
  --timeout 8 --save-frame xvfb.ppm            # view-only offer
ozma-client --json probe --offer offer.json --node http://127.0.0.1:7382 \
  --timeout 8 --input-latency                  # control offer
```

View-only `probe` decoded a **640×480** PPM from the first `video0` H.264 keyframe (sequence `0`, `4698` bytes, payload ready **258 ms**, QUIC `127.0.0.1:7384`). `tesseract xvfb.ppm stdout --psm 11` recognized `LIVE X11 PICTURE`; SHA-256 `2ef441a1ec7227d0579f08567e3a234311a227e0facfd801ff6d59c1822d033b` matched on two runs. Control `probe` reported `event_accepted: true`, release acknowledgement RTT **0.934/0.683 ms** and **77.296/28.924 ms** from input send to the next complete encoded access unit through `fake-recording`. The next frame need not have changed; neither time qualifies input-to-present. The public quality envelope echoed `2000`/`30` but its nested `policy_receipt.effective.bitrate_kbps` was `4000`; C2 should reconcile the two reports before treating either as a verified encoder rate.

## Handoff gates

| Phase | Carry forward |
|---|---|
| **C1** | Controller `Device`/`PortRef` is the fixture namespace. Model claim, instance/connector identity, runtime observation with freshness and effective grant/receipt need distinct fields; agree shared IDs and evidence terms with N1 before SDK stabilization. Use the two app contexts, view-only/control and a missing provider as contract fixtures. |
| **C2** | Retain `SessionSpec` legacy callers. Gate new plan admission on the target binding/revision/capacity/expiry, keep node consent and return effective picture/input/failure evidence separately. Do not infer usable hardware from a route score, start response or native token. |
| **C3** | Exercise `OzmaAppRegistry` and its load/default-`main` compatibility; scope runtime state and placement to instance/binding while the app host owns state. Validate two live scroll offsets against one app definition. |
| **C4** | Consume C2/C3 IDs, wire the existing live scene and video entries to the same app instance, instrument the above budgets and preserve old presentation on failed preparation. Test delayed obsolete input and release, plus denied consent/reconnect. |
| **C5a/C5b** | C5a projects model→instance→verified provider via existing class drivers and the Si7021 artifact/runtime path. C5b starts from the host transcript and waits for the named board, explicit HAL/bus and programming/recovery evidence; coordinate the ESPHome/Core work before creating new target tooling. |
| **C6** | Follow C4 with the documented paired lab and scoped local policy. Require a new admission and transfer while both services are unavailable, with typed denial/reconciliation cases and at most one input owner. |
