# Plan execution status

Tracking the implementation of [`node-hermes-parity.md`](node-hermes-parity.md)
and the Rust reconciliation in
[`rust-reconciliation-plan.md`](rust-reconciliation-plan.md). This file records
what is actually merged and tested, not what is planned.

Capability and security policy (aperture) is planned in [`aperture-policy.md`](aperture-policy.md); rollout step 1 (`ozma-aperture`) is implemented, and USB/transport/capture/auth adoption remains planned.

USB video output (UVC basic + raw Ozma vendor mode) is planned in [`usb-video-plan.md`](usb-video-plan.md).

The migration from the Python `softnode/`, `node/`, and `agent/` processes to the Rust stack is planned in [`rust-reconciliation-plan.md`](rust-reconciliation-plan.md). Parity evidence is tracked in [`parity-matrix.md`](parity-matrix.md). Phase 4 cutover assets (clean-host harness, Rust-first units, installer, demo switch) are tracked below and in [`clean-host.md`](clean-host.md); the Python trees are retained for the one-release rollback.

## Rust reconciliation — Phase 0

| Item | Status | Evidence |
|---|---|---|
| Dead `src/` prototypes deleted | Done | `src/agent`, `src/softnode`, `src/main.rs`, and `src/streamdeck.rs` removed; they were outside the workspace and had no references |
| `ozma-agent` frozen and marked deprecated | Done | module doc, `Cargo.toml` description, and `--help` all point to `ozma-node --profile desktop` |
| `ozma-softnode` no longer spawns a nonexistent binary | Done | child-process spawn removed; auto-management fails fast with an actionable error; `--no-auto-manage` is discovery-only |
| `ozma-node --profile {hardware,vm,desktop}` | Done (vm/desktop runtime wired) | `NodeProfile` and `ProviderSelection` plus CLI overrides; VM providers and the desktop runtime (PipeWire capture/audio, input chain, routes) are wired in Phases 1–3; see the Phase 3 table below |
| Controller compatibility skeleton | Done | real UDP HID v1 listener, `/api/v1/connection`, registration payload parity, bearer-guarded compat router; `cargo test -p ozma-node --lib` (136 tests, 2 ignored) |
| Parity harness and matrix | Done | `ozma-node/tests/parity.rs` (16 tests, CI-safe fake controller) and [`parity-matrix.md`](parity-matrix.md); `cargo test --workspace` green |
| `ozma-aperture` rollout step 1 | Done | pure meet/provenance/recourse/receipt crate with policy loader; 9 integration tests plus doctest |

Phase 0 does **not** implement QMP/D-Bus/VNC capture, HLS/WebRTC compat routes,
power, VM provisioning, or real EVDI. Those remain Phase 1–3 work and are marked
`not-implemented`/`not-run` in the parity matrix.

## Rust reconciliation — Phase 1 / Phase 2

| Item | Status | Evidence |
|---|---|---|
| `ozma-qmp` QMP client | Done | dual control/input sockets, greeting/capabilities, request/response timeouts, event skipping, reconnect/backoff, `screendump`, `input-send-event`, `add_client`, `getfd`; 62 tests (1 ignored real-QEMU) |
| HID → QMP translation | Done | full `HID_TO_QCODE`, keyboard/mouse/relative state machines, wheel press/release pairs, button diffs; 32 tests |
| Linux uinput sink | Done (unit) | HID→evdev mapping, absolute/relative modes, buttons/wheel, release-all, selection vocabulary; 70 tests, real-device test ignored |
| QMP input sink | Done | `QmpSink` async writer, modifier diffing, wheel/button translation, release-all, fake-QMP integration; 70 `ozma-input` tests |
| `ozma-power` | Done (unit/fake) | `QmpPower`, `LibvirtPower`, `virsh` argv/status/fallbacks, typed errors; 34 tests (1 ignored real-QEMU) |
| QMP capture provider | Done (polling) | `QmpDisplayProvider` PPM screendump → RGB24, fps pacing, typed errors, fake-QMP integration; opt-in registry |
| Looking Glass provider | Done (fixture + VM-profile wiring) | KVMFR parser/source/provider, RGBA/I420 conversion, temp shared-memory fixture. `--capture-provider looking-glass`/`--looking-glass-shm` register it in the VM capture registry with fps/id/name; absent/foreign SHM advertises no source. No real IVSHMEM/GPU run |
| VirtualCapture provider | Done (fake runner) | side-effect-free sysfs discovery, v4l2loopback/ffmpeg lifecycle, rollback/stop; real test ignored |
| VNC display provider | Partial (ffmpeg transition) | `VncDisplayProvider`/`VncDisplaySource` enumerate without I/O, spawn ffmpeg `-f vnc` lazily, read raw RGB24 frames with monotonic PTS/sequence, bound stderr, and map EOF/short frames to typed errors; fake-child tests; real VNC test ignored (`OZMA_VNC_TEST=1`) |
| D-Bus framebuffer provider | Done (unit/fake) | `DBusDisplayProvider`/`DBusDisplaySource`, a small D-Bus wire codec, QMP `getfd`/`add_client`, SCM_RIGHTS listener, `Scanout`/`Update` BGRA frames, and scripted-transport tests; VM profile selection via `--capture-provider dbus` or `--dbus-console`/`--dbus-width`/`--dbus-height`/`--dbus-fps` with `--qmp-socket`. Real QEMU test ignored (`OZMA_DBUS_TEST_QMP`) |
| VM display model and multi-display registration | Done (model + registration) | `VmConsole`/`VmDisplayTopology`, placements, primary/validation, `Console_N` ids; `ozma-node --display-output` parses repeated console specs into the topology, normalizes the primary, and writes registration/TXT `display_outputs` plus `/api/v1/connection.display_outputs`/`display_capture`; D-Bus honours `--capture-console`, QMP/VNC/Looking Glass report the single-head limitation |
| Audio target selection | Done (model + routing) | `AudioTarget`, `<sink>.monitor` naming, `PipeWireCapture::open_target/open_source/open_named_source/open_sink_monitor`; `AudioRouter`/`PipeWireAudioRouter`/`PulseAudioAudioRouter` create/remove null sinks and named `module-remap-source`s, move sink-inputs/source-outputs, apply sink/source profiles, and play reference tracks through `pactl`/`pw-play`/`paplay` with a fake command runner in tests |
| VM profile wiring | Partial | `--qmp-socket`/`--qmp-input-socket`/`--libvirt-domain`, QMP capture registry, `--vnc-host`/`--vnc-port`/`--vnc-width`/`--vnc-height`/`--vnc-fps`, D-Bus display flags/`--capture-provider dbus`/`--capture-console`, Looking Glass `--capture-provider looking-glass`/`--looking-glass-shm|fps|id|name`, multi-console `--display-output` registration, input sink chain (single-socket QMP fallback), QMP/libvirt power, `--audio-router`/`--audio-track-root`, `/power/state`, `/power/{action}`, `/codec`, `/audio/*`, and connection summaries; `cargo test -p ozma-node` |
| HLS pipeline | Done (controller compatibility; provider breadth remains partial) | `HlsPipeline` reads RGB24/BGRA and supported packed/compressed `CaptureSource` frames into ffmpeg HLS, with bounded lifecycle/status, audio opt-in, encoder restart/rollback, and `/stream/*` routes. D-Bus multi-console HLS adds bounded per-console pipelines, idle/LRU eviction, and codec fan-out rollback; other capture providers remain single-head. Verified here: `cargo test -p ozma-node --lib hls::tests:: --offline` (89 passed, 5 ignored) and `cargo test -p ozma-node --lib multi_hls::tests:: --offline` (19 passed). Gate 2 live HLS and two-console playlist/codec evidence: [`gate2-final-e2e-report.md`](gate2-final-e2e-report.md), [`phase3-live-console-switch-report.md`](phase3-live-console-switch-report.md). Hardware encoder coverage is not claimed for every provider/codec combination. |
| Controller input compat | Done (recording/fake in CI) | `/input/key`, `/input/mouse`, `/input/type`, `GET/POST /codec`, `/audio/apply|remove|play|stop`, bearer-guarded; HLS codec overrides restart the real HLS pipeline and report `applied: true` only on success, while WebRTC keeps its encoder; audio routes call a real router when configured; real injection/audio is hardware/QMP/audio-server opt-in |
| WebRTC compat | Done (helper-first) | `WebRtcHelper` supervises an external GStreamer/Python worker over a Unix socket, feeds BGRA frames, and proxies offer/bitrate/candidate. Live-validated with the controller, GStreamer peer, Firefox, and Chromium including Opus audio; STUN/TURN config and browser↔helper trickle are implemented. Native WebRTC and helper→browser trickle remain future work |
| `ozma-softnode` per-VM supervisor | Partial | supervises real `ozma-node --profile vm` subprocesses with deterministic ports, restart/backoff, stop/reap, and QMP input fallback; 20 tests |
| `ozma-softnode` provisioning | Partial (opt-in) | `--provision` injects QMP control/input and D-Bus display chardevs into libvirt XML, defines via stdin, and optionally restarts with a bounded socket wait; `--provision-evdev` creates uinput evdev devices and marker/symlink paths, `--provision-audio` creates/reuses `ozma-<vm>` sinks and injects `PULSE_SINK`/`--audio-sink`; both are non-fatal and released on stop. Idempotent, Proxmox-safe, fake-runner/XML/device/sink tests. Real libvirt/uinput/audio validation remains deferred |

**Gate 2 required end-to-end scenario is satisfied at commit
`f5e08e20b6c7156e7bb5acab7e135d201c493937`**: a frozen-tree run with a real
Alpine guest, the repaired unmodified controller, headless Chromium, HLS,
WebRTC video/audio, guest input, snapshots, power pause/resume/reset/off/force-off,
codec switching, and audio routes all passed with captured evidence. See
[`gate2-final-e2e-report.md`](gate2-final-e2e-report.md). Optional breadth and
the controller pytest/clean-host regression remain in the parity matrix.

## Rust reconciliation — Phase 3: desktop profile

| Item | Status | Evidence |
|---|---|---|
| `ozma-node --profile desktop` runtime | Done | real `UinputSink`-first input chain, PipeWire/X11/portal video capture selection, PipeWire audio capture target, snapshots/status, and desktop input gating; [`desktop-profile.md`](desktop-profile.md) |
| Desktop capture registry | Done | selects exactly one transport: `PipeWireCaptureProvider` with `--desktop-capture-target` (`default`, `name:/object:`, `node:<id>`), `X11CaptureProvider` with `--capture-provider x11 --x11-display/--x11-offset/--x11-width/--x11-height/--x11-fps/--ffmpeg-bin`, or `PortalCaptureProvider` built from the node-run ScreenCast handshake. V4L2 and the fake source are not silently substituted; `cargo test -p ozma-node --lib platform::tests::desktop platform::tests::portal_tests` |
| Desktop input | Done (uinput opt-in; non-Linux SendInput/CGEvent sinks) | Linux chain is `uinput -> [qmp only if a QMP socket is set] -> hid-gadget -> recording`; a missing `/dev/uinput` leaves the node running with recording-only input and no keyboard/pointer injection capability (`cargo test -p ozma-node --lib platform::tests::desktop_capabilities`). On non-Linux desktop targets, `ozma-input/src/desktop_nonlinux.rs` provides `WindowsSendInputSink` (`SendInput`) and `MacOsCgEventSink` (`CGEvent`) wired via `open_desktop_input_sink` and `SinkKind::SendInput` in `ozma-node` (`cargo test -p ozma-input --offline`: 87 passed [71 lib, 14 `hid_sink`, 2 doctests], 0 failed, 1 ignored; live Windows/macOS host injection not run in Linux CI) |
| Desktop audio | Partial | `--audio-capture-target default|object:|node:|monitor:<sink>` configures session capture; `--desktop-audio-provision` (`DesktopAudioProvisioner`) opts into creating/reusing `ozma-desktop-<seat>` null sinks via `pactl` and unloading node-created modules on shutdown (`cargo test -p ozma-node --lib desktop_audio_provision --offline`: 8 passed, 0 failed, 0 ignored); `--audio-router pipewire|pulseaudio` drives routing and real `/audio/nodes` graph enumeration; `/audio/sweep`, optional atomic profiles, and per-sink filter-chain EQ are live-validated. In-CI live-server audio provisioning validation remains fake-runner tested. See [`phase4-audio-sweep-report.md`](phase4-audio-sweep-report.md) and [`phase4-room-eq-report.md`](phase4-room-eq-report.md). |
| Desktop compatibility routes | Done | public `/status` (alias of `/node/status`) and `/snapshot` (alias of `/display/snapshot`), plus `/display/info`, `/health`, `/api/v1/connection` (including actual `capture` provider/kind/source), `/agent/metrics`, `/ui/hints`; `/audio/*` control routes work when a router is configured and are typed 501 otherwise |
| Desktop startup/route test | Done | `cargo test -p ozma-node --test desktop_profile` starts the real binary with fake capture + recording input, then checks `/health`, `/status`, `/snapshot`, `/display/snapshot`, `/display/info`, `/api/v1/connection`, `/api/v1/capabilities`, and `/audio/*` without PipeWire/uinput/X11 |
| XDG ScreenCast portal consent/selection | Done (restore-token/fd plumbing) | `--capture-provider portal` runs `PortalScreenCast::connect`/`request_stream` in `main` under `--portal-timeout-ms`, then registers `PortalCaptureProvider`. Denial/timeout/missing portal logs a warning and leaves no capture (no X11/camera/fake fallback). `--portal-restore-token-file` wires `RestoreTokenStore` (`0600` atomic load/save), and `PortalFdHandoff` / `PipeWireCapture::open_fd` plumb the portal fd (`cargo test -p ozma-capture --lib portal --offline`: 18 passed, 0 failed, 1 ignored `OZMA_PORTAL_TEST=1`); [`desktop-profile.md`](desktop-profile.md) |
| X11 capture fallback | Done | `--capture-provider x11` registers the real ffmpeg `x11grab` provider with an explicit `--x11-display` (never ambient `DISPLAY`), region/mode/fps flags, typed missing-display/ffmpeg failures; `cargo test -p ozma-node --lib platform::tests::desktop_x11` and `cargo test -p ozma-capture x11::` |
| Delete `ozma-agent` | Blocked on parity | kept deprecated; remaining items are listed in [`ozma-agent/README.md`](../ozma-agent/README.md) |

Desktop live smoke on this host (2026-11-24): the host has a PipeWire session
and a writable `/dev/uinput`. `XDG_SESSION_TYPE=tty` and `DISPLAY` are empty,
but local X sockets `:0`/`:1`/`:2` exist and are usable with
`XAUTHORITY=/run/user/1000/xauth_zBixvF`. With
`--capture-provider x11 --x11-display :1 --x11-width 320 --x11-height 240
--x11-fps 5 --input-provider fake-recording`, the real binary started, logged
the X11 selection, served `/api/v1/connection` with
`capture.provider=x11`, `kind=x11`, `source=x11`, advertised `encode` bounds
fitted to 320x240@5, and returned a real 320x240 JPEG from `/snapshot`. No
desktop input was injected. With `--capture-provider portal` and a bogus
`DBUS_SESSION_BUS_ADDRESS`, the node logged the portal connect warning, stayed
up with `capture.available=false`, no capture source and **no encode/display**
capability, and `/snapshot` returned a typed 503. A successful portal
consent/selection run was not attempted because it would open an interactive
desktop consent dialog. The earlier default PipeWire provider advertised the
host's real camera node (not a screen), and `/snapshot` returned a typed 503
because that camera negotiates `yuyv`, which the JPEG snapshot path does not
convert. `/audio/nodes` remained a typed 501. See
[`desktop-profile.md`](desktop-profile.md) for the exact limitations.

## Rust reconciliation — Phase 3: multi-display and GPU passthrough

| Item | Status | Evidence |
|---|---|---|
| Multi-display registration/config | Done (VM consoles) | `--display-output <label:WxH[:primary][:source]>` (repeatable, indexed form accepted) parses into `VmDisplayTopology`, validates duplicate indices/zero geometry/multiple primaries, normalizes the primary, and writes registration/TXT `display_outputs` plus `/api/v1/connection.display_outputs`. `--display-outputs-json` remains the raw host-output escape hatch and conflicts with `--display-output`. An implicit single console is derived from QMP/D-Bus/VNC/Looking Glass when no spec is given. `cargo test -p ozma-node --lib display_outputs:: config::tests::display_output` |
| Per-console capture selection | Partial (D-Bus runtime switch) | D-Bus honours `--capture-console N`/`--dbus-console` and now also `POST /display/select` (`{"index":N}` or `{"id":"<label>"}`), which validates against `display_outputs`, rebuilds the capture registry for that `Console_N`, restarts running HLS/WebRTC from the shared registry, and updates `/api/v1/connection.display_outputs`/`display_capture`. Selecting the active console is idempotent; a failed pipeline restart restores the previous registry/pipelines and returns a typed 502. QMP/VNC/Looking Glass remain single-head and answer a typed 409 for a different console. Only the selected console has a non-empty `capture_source_id` in the connection document. **Multi-console snapshot broker:** `GET /display/snapshot?console=<N|label|Console_N|source-id>` and `GET /display/info?console=...` use a bounded per-console broker (`ozma-node/src/display_broker.rs`) independent of the active HLS/WebRTC registry. The active console (default/no query) keeps the existing one-shot shared-registry path; D-Bus consoles open separate cached sources (max 4, LRU eviction, 30 s idle eviction, shutdown/select/remove cleanup). QMP/VNC/Looking Glass reject a non-active console with a typed 409, invalid consoles are 404, and no frame is fabricated. The controller forwards `?console=` through its snapshot proxy, exposes `/api/v1/nodes/{id}/display/info?console=...`, and includes the picker value in the dashboard preview. `cargo test -p ozma-node --lib display_broker:: display_control:: config::tests::display_output controller_compat::tests::display_select controller_compat::tests::display_snapshot_and_info_accept_a_per_console_query hls::tests::controller_console_switch_generation_appends_the_existing_playlist`; live QEMU 11.1.3 two-head D-Bus run (`virtio-vga` + `VGA`, Alpine 3.21) switched Console_0 (1280x800 login/shell) ↔ Console_1 (720x400 second-VGA boot text) with real HLS/WebRTC frame-content changes, non-decreasing HLS media sequence plus `#EXT-X-DISCONTINUITY`, and a forced WebRTC failure returned 502 `rolled_back:true` while restoring Console_0; a follow-up live run captured Console_0 (1280x800) and Console_1 (720x400) JPEGs simultaneously while the active console stayed 0. **Per-console HLS:** `--multi-console-hls` (`--hls-per-console`, `OZMA_MULTI_CONSOLE_HLS`) runs bounded independent `HlsController`/ffmpeg generations for every advertised D-Bus console (`--multi-console-hls-max`, default 2 including the active console; `--multi-console-hls-idle-seconds`, default 60, stops non-active pipelines idle without a stream request). Outputs are `<hls-root>/console-<N>/stream.m3u8`, served at `/stream/console-<N>/...` while `/stream/...` follows the active console; `/api/v1/connection.multi_console_hls` and `/display/info` expose per-console status/error/playlist. Startup and `POST /display/select` reconcile add/remove/active state without restarting existing per-console encoders; shutdown stops all with the bounded HLS wait. QMP/VNC/Looking Glass start nothing and report a typed `unsupported` limitation. Live QEMU two-head run: both playlists/segments decoded together (`console-0` h264 1280x800, `console-1` h264 720x400, different segment/frame hashes; OCR showed Alpine package install vs kernel PCI boot text), active `/stream` matched console-0, and SIGTERM exited in ~200 ms. WebRTC is active-console by default; the separate opt-in `--multi-console-webrtc` (`--webrtc-per-console`, `OZMA_MULTI_CONSOLE_WEBRTC`, max default 2, idle default 60 s) runs one external helper per advertised D-Bus console with derived socket/shm paths and geometry, routes `/webrtc/offer` and `/webrtc/candidate` by `console`/`id` or remembered session, keeps a bare offer on the active console, and exposes per-console helper state in `/api/v1/connection.multi_console_webrtc`; single-head providers keep the legacy helper and report a typed `unsupported` limitation. `/codec` fans out to every running per-console HLS pipeline (plus the active single path when present), returns `applied:true` only when all targets restarted with the requested encoder, rolls back earlier restarts on failure, and reports per-pipeline encoders plus `fan_out` state on `GET /codec`; the bound is a pipeline count rather than a measured encoder-capacity model and `/codec` never claims a WebRTC switch. See [`phase3-live-console-switch-report.md`](phase3-live-console-switch-report.md) §14. |
| GPU passthrough / Looking Glass | Done (fixture) | `--capture-provider looking-glass` (or `--looking-glass-shm`) registers `LookingGlassProvider` with `--looking-glass-fps`/`id`/`name`. Missing/foreign SHM or an unpublished frame advertises no/placeholder source, never a hardware claim. `cargo test -p ozma-node --lib platform::tests::vm_profile_registers_looking_glass config::tests::looking_glass` |
| Controller display picker | Done (proxy + dashboard) | `GET /api/v1/nodes/{id}/display` reads the node's `display_outputs`/`display_capture`; `POST /api/v1/nodes/{id}/display/select` forwards `{index|id}` to the node with the per-node/global bearer token, preserves typed 400/404/409/501 limitations, and updates the controller's cached outputs after success. `GET /api/v1/nodes/{id}/display/info?console=...` proxies per-console geometry/source/availability, and `/api/v1/streams/{id}/snapshot?console=...` forwards the selected console to the node. The dashboard stream modal renders a console picker from `display_outputs`, shows the active console/limitation, passes the picker value through snapshot polling, and restarts the local/WebRTC view after a switch. `pytest tests/unit/controller/test_node_api_token_proxy.py tests/unit/controller/test_dashboard_display_picker.py`. |
| Real GPU/VFIO/KVMFR validation | Not run | CI uses a temp KVMFR fixture only; no real QEMU IVSHMEM, VFIO/iommu group, GPU, or `/dev/shm/looking-glass` run. |

## Rust reconciliation — Phase 3: USB/media foundation

| Item | Status | Evidence |
|---|---|---|
| `ozma-usb` gadget/function model | Done (library) | `UsbGadgetConfig`/`UsbFunction` for HID keyboard/mouse/custom, mass storage, UAC2, and FunctionFS vendor; validation covers safe gadget/function names, non-zero VID/PID, strings, power, duplicate links, HID report shape, UAC2 rates/sizes, and CD-ROM read-only. `cargo test -p ozma-usb --test config_validation` (11 passed) |
| `ozma-usb` virtual media | Done (model + overlay) | `MassStorageImage`/`VirtualMedia`, `MediaMode::{Disk,CdRom}`, `MediaState::{Attached,Detached}`, read-only policy, size, and attach validation; `WriteOverlay` adds bounded copy-on-write FAT32/raw blocks, allocation accounting, and checksummed atomic persistence. No mount, image creation, SCSI/NBD overlay wiring, or block I/O. `cargo test -p ozma-usb --test media_model --test fat32_overlay` |
| ConfigFS gadget controller | Done (temp-root tests) | Safe `std::fs` controller with injectable root, descriptor/string/config/function/link creation, HID/mass-storage/UAC2 attributes, `bind`/`unbind`, status/list, attach/detach LUN `file`/`ro`/`cdrom`, typed missing-root/gadget/function/media errors, and rollback on create failure. `cargo test -p ozma-usb --test configfs_controller` (12 passed) |
| Fake controller and USB/IP fallback | Done (unit/fake runner) | In-memory `FakeUsbGadgetController` mirrors create/bind/status/media; `SubprocessUsbController` builds argv-only `usbip` commands (no shell), validates bus IDs/hosts/ports, parses `usbip list -l`, and injects a `CommandRunner`. `cargo test -p ozma-usb --test fake_controller --test subprocess` (11 passed) |
| FunctionFS lifecycle | Done (temp root/fake mounter) | `FunctionFsLifecycle` creates the gadget/`ffs.<instance>`/config link, validates or mounts the expected mountpoint via an injectable `FunctionFsMounter` (`CommandFunctionFsMounter` argv-only, `FakeFunctionFsMounter`), writes v2 descriptors/strings to `ep0`, polls daemon readiness with a typed timeout, refuses premature bind, rolls back on bind failure, and unbinds/cleans up. `cargo test -p ozma-usb --test functionfs_lifecycle` |
| Capability/status shape | Done (model) | `UsbGadgetCapabilities` (`gadget`, `usbip`, `virtual_media`, `mass_storage`, `configfs`, function kinds), `GadgetStatus`/`FunctionStatus`, and `protocol_capability()` projection onto `ozma_protocol::UsbCapability`. `cargo test -p ozma-usb --test status_shape` (3 passed) |
| Node/controller wiring | Done (opt-in, temp-root/fake tests) | `ozma-node` exposes `--usb-gadget`, `--usb-configfs-root`, `--usb-udc`, `--usb-media`, `--usb-media-ro`, and `--usb-media-cdrom` (and `OZMA_USB_*` envs). It builds a HID keyboard/mouse gadget plus an optional mass-storage LUN, creates and binds it through `ConfigFsUsbController` only when a UDC is supplied and the root exists, and adds `usb` to capabilities/TXT/registration only after the bind succeeds. A missing UDC/root/permission/media or bind error is logged with its typed `kind()` and leaves the node running with no USB capability. `/usb` replaces the old 501 with a read-only gadget/capabilities/media status when configured, keeps a typed 501 without `--usb-gadget`, and answers a typed 503 for a configured-but-failed gadget. `POST /usb/media/attach`/`detach` use `VirtualMedia`/`UsbGadgetController`, require an existing absolute regular file, enforce CD-ROM read-only, and never mount or write the image. `/api/v1/connection.usb` reports status/bound/UDC/functions/error. Opt-in `GET /usb/nbd` and `POST /usb/nbd/start|stop` serve one absolute FAT32/ISO/raw file over loopback NBD, force ISO/FAT32 read-only, default raw to read-only, support opt-in copy-on-write `WriteOverlay` via `/usb/nbd/start` `overlay: true` (requiring `read_only: false` on a `raw` image) and optional `overlay_path` persistence (`overlay` / `overlay_status` reported on `/usb/nbd` and `/usb/nbd/start`), return the `nbd://` URL/counters, and reject a second start with a typed 409 (`cargo test -p ozma-node --lib usb_nbd --offline`: 4 passed, 0 failed, 0 ignored). Routes stay behind the bearer guard. |
| USB node tests | Done (CI-safe) | Config/flag opt-in and media/UDC validation; capability not advertised from a bare `cap` string; fake-gadget `/usb` and `/api/v1/connection.usb` shapes; attach/detach + path/read-only/CD-ROM validation without path leakage; unavailable-gadget 503; temp-ConfigFS root create/bind/status/detach; bearer guard for `/usb`, media, and NBD routes; NBD start/status/stop and path/read-only validation. No real UDC/ConfigFS/mount is touched. |
| Real gadget/media validation | Partial (opt-in only) | One real ConfigFS round trip is `#[ignore]` and gated by `OZMA_USB_CONFIGFS_TEST=1`/`OZMA_USB_UDC`; no dummy_hcd/hardware-UDC run. A real userspace NBD server now serves generated FAT32 and synthetic ISO images and was validated with `qemu-img info`, `qemu-io` read/read-only-write refusal, an opt-in disposable-QEMU QMP USB-storage attachment (`OZMA_NBD_QMP_TEST=1`), and an opt-in disposable-QEMU boot of a synthetic El Torito ISO served read-only over NBD (`OZMA_NBD_BOOT_TEST=1`, guest serial marker + QMP `query-block`). `NbdOverlayBackend` wires session-scoped `WriteOverlay` copy-on-write persistence into the NBD server, and `ozma-usb/src/fat32.rs` adds `verify_fat32_layout` and `synthesize_directory_entries` (multi-file FAT32 synthesis/layout verification tested in `fat32_image` and `nbd_overlay`). `FunctionFsLifecycle` sequences ConfigFS function/link creation, injectable mount/`ep0` descriptor write, readiness timeout, bind rollback, and cleanup (temp root/fake mounter/fake UDC tests only). `FunctionFsUac2Endpoint`, `Uac2AudioRing` (`ozma-audio/src/uac2.rs`), and `RingUac2BridgeFactory` (`ozma-node/src/usb_uac2.rs`) now wire bidirectional FunctionFS UAC2 PCM ring transport alongside `Uac2Bridge` (tested with injected fakes). Still missing real FunctionFS vendor daemon/UDC events, real UAC2 UDC/FunctionFS isochronous kernel/hardware transport, ISO directory/Joliet/El Torito parsing, real USB/IP wire security/hotplug, mounts, and node-side gadget teardown. |

The default `ozma-usb` suite is CI-safe: it uses a temporary ConfigFS-shaped
root, the fake controller, recording command runners, in-memory transports, and
ephemeral loopback NBD listeners. It never creates a real gadget, binds a real
UDC, mounts anything, or writes a block device. The QEMU live tests skip when
`qemu-img`/`qemu-io` are absent; the disposable-QEMU QMP test is `#[ignore]` and
gated by `OZMA_NBD_QMP_TEST=1`. The node-side USB tests extend this with a
temp-root create/bind/attach/detach round trip, the fake controller, typed
unavailable-gadget fallbacks, and opt-in loopback NBD start/status/stop; they
also never touch a real UDC, ConfigFS mount, or block device.

## Rust reconciliation — Phase 4: cutover assets

| Item | Status | Evidence |
|---|---|---|
| Clean-host harness | Partial (assets green; full workspace CI green) | `scripts/clean-host/run.sh` + `Containerfile` check native deps, build both binaries, run a bounded or full test selection, verify `--help`, shell/unit syntax, and a synthetic `/health` start. The 2026-11-25 container run passed dependency, build, `--help`, shell/unit, installer dry-run, `ozma-softnode` (111 tests), and synthetic `/health` checks. `cargo test -p ozma-node --lib` now passes 301 tests after the display-select/WebRTC status fixes (the earlier 2 failures were in parallel in-progress display/WebRTC work). A same-day `--host` rerun from frozen `d2b83e9` passed 17/17 with `ozma-node --lib` 312 passed/3 ignored and `ozma-softnode` 111 passed. Current checkout offline verification: `cargo fmt --all -- --check` passed; `cargo clippy --offline --no-deps --workspace --all-targets -- -D warnings` passed across all 44 crates; `cargo test --offline --workspace --exclude ozma-node --no-fail-fast` passed (2,300 passed, 0 failed, 54 ignored); `cargo test -p ozma-node --tests --offline` passed (1,044 passed, 0 failed, 20 ignored); and `cargo test -p ozma-softnode --offline` (139 passed), `cargo test -p ozma-node --bin ozma-node --offline` (27 passed, 0 failed, 0 ignored), `cargo test -p ozma-node --test desktop_profile --offline` (1 passed), `cargo test -p ozma-node --test parity --offline` (23 passed, 0 failed, 0 ignored), and `cargo test -p ozma-agent --offline` (7 passed in `tests/e2e.rs`) passed. Gate 4 is not claimed. See [`clean-host.md`](clean-host.md) and [`phase4-live-demo-report.md`](phase4-live-demo-report.md). |
| Rust-first systemd units | Done (assets) | `scripts/systemd/ozma-node@.service`, `ozma-node-vm@.service`, `ozma-virtual-node.service`, per-profile env examples, and `verify-units.sh`; `systemd-analyze verify` PASS for all three rendered units (systemd 262). Least-privilege and user-unit notes are in `scripts/systemd/README.md`. |
| Install layout | Done (script; not installed on this host) | `scripts/install-rust.sh` installs `ozma-node`/`ozma-virtual-node`, user or system units, and env examples without sudo or enabling units. `--dry-run` writes nothing; Python trees are untouched and remain the rollback path. |
| Demo Rust switch | Done (default Rust; Python rollback retained) | `demo/run_demo.sh` defaults to Rust and starts `ozma-node --profile vm` per demo VM with QMP capture and HLS; `--python` / `OZMA_DEMO_BACKEND=python` retains the rollback path. `--webrtc` / `OZMA_DEMO_WEBRTC=1` opts into the relocated `scripts/webrtc/gst_webrtc_worker.py` helper with capture-fit and settle flags; WebRTC stays off by default because it requires Python 3 and GStreamer. Frozen overlap gates at `6b881a1` passed the default Rust demo and live `ozma-virtual-node` systemd supervisor run; `demo test` had five controller-only assertions covered by recorded waiver W1. See [`phase4-live-demo-report.md`](phase4-live-demo-report.md) and [`phase4-overlap-gates-report.md`](phase4-overlap-gates-report.md). |
| Fresh-host Python-free install | Not done | Depends on the checkout's own tests going green and an end-to-end run. `/usr/bin/env python` is still required only by the controller, not by the node units/installer. The whole-stack reading of Gate 4 is a Phase 5 controller concern; see the Gate 4a/4b split in [`phase4-cutover-audit.md`](phase4-cutover-audit.md). |
| Port privileged `softnode/install` assets | Scripted and rootlessly verified; privileged host run outstanding | `scripts/install-system.sh` now owns system user/group creation, state/runtime/config dirs, udev rules (uinput/hidg/V4L2/render/optional gadget), the AppArmor libvirt-qemu drop-in, tmpfiles/modules-load snippets, and a copy-only libvirt `cgroup_device_acl` snippet; it never enables/starts a unit, invokes sudo, or edits `qemu.conf`. `scripts/verify-system-install.sh` renders all profiles into temp roots and passes 54/54 checks (AppArmor syntax is SKIP when `apparmor_parser` is absent). | `scripts/verify-system-install.sh`, `scripts/systemd/verify-units.sh` (3 system + 3 user) | The privileged run on a fresh host, merging the libvirt snippet into `qemu.conf`, USB-gadget ConfigFS ownership, and real udev/AppArmor validation remain operator/root steps. |
| Cutover audit (2026-11-25; refreshed 2026-12-01) | **Phase 4 not complete; Stage 1 policy recorded** | The original 4b3b875 blocker list is superseded by audit §17.7: overlap gates passed at `6b881a1`, waiver W1 recorded for five controller-only demo assertions, and `rust-cutover-0.1.0-python-rollback` created. Python-tree deletion remains NO-GO because parity providers and references remain. The three legacy tree READMEs and `CONTRIBUTING.md` limit changes to security fixes and critical compatibility repairs; that policy was committed in `c654c4c`. |
| Supervisor child argv parity (P0) | Done (code + tests) | `build_child_argv` forwards HLS/codec, per-VM display/guest-IP/USB/Looking Glass, WebRTC, VNC capture, audio routing, libvirt power/domain metadata, discovered PCI BDFs, and shared host/registration metadata when configured. `UdcAllocator` coordinates collision-free per-VM gadget/UDC assignments across multiple VMs (with release/reuse). `discover_vm_displays` now derives outputs only from `VMInfo.displays` entries with known non-zero geometry; a VNC port, libvirt domain, or QMP socket alone leaves display mappings empty until configured with `--display-output`. The geometry rule is covered by `cargo test -p ozma-softnode supervisor::tests::discover_vm_displays --offline` and `cargo test -p ozma-softnode supervisor::tests::build_child_argv_and_node_spec_wire_multivm_usb_and_explicit_displays --offline`. Broader supervisor test evidence: `cargo test -p ozma-softnode --offline` passed 146/146 (0 failed, 0 ignored). Remaining: RTSP/WebTransport host service/firewall configuration. See [`phase4-supervisor-parity.md`](phase4-supervisor-parity.md) and audit §18. |
| Install/runtime cutover (P0) | Done (dry-run; not installed) | `install.sh` defaults to Rust `ozma-node`/`ozma-virtual-node` with `--dry-run` and a labelled `--legacy-python`; `demo/run_demo.sh` defaults to `--rust`; Docker is controller-only; the GStreamer WebRTC helper moved to `scripts/webrtc/` with a compatibility shim and installer integration. Remaining Python references are enumerated file:line in [`phase4-install-cutover.md`](phase4-install-cutover.md). |
| Registration parity (P0) | Done (honest subset) | `seat_id`, configured-only `vnc_host`/`vnc_port`, and `vm_ip` + `vm_guest_ip`; VBAN/camera/Sunshine omitted and advertised as unsupported; credential-shaped TXT keys rejected. Controller discovery updated. See [`phase4-registration-parity.md`](phase4-registration-parity.md). |
| Controller-only surfaces (P0) | Partial (typed 501 plus implemented subsets) | Unsupported RPA, backup, serial, RGB, and current sub-surfaces return stable `supported:false` bodies; real Rust subsets are advertised separately, including RPA input/OCR/`set_boot_usb`/script actions, local/cloud/app-profile Restic backup, opt-in serial (including break/dial/sanitized logging), and `/ui/windows` projection of measured Window/Dialog nodes from the active scene. `/ui/windows` reports unavailable with an empty result when no scene exists and does not claim OS-wide enumeration or invent process metadata. RPA output caps: `cargo test -p ozma-node --lib rpa:: --offline` passed 11 tests; focused controller compatibility passed 14. UI window projection/unavailable tests passed 2/2, and the controller-surface test passed 1/1. Controller proxies preserve typed node responses. See [`phase4-controller-surfaces.md`](phase4-controller-surfaces.md). |
| Physical scene IR | Partial | `PhysicalScene` processing caps scenes at 2,048 nodes and wireframes at 240×100; CDP `DOMSnapshot` conversion, guarded node scene ingestion, and a controller `POST /rpa/scene` proxy with write scope and a 2 MiB body bound; live `BrowserSceneHub` placement conversion, OCR box fusion, `/ui/scene` plus controller proxy, and `/ui/hints` projection are implemented. Oversized pushed trees return typed 413. Linux AT-SPI2, visual detection, and CDP are opt-in desktop modes (`--ui-accessibility`, `--ui-vision`, or `--ui-cdp-endpoint`, mutually exclusive); `/ui/hints` is public and returns their accessible labels, detected boxes, or page text. CDP requires an explicit endpoint and viewport, caps target lists at 256 KiB and snapshot messages at 8 MiB, and caps scenes at 2,048 nodes. The vision detector caps frames at 16 MP, candidates at 8,192, and output at 2,048 nodes. `ozma-node` CLI parity flags (`--connect-url`, `--desktop-audio-provision`, `--portal-restore-token-file`) are wired; Windows/macOS accessibility adapters remain unimplemented. Previously verified: `cargo test -p ozma-node --lib scene --offline` passed 23/23 (0 failed, 0 ignored, 911 filtered out), covering `PhysicalScene` conversion, `POST /ui/scene` DOM snapshot ingestion, `/ui/hints`/`/ui/scene`, `BrowserSceneHub`, CDP, AT-SPI2, and vision providers; `cargo test -p ozma-node --bin ozma-node --offline` passed 26/26. See [`phase4-controller-surfaces.md`](phase4-controller-surfaces.md). |
| RPA real subset | Partial | Real type/key, coordinate and Tesseract text click, `POST /api/v1/rpa/click_element` (`rpa.click_element`, matching UI elements by `id` or `label` against the active/pushed scene or OCR), `POST /api/v1/rpa/set_boot_usb` (`rpa.set_boot_usb`), `POST /api/v1/rpa/wait_for_text`, `POST /api/v1/rpa/wait_for_any_text`, expanded `POST /api/v1/rpa/script` bounded command subset (64 commands, 16 KiB, 1024 typed characters, 60 seconds cumulative wait; supports `key`, `type`, `click`, `click_text`, `click_element`, `wait`, `wait_for_text`, `wait_for_any_text`, `screenshot`, `ocr`, `set_boot_usb`), Tesseract-confirmed `enter_bios` with bitmap BIOS screen detection fallback (`detect_bios_bitmap_screen`), screen read with opt-in line boxes, screenshot, and OCR with capability advertisement; bitmap BIOS mode in `wait_for_text`/`wait_for_any_text` and unrestricted script commands remain typed 501 / unsupported. See [`phase4-rpa-report.md`](phase4-rpa-report.md). |
| Desktop compatibility | Partial | Desktop-profile geometry, multi-output/logical-monitor layout with verified rollback, clipboard (own-owner lifecycle via `xclip`/`xsel` on X11 and `wl-copy`/`wl-paste` on Wayland), wallpaper (`feh`/`xwallpaper` on X11 and `swaybg` on Wayland), explicit `DISPLAY`/`WAYLAND_DISPLAY`, typed no-display. Wayland `wlr-randr` layout query (`--json` with plain-text fallback), apply, and rollback; X11 `cvt` modeline parsing and `xrandr --newmode`/`--addmode` for missing modes; non-Linux `WindowsDisplayProvider`/`MacOsDisplayProvider` capture selection; and `ozma-node` CLI wiring (`--connect-url`, `--desktop-audio-provision`, `--portal-restore-token-file`). Verified: `cargo test -p ozma-node --lib desktop_compat::tests --offline` (41 passed, 0 failed, 3 ignored) and `cargo test -p ozma-pipewire --offline` (32 lib + 3 integration + 6 streams + 4 video + 2 doctests passed, 0 failed, 0 ignored). Live Xorg capture/HLS/video/input/geometry/wallpaper/audio and layout/monitor round-trips; no MST or Wayland logical-monitor/`same_as`/non-uniform-scale. See [`phase4-display-layout-report.md`](phase4-display-layout-report.md). |
| V4L2 capture live | Partial | Real v4l2loopback MJPEG/YUYV/NV12 capture, snapshot, `/video`; `--capture-device` selects the actual source (no fallback); HLS converts MJPEG/YUYV/NV12 or copies compressed H.264/HEVC/AV1 with real keyframes. Raw compressed snapshot/video typed unsupported; AV1 HLS is fMP4. See [`phase4-v4l2-media-report.md`](phase4-v4l2-media-report.md). |
| Audio routing live | Resolved (live) | Real PipeWire apply/remove volume+mute, source-monitor routing, play/stop with captured tone; fixed missing-sink fallback. `/audio/nodes` real graph; `/audio/sweep` measures peak/RMS/noise/impulse/RT60 + 10 octave bands with target comparison and advisory gains; atomic 0600 profile GET/POST/DELETE; active EQ via a private `libpipewire-module-filter-chain` child on a disposable sink with clean removal and unchanged default graph. See [`phase4-room-eq-report.md`](phase4-room-eq-report.md). |
| Backup provider (local + cloud + app profiles) | Partial | Restic status/init/run/snapshots/restore/delete/stats/verify/estimate with allow-listed paths, 0600 password, cleared env, bounded output; live byte-identical restore, stats, 1% verify, corruption typed. Cloud Restic repo targets (`s3:`, `b2:`, `rclone:`, `rest:` via `CloudRepoTarget`/`CloudCredentials`) add strict URI/SSRF/credential validation and secret redaction, plus app-specific backup target profiles/presets (`app_profiles` / `app_data_root`). See [`phase4-backup-report.md`](phase4-backup-report.md). |
| Storage/apps/self | Resolved (read-only + opt-in control) | Guarded `/storage`, `/apps` (bounded, no cmdline/env), `/self`, `/storage/health` (SMART+md) and `/storage/smart?device=` with strict validation/privacy defaults. `--app-control` exact-PID terminate/signal/suspend/resume with start-time revalidation, self/tree/PID-1/kernel-thread/other-user refusals, KILL confirmation, TERM→KILL escalation; live scratch process. No kiosk/schedule/usage enforcement. See [`phase4-app-control-report.md`](phase4-app-control-report.md). |
| Bluetooth | Partial | Opt-in BlueZ status/devices/scan + explicit-MAC pair/connect/disconnect/forget (`/bluetooth/{status,devices,scan,pair,connect,disconnect,forget}`) plus wired bearer-guarded routes (`POST /bluetooth/power`, `POST /bluetooth/trust`, `GET/POST /bluetooth/a2dp`), bounded scans with guaranteed scan-off, no auto-trust, BlueZ-confirmed success; `BluetoothService` adapter power (`set_adapter_power`), explicit device trust (`set_device_trusted`), and A2DP profile status/selection (`a2dp_profile_status`, `set_a2dp_profile`) tested with mock runners and route tests (`cargo test -p ozma-node --lib bluetooth --offline`: 26 passed, 0 failed, 0 ignored); live `hci0` scan. No push-to-node yet. See [`phase4-bluetooth-report.md`](phase4-bluetooth-report.md). |
| Media live validation | Done (live at `e40e62c`) | `/video` real changing JPEG parts, clamps/typed errors/cap/cleanup; VNC password auth, real client frames/input, TigerVNC RFB 3.8 + VncAuth + ZRLE, registration advertise/retract; demo + clean-host 22/22. See [`phase4-live-cutover-report.md`](phase4-live-cutover-report.md). |
| Privileged install gate | Done (installed, reversible) | Real root install + idempotent re-run: account, 4+4 units, 6 udev rules, AppArmor drop-in, tmpfiles/modules-load, `/etc/ozma`, state/runtime dirs; `qemu.conf` untouched; nothing enabled/started. Release binaries installed with matching SHA-256; verify-units 8/8, systemd-analyze 4/4, udevadm 6/6, transient service-account runs; verifier 82/0/1; env examples `root:ozma-node 0640`. Packaged `ozma-node@vm.service` ran as `ozma-node` with fake capture (health/connection/snapshot/HLS/video/auth 401) and stopped cleanly; udev/tmpfiles/modules applied. See [`phase4-systemd-runtime-report.md`](phase4-systemd-runtime-report.md). |
| USB FunctionFS handoff | Done (live) | Mount-before-bind phases with reverse rollback; shutdown does a single ConfigFS newline unbind, bounded daemon join, flush, then unmount/remove (zero-byte unbind no-op fixed). Live dummy_hcd: host SCSI write/read-back, 62 CBW/CSW, 0.23 s shutdown, one unbind, flush, no leftovers. See [`phase4-functionfs-media-report.md`](phase4-functionfs-media-report.md). |
| Real Xorg seats | Done (live) | `--seat-display xorg` with explicit dummy/libinput config, private auth, no VT/GPU interaction. Two seats: `KEY_A` only on `:90`, `KEY_B` only on `:91`; release re-enabled the other seat. No DRM scanout/compositor. See [`phase4-xorg-seat-report.md`](phase4-xorg-seat-report.md). |
| Release-profile install | Done | Release node 37.5 MB vs 404 MB debug, four binaries hashed and installed to `/usr/local/bin` and `~/.local/bin`, units verified, transient service-account runs 0. See [`phase4-release-install-report.md`](phase4-release-install-report.md). |
| USB real hardware | Partial | dummy_hcd: ConfigFS mass storage + node gadget host SCSI write/read-back, FunctionFS daemon 109 CBW/CSW file round-trip, USB/IP vhci attach + read-back. UAC2 blocked by dummy_hcd lacking ISO endpoints. See [`phase4-usb-hardware-report.md`](phase4-usb-hardware-report.md). |
| Mesh live dataplane | Partial (live green) | Two-namespace handshake + ping/UDP through TUN/pump; fixed iproute2 persist fallback, non-overlay drop classification, cooperative shutdown, and timer-driven peer expiry. Same underlay/overlay address still needs a policy route. See [`phase4-mesh-live-report.md`](phase4-mesh-live-report.md). |
| DRM leasing | Partial | `drm`-crate connector+CRTC(+plane/writeback) leases, vkms auto-select, fd inheritance, revoke/re-acquire; atomic moving-damage flip loop (12/12, 30/30, zero drops); writeback capture of visible RGB frames with checksum matching (4 frames, 0 mismatches) and a typed CRC blocker. No compositor. See [`phase4-kms-scanout-report.md`](phase4-kms-scanout-report.md). |
| Libvirt power/capture | Resolved (live) | Real domain state matched `virsh`; pause/resume/stop/start/reset; ACPI off returns 202 pending while running; invalid domains typed `domain-not-found`; `--libvirt-uri` passes `--connect`; pre-first-frame display geometry is `0x0`/unknown. See [`phase4-libvirt-fixes-report.md`](phase4-libvirt-fixes-report.md). |
| Delete Python node trees | Blocked; criteria published | One-release overlap is tagged `rust-cutover-0.1.0-python-rollback` at `6b881a1` (waiver W1 for five controller-only demo assertions). Do not delete until every checkbox in [`phase4-cutover-audit.md`](phase4-cutover-audit.md) §9 is green on a frozen commit and the Python-only providers/CI references are resolved. |
| Live default-Rust cutover (validation) | Done (two regressions fixed) | Default `demo/run_demo.sh` passed discovery, health/detail, dashboard, HLS + proxy, snapshots, QMP input, paste, 24/24 switching, and graceful shutdown with no orphans. `--webrtc-fit-capture` and `demo test` cleanup were fixed afterward; a live WebRTC two-peer re-run is still pending. Clean-host `--host` 20/20 on detached `1cd866d`. See [`phase4-live-cutover-report.md`](phase4-live-cutover-report.md). |
| UAC2 bridge → audio/node | Partial | ALSA/PipeWire adapters + dedicated pump; `FunctionFsUac2Endpoint`, `Uac2AudioRing` (`ozma-audio/src/uac2.rs`), and `RingUac2BridgeFactory` (`ozma-node/src/usb_uac2.rs`) provide bidirectional FunctionFS UAC2 PCM ring transport; `/usb` reports `configured/running/stopped` with counters and typed errors, and `running` requires USB-side data. Fake-endpoint tests verify ordered retry of short playback writes and typed failure/no packet count for short capture writes (`cargo test -p ozma-usb --test uac2_bridge --offline`: 19 passed). Real ALSA/UDC stall timing and ISO data remain hardware-gated; the host-vudc kernel stubs ISO with `-EXDEV`, and `dummy_hcd` lacks ISO. See [`phase4-uac2-node-report.md`](phase4-uac2-node-report.md) and [`phase4-uac2-vudc-report.md`](phase4-uac2-vudc-report.md). |
| USB FunctionFS/SCSI/USB-IP | Partial | Typed FunctionFS lifecycle, SCSI BBB overlay-backed writable media with persistence, bounded USB/IP daemon with authorization and fail-closed TLS. No real UDC, wire protocol, or `vhci_hcd`. See [`phase4-usb-completeness-report.md`](phase4-usb-completeness-report.md). |
| Multi-seat input isolation | Partial | `ozma-seat-input` helper (`EVIOCGRAB` + uinput) with typed protocol, validation, rollback, idempotent release, and SIGTERM cleanup; supervisor `--input-isolation helper`; `--input-targeting` restricts each private display to its seat's named devices with rollback/re-apply. Xvfb exposes only core devices, so physical targeting needs Xorg/compositor seats. See [`phase4-multiseat-input-report.md`](phase4-multiseat-input-report.md). |
| Mesh dataplane | Partial | Opt-in `--mesh-dataplane` programs TUN/address/MTU/forwarding/routes/NAT with exact argv, injectable seams, reverse rollback, idempotent teardown, typed root/kernel errors; the bounded TUN↔tunnel pump adds real counters/drops, short-read/partial-write handling, and teardown on failure. Status separates dataplane/pump from handshake peers. See [`phase4-mesh-dataplane-report.md`](phase4-mesh-dataplane-report.md). |
| VNC ZRLE + cursor | Partial | Per-client zlib ZRLE, Hextile, ZLib, Tight (Basic/Fill/Copy/Palette, gradient, JPEG quality, compression levels), exact `SetEncodings` preference, per-sub-path fallback, empty cursor, opt-in Latin-1 clipboard, and server-side ExtendedDesktopSize on frame-size change with honest `SetDesktopSize` denial. TigerVNC live; wire probes decoded all. No TLS. See [`phase4-vnc-server-report.md`](phase4-vnc-server-report.md). |
| Meeting detection | Partial | Opt-in managed detector with restart backoff, typed errors, bounded status, and controller `GET /api/v1/meeting/status` with whitelisted projection/redaction; active only from real detections. See [`phase4-meeting-detect-report.md`](phase4-meeting-detect-report.md). |
| Node `/video` MJPEG | Partial | Public `GET /video` + `/display/mjpeg` MJPEG with bounded fps/quality, `?console=`, first-frame-before-response, 4-stream cap, backpressure, cleanup, typed errors, and `video` status. `codec=h264|hevc` MPEG-TS; `codec=av1` fMP4 with real init/sync and probed encoders; live ffprobe decoded all. HLS adds opt-in AAC audio from an explicit/derived monitor with `{console}` templates and A/V-aligned segments (live h264/hevc + aac). See [`phase4-hls-audio-report.md`](phase4-hls-audio-report.md). |
| Serial console | Partial | Opt-in `--serial-device` status/write/read/SSE with fixed ring (256 KiB/4 MiB max), flow control, DTR/RTS + modem lines, bounded same-path reconnect (exponential, typed exhaustion), bounded serial break (`POST /serial/break`), bounded modem AT dial helper (`POST /serial/dial`, `validate_at_command`), and rotated sanitized session logging (`RotatingSessionLog`, `sanitize_session_log_bytes`). `GET /serial/state` projects `connected`, `port`, `baud`, and exact Rust-retained `buffer_lines` from a separate lossy decoded-line tracker (1,000 retained, 16 KiB max per line); Python retains up to 5,000, so Rust intentionally applies a stricter memory bound. Overlong records are discarded through newline and counted in `line_overflows`. `POST /serial/send` is a bounded node-side legacy alias that writes exact text without a newline and returns a boolean success result. `GET /serial/buffer` and `/serial/text` expose recent decoded lines with measured receive timestamps (buffer) and newline-joined text; both default to 200 and cap at 1,000. The controller poller can consume `/serial/buffer` through its direct legacy fallback; no new controller proxy was added. The controller poller consumes Rust byte cursors and falls back to legacy Python line buffers. DTR/RTS control requires controller `SCOPE_WRITE` and node `--serial-control`. Targeted serial/controller tests cover line parsing, cap/overflow, capability advertisement, and configured/unconfigured route behavior. Live socat PTY write/read/SSE/disconnect/reconnect. One device. See [`phase4-serial-report.md`](phase4-serial-report.md). |
| 1-Wire / I²C / SPI / GPIO / CAN | Partial | Opt-in `/buses/*`: read-only CRC 1-Wire; `BUS:ADDR` I²C with byte/word/block, 10-bit & combined `I2C_RDWR` (`POST /buses/i2c/:bus/:addr/rdwr`), optional SMBus block/PEC, PMBus ID; `/dev/spidevX.Y` SPI including multi-segment `SPI_IOC_MESSAGE(N)` (`POST /buses/spi/:device/transfer`); `CHIP:LINE` GPIO get/set/pulse & edge-event polling (`POST /buses/gpio/:chip/:line/events`); `IFACE[:send]` SocketCAN with bounded capture/status/classic+FD send, acceptance filters (`POST /buses/can/:iface/filters`), and ISO-TP segmentation/reassembly (`POST /buses/can/:iface/isotp/send|reassemble`); allowlisted IIO read-only; allowlisted PWM get/set (with polarity & `POST /buses/pwm/:chip/:channel/unexport` cleanup); DDC/CI VCP get/set/capabilities. The controller exposes documented paths through an allowlisted proxy, with GET/read and POST/write scopes. Live i2c-stub (PEC/SMBus typed), gpio-sim, vcan; IIO/PWM typed unavailable. Pi 5 live: HDMI-DDC EDID reads (`i2c-13/0x50`), GPIO get/set (`gpiochip0:22`), SPI allowlist-only (boot flash), DDC typed failure on a non-DDC/CI display, and PMBus `pmbus:false` for the EDID EEPROM. DDC multi-monitor and successful physical DDC VCP access remain open. See [`phase4-bus-protocols-report.md`](phase4-bus-protocols-report.md). |
| FunctionFS media daemon | Partial | Supervised daemon owns ep0/bulk, waits for ENABLE/DISABLE/UNBIND with polling IO, serves SCSI, reloads overlay on rebind; node selects it via `--usb-functionfs-mount`, `/usb/media` reports daemon/transport counters, and `--usbip-linux-adapters` injects the Linux adapters. Default kernel-required. See [`phase4-functionfs-media-report.md`](phase4-functionfs-media-report.md). |
| FunctionFS SCSI media | Partial | `MassStorageLoop` CBW/data/CSW over injectable bulk transports with deadlines, bounds, and counters; `--usb-media-export*` auto-start with capped restart/backoff, overlay persist/reload, stats preservation, and honest exhaustion; `/usb/media` + `/usb/hotplug`. No real UDC/kernel mount. See [`phase4-functionfs-media-report.md`](phase4-functionfs-media-report.md). |
| VNC OCR screen read | Resolved (controller) | Tesseract confidence parsed as float (no longer discarded), native PSF fonts, 8×16 grid detection, large-frame Tesseract preference, `low_confidence`/`unavailable` instead of garbage. Live frame now reads Alpine boot text at ≈0.80 confidence. See [`phase4-vnc-ocr-report.md`](phase4-vnc-ocr-report.md). |
| Packaging — multiseat/meeting | Resolved (assets) | `install-rust.sh` installs `ozma-multiseat` + `ozma-meeting-detect` with opt-outs, a hardened `ozma-multiseat.service`, and env assets. `verify-units.sh` 8/8; `verify-system-install.sh` 82 passed/1 skipped. Meeting-detect on-demand only. See [`phase4-packaging-report.md`](phase4-packaging-report.md). |
| Mesh / Ozma Connect | Partial | Opt-in `--mesh` (userspace/kernel WG), honest states, handshake-confirmed peers, typed errors, connect routes; opt-in `--connect-url` / `--connect-token` wires `ConnectRelayClient` into `ozma-node` for registration, heartbeat, metrics push, mesh peer fetch, and WireGuard relay setup (`cargo test -p ozma-node --lib connect_relay --offline`: 5 passed, 0 failed, 0 ignored). `_ozma-mesh._udp` discovery with `--mesh-trust`/static peers, underlay endpoints, `/32` routes, TTL; Ed25519-signed ads (`--mesh-cluster-key-file`) cover id/mesh-ip/pubkey/prev/port/ts/nonce/caps with tamper/replay/staleness rejection; rotation re-signs; live signed discovery and wrong-key rejection. No per-node CA, preshared keys, multi-hop. See [`phase4-mesh-discovery-auth-report.md`](phase4-mesh-discovery-auth-report.md). |
| RFB/VNC server | Partial | Opt-in `--vnc-server` RFB 3.8, Security None, loopback default, Raw encoding, real geometry, key/pointer into the input sink, bounded viewers/slow-client coalescing; registration advertises the bound endpoint only while listening. Live asyncvnc + TigerVNC. No auth/TLS or Tight/ZRLE. See [`phase4-vnc-server-report.md`](phase4-vnc-server-report.md). |
| USB/IP wire protocol | Partial | Typed DEVLIST/IMPORT codec (`0x0111`), bounded server with out-of-band credentials and existing authorization, attach only from a real kernel vhci port; loopback TCP test. No URB data path or in-process TLS. See [`phase4-usbip-protocol-report.md`](phase4-usbip-protocol-report.md). |
| Per-seat display isolation | Partial | Opt-in `shared|xvfb|xephyr|xorg|weston|sway`; Xvfb, real Xorg (dummy/libinput), headless Weston, or headless sway with private runtime/socket and readiness. Live Xorg per-display key isolation; live Weston two compositors; live sway wlroots virtual keyboard/pointer delivered `a` only to seat A and `b` only to seat B, pointer accepted. `--seat-input wayland` opt-in, sway-only, no physical-isolation claim; helper-uinput attachment remains. No DRM scanout/compositor handoff. See [`phase4-wayland-input-report.md`](phase4-wayland-input-report.md). |
| Multi-seat node report | Partial | Opt-in `--multiseat --seats-file`, public read-only `GET /api/v1/seats`, persisted plan/availability, `node_seat`, explicit external lifecycle; typed 503 on store failure. Controller grouping consumes it with typed `node_errors`. `ozma-multiseat` `ProcessLauncher` real-process supervisor tests pass (`cargo test -p ozma-multiseat --test process_supervisor --offline`: 14 passed, 0 failed, 0 ignored). No node-owned start/stop. See [`phase4-multiseat-node-report.md`](phase4-multiseat-node-report.md). |
| USB/IP bulk data path | Partial | Typed SUBMIT/RET/UNLINK codec plus bounded relay (unlink, cap, idle timeout, cleanup); a successful IMPORT now requires a real vhci port **and** a kernel data endpoint, then relays on the same authenticated connection with attach rollback on failure. No in-tree kernel adapter. See [`phase4-usbip-data-report.md`](phase4-usbip-data-report.md). |
| USB kernel + FunctionFS adapters | Partial | `LinuxUsbIpHostBackend` (fake sysfs/runner, exact argv, auth-before-command, rollback, zero-based ports), `LinuxUsbIpKernelDataEndpoint` over the imported TCP URB phase, and `PollingFileEndpointIo` with safe `poll(2)` deadlines. Real kernel/hardware tests env-gated. See [`phase4-usb-kernel-adapters-report.md`](phase4-usb-kernel-adapters-report.md). |
| VNC authentication | Resolved (software) | Opt-in RFB type 2, DES known-answer tested, constant-time compare, redacted/zeroized key, one attempt; non-loopback requires password or explicit override; max clients/idle timeout. No TLS. See [`phase4-vnc-server-report.md`](phase4-vnc-server-report.md). |
| CI / release / container gate | Resolved (assets + gate) | Blocking Rust workspace gate, optional legacy Python jobs, Rust binary/helper release assets, controller-only image, Rust-first Makefile. `--container --full` passed at `08393e7` (2469/0/42); `--host` 22/0/0. See [`phase4-ci-release-report.md`](phase4-ci-release-report.md), [`phase4-container-gate-report.md`](phase4-container-gate-report.md). |
| WebRTC modeset robustness | Resolved (live) | Settled-head probe (default 4000 ms, `--webrtc-settle-ms` 0–5 s, 8 s bound), last-size fallback, modeset scaling, and `webrtc_geometry`. Live at `7b9c0a1`: both nodes native 1280x800 `settled=true`, two direct peers + proxy connected/ICE completed, ~350 buffers each. Per-console audio template `{console}` wired per helper with bounded validation. See [`phase4-multiconsole-webrtc-audio-report.md`](phase4-multiconsole-webrtc-audio-report.md). |
| Native Rust WebRTC helper | Partial (interop green) | `ozma-webrtc` speaks the helper protocol, reads BGRA shm, encodes H.264/OpenH264, uses webrtc-rs ICE/DTLS/SRTP, bounded drop-newest, clean shutdown. Native Opus audio captures an explicit PipeWire/pulse monitor, 20 ms reframing, offered m-line; live A/V peer decoded 406 Opus buffers + 216 video frames. `--webrtc-native`, `webrtc_backend`, node audio intent without sample claims, installer opt-out. No TURN live/browser matrix/remote-audio receive. See [`phase4-native-webrtc-integration-report.md`](phase4-native-webrtc-integration-report.md). |

Verification added by this work:

```bash
scripts/clean-host/run.sh --check-deps
scripts/clean-host/run.sh --container          # 2026-11-25: node tests red in parallel work
scripts/clean-host/run.sh --host --full
scripts/systemd/verify-units.sh                # PASS (3 units)
scripts/install-rust.sh --dry-run --from-target target/debug --prefix /tmp/ozma-install
bash -n demo/run_demo.sh scripts/install-rust.sh scripts/clean-host/*.sh
```

## M0 — Contract and cleanup

| Item | Status | Evidence |
|---|---|---|
| Shared `ozma-protocol` crate | Done | capabilities, sessions, permissions, transports, displays, input, control, diagnostics, errors; 19 tests |
| Node builds without native OpenSSL | Done | `ozma-node` uses `reqwest` + `rustls-tls` |
| Versioned node API | Done | `/api/v1/health`, `/node`, `/capabilities`, `/diagnostics`, `/metrics`, `/sessions`, `/displays`, Hestia capability discovery |
| Fake session reaches `Ready`/`Streaming` | Done | `cargo test -p ozma-node --test m0_acceptance` |
| Fake capture/encoder/transport | Done | `ozma-media`, `ozma-capture`, `ozma-encode`, `ozma-transport` |
| OpenAPI/JSON schema | Done | `docs/openapi.yaml` covers the node API, sessions, displays, transport, diagnostics, and errors |
| Orphaned legacy modules wired or deleted | Partly done | `src/` prototypes deleted; `ozma-node/src/tasks/udp.rs` replaced by `controller_compat`. `ozma-node/src/{capture,serve,hotplug}.rs` and the remaining `src/tasks/*` are still unreferenced and stay with the Phase 2 HLS/task wiring |

## M1 — One real media path

| Item | Status | Evidence / limit |
|---|---|---|
| V4L2 discovery | Done | `/dev` + sysfs; no C deps for discovery |
| V4L2 MMAP capture | Done | real single-plane MMAP worker; tested against a real MJPEG camera (1920x1080) |
| PipeWire video capture | Done | `ozma-pipewire` `PipeWireVideoSource` (BGRA/BGRx/RGBx/I420/NV12/YUYV, explicit MemFd buffer params) and `ozma-capture::PipeWireCaptureProvider`; real camera captured 1920x1080 YUYV through PipeWire with 0 dropped. `CaptureRegistry::system_with_pipewire()` keeps V4L2 registered. Portal ScreenCast node adapter point documented; portal consent flow not run |
| Encoder selection/probe | Done | hardware preference, software fallback, probe records |
| Real H.264 encode | Done | `ozma-encode` OpenH264 software backend: MJPEG/NV12/YUYV/RGB/BGRA → I420 → Annex-B, real probe, keyframes |
| Real-camera end-to-end | Validated | `/dev/video0` 1920×1080 MJPEG → VAAPI High-profile H.264 → QUIC fragments → client reassembled and decoded a 45 KB keyframe to 1920×1080 PPM |
| Native QUIC session | Done | real QUIC + rustls, ALPN `ozma/1`, control stream + datagrams |
| Scoped view/control grants | Done | HMAC session tokens, permission sets, view-only input rejection |
| Workstation consent | Done | consent policy + session state machine; denied consent blocks start |
| HID input sink | Done | gadget writes, 6-key limit, absolute/relative reports, release-all, fake/recording sinks |
| Audio path | Done | `ozma-pipewire` native capture/playback and `ozma-audio` Opus; node prefers PipeWire and falls back to ALSA/fake. `AudioReframer` re-blocks 1024-sample PipeWire buffers into 960-sample Opus frames; real PipeWire capture now encodes without errors. `OZMA_AUDIO_SOURCE=fake` provides a paced tone |
| Video fragmentation/reassembly | Done | protocol fragment header, node splitter, client `VideoAssembler` |
| Client camera/mic uplink | Done (browser + native) | `ChannelKind::Camera` + `CaptureStart/Stop/State` + `KeyframeRequest`; node decodes H.264/Opus into a bounded hub with `/api/v1/sessions/{id}/capture` and a PPM proof endpoint. Chromium/Firefox published 1280x720 camera + mic (node decoded both, PPM valid). Native `ozma-client`/`ozma-play` published a real `/dev/video0` (VAAPI/OpenH264, 1920x1080) and PipeWire microphone (499 packets, 958,080 samples); `--camera`/`--mic` flags |
| Input release on disconnect/control loss | Done | `InputReleased` + `ReleaseAll`; QUIC test checks the sink is cleared |
| Session offer with token | Done | `POST /api/v1/sessions` returns a QUIC offer when configured |
| Client video decode | Done | `ozma-decode`: OpenH264 H.264 decoder, I420/RGBA/PPM output, Opus decode; real 1920×1080 frame decoded and saved as PPM |
| Controller connect flow | Done | `ozma-client connect`: controller discovery/activation → node session create/consent/start → transport certificate → QUIC media probe |
| Client playback | Done | `ozma-playback`: PipeWire audio sink with ALSA fallback, null/PPM/window video sinks, bounded playback engine |
| Live playback CLI | Done | `ozma-play`: decode video/audio and present to PPM, null, or optional `minifb` window |
| Native client | Done | `ozma-client` controller/node clients, connect/probe CLI, fragment reassembly, optional decoded PPM frame; desktop rendering is external |
| Input latency measurement | Done (send → encoded frame) | `control.InputLatency`/ack and `ozma-client probe --input-latency`; decode/display/scanout are not included, so no <30 ms SLO claim |

## M2 — Remote monitor spike

| Item | Status | Evidence / limit |
|---|---|---|
| `VirtualDisplayProvider` + fake provider | Done | `ozma-display`, 44 tests |
| EDID builder | Done | 128-byte EDID 1.4 base block, checksum test |
| Topology + input mapping | Done | scale 100/125/150%, rotation 0/90/180/270 |
| API display create/list/destroy/mode/DPMS/topology | Done | backed by the fake provider; real provider gated |
| Xorg + modesetting + EVDI + libevdi spike | Documented, not run | `docs/remote-display-evdi-spike.md` |
| Real EVDI provider | Scaffold only | `EvdiProvider` detects prerequisites and refuses unsupported |
| Browser WebTransport | Done (Chromium + Firefox) | Node `wtransport` listener with ECDSA/14-day certificate pinning, session offers, and uni-stream resources. Headless Chromium ran the full path: CORS session create/start, hash-pinned WebTransport, Hello/HelloAck, live video, and the Rust/wasm viewer rendered 1920x1080 frames. A flipped certificate hash failed the handshake. Firefox/Chrome/Safari matrix and audio are not yet exercised |
| SSH/Unix fallback, passkeys | Not started | — |

## Remote scene outputs (development, loopback)

| Output | Status | Evidence / limit |
|---|---|---|
| RDP | Direct surface + auth validated | FreeRDP shadow subsystem writes OZFR frames into its own primary surface (no Xvfb/ffplay); TLS-only, token/user auth, viewer limit. Stock `xfreerdp3` verified frames and rejection paths. RDPEGFX/H.264 and scene flattening remain. |
| SPICE | Direct surfaces + auth validated | QXL secondary surfaces for image placements, damage rectangles, TLS-only ticket auth, PCM playback channel. `spicy`/screenshot tests verified movement, removal, damage, auth rejection, and playback channel init. One viewer; no SPICE video codec/A-V sync. |
| Xpra | Video path validated at wire level | Handshake fields, PNG delivery, draw acknowledgement, placement-only updates, codec negotiation, and encoded H.264/VP8/VP9/JPEG frames. Stock Xpra remains unverified; compressed hello records are not accepted. |
| Browser scene producer | Live bridge | WebSocket `/api/v1/browser/scene/ws` ingests browser-painted scenes; bounded resource/commit/video hub, `live.mjs` fixture bridge; browser video is metadata-only. This is a producer path, not the viewer. |
| Web viewer | Done (H.264, Chromium + Firefox) | Native Ozma client compiled to wasm32 (`ozma-web`): WebTransport session, shared `ozma-client-core` framing/`VideoAssembler`, WebCodecs H.264, canvas, Opus/Web Audio, pointer/keyboard (USB HID) input, and camera/mic uplink. Chromium and Firefox both rendered live video, decoded a paced Opus stream, published a 1280x720 fake camera (node decoded 117/78 frames) and 376,320 microphone samples, and measured a non-zero analyser level |
| VNC | Development output | RFB 3.8 framebuffer server with damage updates; viewer input discarded. |
| Google Cast | Development output | Live HLS composed output with local playback validation; physical receiver and controller integration remain open. |

These are **development outputs**, not the native Ozma session protocol. RDP and
SPICE currently receive composed pixels; direct graphics surfaces, viewer
authentication, and Xpra video are being extended in separate workstreams.

## Verification

```bash
cargo test --workspace                                   # 3253 passed, 74 ignored (current)
cargo test -p ozma-node --test parity                    # Python/controller parity baseline (16)
cargo test -p ozma-node --lib                            # node API, compat, session unit tests (136, 2 ignored)
cargo test -p ozma-qmp -p ozma-input -p ozma-power       # QMP, uinput/QMP sinks, power (166)
cargo test -p ozma-capture -p ozma-display -p ozma-audio # VM capture, display model, audio target
cargo test -p ozma-aperture                              # aperture meet/receipts/policy loader
cargo test -p ozma-node --test quic_session              # real QUIC end-to-end
cargo test -p ozma-node --test m0_acceptance
cargo test -p ozma-capture                               # opt-in real camera/v4l2loopback tests are ignored
OZMA_CAPTURE_TEST_DEVICE=/dev/video2 \
  cargo test -p ozma-capture -- --ignored real_v4l2_capture
OZMA_VNC_TEST=1 OZMA_VNC_HOST=127.0.0.1 OZMA_VNC_PORT=5901 \
  cargo test -p ozma-capture -- --ignored real_vnc_ffmpeg_captures_a_frame
OZMA_TEST_CAPTURE_DEVICE=/dev/video0 \
  cargo test -p ozma-client --lib -- --ignored real_camera_publishes_frames
```

## Deliberate limitations

- QMP display capture is a polling `screendump` path: every frame costs a QMP
  round trip plus a PPM write/read, and it captures QEMU's default console only.
  D-Bus capture has a real provider and VM-profile resolver, but the real-QEMU
  test is ignored (`OZMA_DBUS_TEST_QMP`) and has not run here. VNC capture is
  implemented only as an ffmpeg transition path: unauthenticated loopback VNC,
  every frame scaled to the configured size, no VNC audio/input, and no live
  VNC/ffmpeg run in CI.
- The uinput sink is unit-tested but its real `/dev/uinput` test is ignored; the
  host user is not in the `input` group. QMP sinks are tested against a fake
  server, not a real QEMU. QMP has no horizontal wheel, touch, or pen event, and
  those inputs are rejected rather than faked.
- `PowerAction::Stop` over QMP calls QEMU `stop` (pause), not destroy; a
  force-off falls back to ACPI powerdown. The libvirt backend uses `virsh`, not
  the libvirt API.
- Audio target selection builds `<sink>.monitor` and named-source targets, and
  the `AudioRouter` can create/remove a named null sink, create/reuse a named
  `module-remap-source` over an existing source/monitor, move sink-inputs and
  source-outputs, apply sink/source volume and mute, and play a reference track
  through `pactl`/`pw-play`/`paplay` when `--audio-router pipewire|pulseaudio`
  is set. `/audio/apply` accepts a named `source` (source-only profiles need no
  sink). It does not implement DSP/room correction, per-VM source/mic
  provisioning, VBAN/UAC2 mic transport, or a live audio-server validation;
  default tests use a fake router. Capturing a mic/source uses the existing
  PipeWire `StreamTarget::Object` path, so the source must already exist in the
  graph.
- HLS is a local rawvideo→ffmpeg pipeline and does not delete old segments.
  WebRTC is helper-first only: it supervises the external GStreamer/Python
  worker, has no native stack or audio, and the current worker does not
  acknowledge bitrate changes. The helper/controller path has now been
  live-validated end to end, including browser video/audio and local STUN/TURN.
  `POST /codec` restarts a running HLS pipeline and reports `applied: true` only
  after a real probe/segment; with HLS off it stores `pending_restart`. `/audio/*`
  calls a real router when configured. Native WebRTC, helper→browser trickle,
  tiled DMABUF import, IME, and real 10-bit HDR capture remain future work.
- `ozma-softnode` supervises `ozma-node --profile vm` subprocesses and allocates
  ports, but it does not create QMP/display sockets, edit libvirt XML, provision
  evdev/PulseAudio devices, or aggregate status/metrics yet.
- Video uses VAAPI when its real probe passes and OpenH264 otherwise.
  NVENC/QSV/V4L2M2M are not implemented; the selection policy refuses to
  pretend a software result is hardware.
- VAAPI forced keyframes restart the FFmpeg sidecar; periodic GOP works
  without a restart.
- QUIC carries control/input/video/audio over a real connection. A second
  WebTransport (HTTP/3) listener carries the same framing for browsers; it is
  covered by a native `wtransport` proof client and by a real headless Chromium
  run and by the wasm viewer itself: headless Chromium connected through
  WebTransport and rendered live 1920x1080 H.264 frames on a canvas; Firefox
  159 rendered live 320x240 frames and both decoded a paced Opus stream. Wrong
  certificate hashes are rejected. Client camera/microphone uplink is being
  added and verified in Chromium/Firefox with fake devices: the node decoded
  camera H.264 and microphone Opus, returned a valid PPM frame, and the
  analyser reported non-silent audio. The native client can publish its own
  camera and microphone with `--camera`/`--mic`. A/V drift is measured but not
  corrected; Firefox loses whole access units when a camera fragment is
  dropped; USB UVC/UAC2 injection, HEVC/AV1/AAC, and Safari remain open.
- Native microphone capture requires a session created with `audio.mic = true`;
  `ozma-play` cannot add the channel to an existing offer.
- PipeWire video capture is opt-in through `CaptureRegistry::system_with_pipewire()`;
  `system()` stays V4L2-only. Portal ScreenCast selection is an adapter point,
  not an implemented consent flow.
- The node RTSP listener broadcasts one default capture/encode pipeline to all
  RTSP viewers and seeds new viewers with the latest keyframe.
- The virtual-display API is exercised through the fake provider. The EVDI
  provider has not been validated on a real Xorg/modesetting session.
- The HTTP API supports an optional static bearer token (`--api-token` /
  `OZMA_API_TOKEN`). Controller-issued short-lived HTTP credentials and
  passkey pairing are still future work.
- The native client library, headless probe, and optional `ozma-play` window
  are done. The window is basic and feature-gated; full desktop UX remains an
  external client concern.
- Audio is PipeWire-native on Linux with an ALSA fallback; fixed 48 kHz stereo
  S16, no A/V sync, jitter buffer, or resampling yet.
- The real-camera test used the USB webcam on this workstation; hardware
  encoder paths, 4K, HDR, and long-run thermal behavior are not validated.
- The HID gadget is unavailable on this host, so input was validated through
  the recording sink rather than a real USB target. When `/dev/hidg0` and
  `/dev/hidg1` cannot be opened, the node uses the fake sink, reports
  `sink_kind: "fake-recording"` on `/api/v1/connection`, and does **not**
  claim to inject input.
- The controller-compat UDP HID listener, `/api/v1/connection`, HLS
  `/stream/*`, `/input/*`, `/power/*`, `/codec`, `/audio/*`, and helper-first
  `/webrtc/*` are implemented. Codec overrides are stored with
  `pending_restart`; audio routing calls a real router only when
  `--audio-router` is configured and otherwise answers typed 501s.
- `ozma-node --profile vm` wires QMP/D-Bus/VNC capture, input, power, and
  optional audio routing when the flags are present; `--profile desktop` still
  records provider selections and does not start uinput/PipeWire providers
  automatically.
- `ozma-softnode` is discovery/status/agent-provisioning only. It no longer
  spawns a nonexistent child binary; auto-management fails fast and points at
  `ozma-node --profile vm`.
- `ozma-node` still carries unreferenced legacy capture/HLS/task modules from
  the earlier sketch (`capture.rs`, `serve.rs`, `hotplug.rs`, and most of
  `src/tasks/*`); they are not part of the build and remain Phase 2 wiring.
- `v4l` pulls `v4l2-sys-mit`, which needs libclang at build time.
