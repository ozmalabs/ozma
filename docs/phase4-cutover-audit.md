# Phase 4 cutover audit

## Current assessment and release plan (2026-12-06)

**Keep Rust as the default node runtime. Qualify an overlap release next.
Retiring `softnode/`, `node/`, and `agent/` remains NO-GO.** The reviewed
`origin/main` was `788128ea3` (SDK `c9d29a20b`). The default demo, node
installer and systemd units use Rust. The controller still runs Python through
the node compatibility API. `ozma-controller-service` is a Connect sidecar that
calls that controller. The optional GStreamer WebRTC worker now lives under
`scripts/webrtc/`; the opt-in Rust helper has direct A/V evidence, with packaged
browser/relay and remote-audio coverage still to qualify if offered.

- **Current evidence:** [Rust CI](https://github.com/ozmalabs/ozma/actions/runs/47607134313)
  passed the workspace build, all-target check and tests; advisory fmt and
  strict Clippy failed. [Python CI](https://github.com/ozmalabs/ozma/actions/runs/47607134349)
  passed the controller and optional legacy jobs. The node build, aarch64
  Debian package build, Docker build, platform build/check jobs and controller
  OpenAPI workflow passed. These runs do not qualify a live install or rollback.
  Local shell syntax and installer build dry-run passed. The rootless system
  installer verifier reported 82 passes and one failure because `apparmor_parser`
  could not open its system cache; the same profile parsed with `-Q -K`.
- **Historical evidence:** §17.7 records the clean-host/container, default demo
  and packaged libvirt supervisor runs on `6b881a1`. Demo tests were 70/5;
  waiver W1 applies to the five controller-only assertions on that baseline.
  `98b50759c` reverted a later unsupported approval. The rollback tag named in
  §17.7 was absent from both local refs and `origin` when checked, and GitHub
  listed no published overlap release. The release and rollback gate is open.
- **Remaining dependencies:** the explicit legacy demo path, old dev launchers
  (`dev/scripts/build-node-image.sh`, `dev/windows-vm/provision.sh`), Gate 2's
  legacy fallback, `.github/workflows/ci.yml`, `ozmalib.yml` and `build.yml`,
  and test imports in `tests/conftest.py`, `tests/multiseat/` and Proxmox
  fixtures still refer to the legacy trees. Recent Rust conformance tests add
  coverage but leave these consumers in place. In particular, the new
  Ambilight letterbox test in `ozma-node/tests/hardware_parity_conformance.rs`
  samples via its own fixture helper, so it cannot catch regressions in the
  production sampler.

| Order | Work | Exit evidence |
|---|---|---|
| 1 | Pin a clean release candidate and agree on supported profiles and optional capabilities. Start with Linux VM/libvirt, hardware and desktop; explicitly decide Proxmox/GPU capture, Windows/macOS, Hyper-V, Connect remote access, multiseat and optional USB/audio/media scope. Classify each legacy consumer as keep and qualify, handle with a typed unsupported response, or retire with a documented product decision. | One matrix with an owner, consumer, support decision and required fixture for each open row. The candidate records the node, SDK and matching controller revisions. |
| 2 | Run the test and install gates from §9 on that candidate, using release artifacts on disposable hosts: clean-host host/container, staged and privileged install, packaged libvirt supervisor, default Rust demo, and legacy demo/rollback. Retest the five W1 assertions; resolve any failures or obtain a candidate-specific release decision. | Logs, artifact hashes, environment details and a successful restore of the legacy runtime and configuration. Validate the published rollback path: `install.sh --legacy-python` currently fetches an AppImage through `releases/latest`, so it needs a tested, pinned artifact or an explicit alternative. |
| 3 | In parallel with qualification, replace default-path legacy references and map legacy tests to supported behavior. Preserve controller and cross-language tests; cover node behavior through the Rust provider or its controller-facing contract, with real devices for the supported hardware profiles. | Required profiles have live records: VM registration, HLS, input and restart/cleanup; hardware HID and capture plus advertised USB/audio; desktop capture, input and audio on each supported backend, including held-input release. Supported cross-host/browser paths have their own end-to-end evidence. |
| 4 | Ship one signed overlap release with both operational paths, then assess each tree independently under §9. Start with `softnode/` if the packaged VM path qualifies first; assess `node/` and `agent/` as their hardware and desktop gates close. | A published overlap release, verified pinned rollback, signed-off parity rows, and a clean build, controller suite and demo with the candidate tree absent. Remove the tree only after those checks. |

Keep a whole-stack Python-free install in Phase 5. Once the overlap is
qualified, choose whether Rust takes ownership of registry/activation/session
routing incrementally or the native session plane becomes authoritative. Begin
with contract tests against the existing Python controller before replacing a
controller responsibility.

### Candidate qualification follow-up

Used a detached checkout of `788128ea3` with SDK `c9d29a20b`.
Local evidence is under `/tmp/opencode/ozma-phase4-788128ea3/`.

- **Host and staged install:** the bounded clean-host harness passed 23/23
  after two verifier fixes: skip AppArmor's system cache when parsing syntax
  and avoid the `grep -q` pipeline's possible SIGPIPE under `pipefail`.
  It includes 1,308 passing node library tests (17 ignored) and 164 passing
  supervisor/meeting tests. A staged user install from the candidate's debug
  binaries succeeded; native WebRTC was excluded and no unit was enabled.
- **Container:** the initial rootless full run built the node binaries and
  passed the health smoke, but the workspace build stopped on missing D-Bus
  headers. With `dbus-1` added, the workspace built and the node library
  suite reached 1,307 passes, 17 ignored and one failure: the native WebRTC
  fixture's subprocess did not answer within its 150 ms test timeout. The
  fixture now allows five seconds; production timeouts and the explicit
  timeout test are unchanged. The full rootless container rerun passed: 21
  harness checks passed, one skipped (no `systemd-analyze` in the image);
  workspace tests and doctests totaled 4,624 passed, 0 failed, 93 ignored.
- **Demo:** with isolated QEMU, network, controller state, and PipeWire, the
  default Rust and Python fallback both passed the core switching/audio
  suite. The original extended test had the same three failures in both modes
  (Rust 66 passed, Python 68 passed, 3 skipped each). Those assertions expected
  cloud metering; the OSS controller explicitly allows known features locally.
  The demo checks now assert that contract and require HTTP 404 for an unknown
  feature. The default Rust demo rerun passed both suites (extended: 69 passed,
  0 failed, 3 skipped) and cleaned up both nodes, the controller and both VMs.
  A second Python run launched the installed `ozma-softnode` wheel in the
  isolated demo and passed both suites (extended: 71 passed, 0 failed,
  3 skipped), with no demo processes or QMP sockets left afterward.
- **Rollback packages:** baseline Python wheels failed to build or start.
  Fixed the package README declarations, missing softnode runtime modules
  and dependencies, and the `ozmalib` wheel's Cargo manifest path. The three
  resulting wheels installed together in a clean CPython 3.13 Linux x86-64
  environment; `pip check` and the installed `ozma-softnode`, `ozma-virtual-node`,
  and `ozma-agent` help commands passed. This supplies local VM rollback
  artifacts. Publishing them with their shared dependency and qualifying the
  desktop rollback installer and configuration restore remain open.
- **Privileged install and packaged libvirt:** a disposable Ubuntu 24.04
  x86-64 VM installed the candidate's stripped development binaries byte for
  byte and ran the system installer twice. The verifier passed 83/83 after
  giving `systemd-analyze --user` a private runtime directory for headless
  root invocations. The actual installed `ozma-virtual-node.service` ran as
  `ozma-node`, discovered a system libvirt Alpine guest, started its Rust child,
  reported running power, served a QMP JPEG snapshot and HLS playlist, and
  stopped with no child or listening ports left. For QMP capture, the unit's
  `PrivateTmp=yes` required a shared `TMPDIR`; the fixture used a restricted
  group-owned directory and scoped AppArmor rules for the socket and frame
  paths. See [systemd setup](../scripts/systemd/README.md#least-privilege).
  This qualifies the Linux VM installation with those settings. It used
  local development binaries, without signed release artifacts. Evidence is
  under `/applications/data/projects/ozma-phase4-machine-788128ea3/`.
- **Offline VM rollback:** on the same disposable host, installed the
  hash-verified CPython 3.12 wheels and dependencies with `pip --no-index`.
  After the Rust supervisor stopped, restarted the same libvirt domain and
  launched the installed Python softnode on the same QMP path and node ports.
  Health and JPEG capture passed, and shutdown freed both ports. This covers
  the local Linux VM rollback; published signed release artifacts remain a
  separate gate.
- **Linux desktop rollback:** used the same verified CPython 3.12 x86-64
  wheel bundle on the disposable host. On Xvfb, stopped the Rust desktop
  node, started the installed Python agent on the same ports, and decoded
  a non-blank 1920×1080 JPEG from both. Also exercised `ozma-agent install`
  and `uninstall`: the actual systemd user unit served health and a live X11
  snapshot, then released the port. The [rollback runbook](phase4-install-cutover.md#31-runtime-rollback-without-reverting-the-commit)
  now uses offline wheels. The AppImage installer, physical desktop input
  and audio, and non-Linux desktop platforms are outside this result.
- **Controller restore:** on the same host, created a scenario and a
  persisted per-node token through the live controller API. Stopped the
  controller, archived its operator environment, scenarios and token store,
  then started it with those files displaced. The scenario returned 404 and
  the re-registered node had no configured token. After checksum verification
  and restore, the token store retained mode `0600`, and the API returned the
  same scenario and token metadata after re-registration. This is a bounded
  configuration and state rehearsal; it does not qualify every controller
  state store or rollback across different controller versions.
- **Release workflow:** the Linux x86-64 CPython 3.12 rollback bundle is
  now a required input to the release job. Its build packs the three local
  wheels and their dependencies, checks the extracted archive, and installs
  its agent and softnode wheels in separate fresh offline venvs because they
  share top-level module names. Release-tag runs also require the successful
  bundle build before pushing the controller image. The archive is covered by the
  release's attested checksum manifest. The workflow build step passed locally,
  including `pip check`, the native `ozmalib` import, and all three entry
  points. The release checksum step also included the archive in a local
  fixture. No signed overlap release has been published or rehearsed yet.

### Retirement order

Start with `softnode/`. The demo and recorder now accept
`OZMA_PYTHON_SOFTNODE_BIN` for the installed rollback wheel, with an in-tree
fallback during overlap. The Proxmox plugin copies both Python node trees and imports softnode WebRTC
code. The Windows VM harness uses Python FAT and USB code as well as the
launcher, and the RISC-V attach/detach harness assumes a Python QMP owner.
Resolve those consumers, move any retained worker tests to the canonical
`scripts/webrtc/` path, and update the `ozmalib` CI shim checks per retired
tree. Add a supervisor-driven live test for controller registration, guest
input, and child restart/reconnect; the current packaged run covers power,
capture, HLS and shutdown. Decide support for Proxmox/GPU capture, Hyper-V,
remote Connect and optional VM USB/audio before qualifying those paths.

For `node/`, migrate the hardware image and RISC-V guest boot paths, and
keep the endpoint-level hardware tests to qualify the Rust runtime on the
supported boards. For `agent/`, resolve legacy guest-agent installation in
the Rust supervisor and Proxmox plugin, then qualify the supported desktop
and seat backends. Assess each tree independently against §9.

## Historical audit (2026-11-25 onward)

Status: **Phase 4 is not complete and node-tree deletion is not ready.** This
audit found real cutover assets and a green bounded Rust suite on a clean
commit, but it also found product gaps that would break the packaged
supervisor path, WebRTC, seat registration, and several controller features if
`softnode/`, `node/`, and `agent/` were deleted today.

> **Refresh (2026-11-25):** a post-P0 evidence run at `437468a` is in §16. It
> revises the matrix, blockers, deletion status, and go/no-go. Deletion is
> still **NO-GO**; the one-release overlap is **GO conditional**.
>
> **Refresh 2 (2026-11-25):** a second evidence run at `28ffd69` is in §17,
> after privileged install, container gate, systemd/udev runtime, real
> `dummy_hcd` USB, live mesh, real Xorg seats, DRM leases, and VNC/OCR evidence.
> Deletion remains **NO-GO**; the overlap remains **GO conditional**.
>
> **Refresh 3 (2026-12-03):** VBAN microphone ingress is implemented and
> `mic_vban_port` is emitted only for a started opt-in listener. A disposable
> direct-QEMU Alpine guest captured non-silent VBAN input from the exact Pulse
> monitor source; §19 records the method and limits. Statements below that say mic ingress is
> unsupported are historical snapshots from the dated audit sections, not the
> current status.

- Audit date: 2026-11-25 (Australia/Sydney)
- Audit baseline: `4b3b875c861a33ddacf7f641248ec99198dd6f47`
  (`feat(node): add Rust software source inventory`)
- Existing preview tag: annotated `rust-cutover-preview-4db92e1`, dereferences
  to `4db92e1a410947d5d19315e5497c6e82b4e4277b`
  (`feat(phase3): codec fan-out, seat resource execution, writable NBD`)
- Working tree: **not clean and not frozen.** `controller/api.py`, routing
  docs, `ozma-multiseat`, `ozma-node`, and `ozma-usb` were modified by parallel
  workstreams during the audit, and a new commit (`4b3b875`) landed after the
  audit began. All test evidence below is from a clean,
  detached worktree at `4b3b875`, not from the moving checkout.
- Method: read-only audit. No Python file was deleted, no product code was
  changed, and no commit or tag was created. The only writes are this document
  and the status/parity links listed at the end.

## 1. Verdict

What is genuinely ready:

- `ozma-node` has hardware/vm/desktop profiles, QMP/D-Bus/VNC/Looking Glass
  capture, QMP/uinput input, HLS, snapshots, power, audio routing, USB gadget
  and NBD, multi-console HLS, display selection, controller compatibility
  routes, and software inventory.
- `ozma-softnode` (`ozma-virtual-node`) has libvirt/Proxmox/QMP discovery,
  port allocation, restart/backoff, opt-in libvirt/QMP/display/evdev/audio
  provisioning, and in-guest agent provisioning.
- `ozma-multiseat` has a real planner, xrandr/xinput/evdev routing, resource
  ownership, and a subprocess seat supervisor.
- Rust-first systemd units, `scripts/install-rust.sh`,
  `scripts/install-system.sh`, and the clean-host harness are implemented and
  the bounded harness passes on `4b3b875`.
- `demo/run_demo.sh --rust` is a working, live-validated demo path at
  `d2b83e9` (see [`phase4-live-demo-report.md`](phase4-live-demo-report.md)),
  but it is **opt-in**; Python remains the default.

What blocks Phase 4:

1. The current checkout is moving and was dirty; no commit is frozen for a
   cutover decision.
2. The packaged supervisor path now forwards supported HLS, display, guest-IP,
   WebRTC, VNC, USB, and multiseat options to the selected child. Remaining
   supervisor gaps are live packaged-host validation and provider-specific
   capture behavior.
3. WebRTC still requires the Python helper
   `softnode/gst_webrtc_worker.py`, and the demo does not pass
   `--webrtc-helper`.
4. The top-level `install.sh` defaults to the Rust controller plus
   `ozma-node --profile desktop`; the deprecated `ozma-agent`/Python path is an
   explicit one-release rollback.
5. At the original audit snapshot, the Rust node registered configured
   `seat_id`, VNC authority, camera stream, Frigate, and Sunshine metadata;
   `mic_vban_port` was unsupported then. The later opt-in mic ingress is now
   implemented; see §19.
6. The controller still proxies Python-only node/agent surfaces, but the Rust
   implementation now covers bounded RPA, backup, UI-window, serial, audio
   graph/sweep, and display MJPEG subsets with typed unsupported responses for
   capabilities that remain outside the cutover.
7. The Python trees are still referenced by the default demo, `demo/record.py`,
   CI/build/release, the Dockerfile, dev scripts, and 24 Python test files.
8. `ozma-multiseat` and `ozma-meeting-detect` are packaged by
   `scripts/install-rust.sh` when built. Multiseat is wired to the node's
   explicit `seat_id` and read-only persisted seat report; node-owned seat
   start/stop and physical compositor handoff remain out of scope.

**No Gate 4 completion is claimed.**

## 2. Evidence run for this audit

Clean, detached worktree at `4b3b875`; no local modifications:

```bash
git worktree add --detach /tmp/opencode/ozma-head-4db92e1 4b3b875
cd /tmp/opencode/ozma-head-4db92e1
OZMA_CLEAN_HOST_TARGET=/home/matt/ozma/ozma-audit-target \
    scripts/clean-host/run.sh --host
CARGO_TARGET_DIR=/home/matt/ozma/ozma-audit-target \
    cargo test -p ozma-node --test parity
CARGO_TARGET_DIR=/home/matt/ozma/ozma-audit-target \
    cargo test -p ozma-multiseat
CARGO_TARGET_DIR=/home/matt/ozma/ozma-audit-target \
    cargo test -p ozma-usb
```

| Check | Result | Evidence |
|---|---|---|
| `scripts/clean-host/run.sh --host` | **PASS** | 20 passed, 0 failed, 0 skipped; `ozma-node --lib` 390 passed / 3 ignored; `ozma-softnode` 111 passed; desktop `/health` smoke; installer dry-run; 6/6 system+user units |
| `cargo test -p ozma-node --test parity` | **PASS** | 22 passed, 0 failed |
| `cargo test -p ozma-multiseat` | **PASS** | all test binaries green (23 + 16 + 12 + 9 + 8 + 6 + 3 + 2; 6 ignored; 0 failed) |
| `cargo test -p ozma-usb` | **PASS** | all test binaries green (13 + 12 + 10 + 9 + 9 + 8 + 7 + 6 + 6 + 5 + 5 + 5 + 4 + 3 + 2; 6 ignored; 0 failed) |
| Dirty-checkout `cargo check -p ozma-node` | **Transient FAIL then PASS** | Briefly failed `E0432: unresolved import crate::uac2_bridge` while parallel work had `ozma-usb/src/uac2.rs` modified before the untracked `ozma-usb/src/uac2_bridge.rs` appeared. It passed after the file appeared. This is why the audit uses the clean worktree. |
| Live `demo/run_demo.sh --rust` | **NOT RERUN** | Existing evidence is at `d2b83e9`; HEAD is 5 commits and ~34.5k inserted lines later. Re-run on the cutover commit before deletion. |
| Privileged fresh-host install | **NOT RUN** | No sudo/global install, per task constraints. Rootless surface was verified by the harness. |

Environment note: the first clean-worktree run wrote its target to `/tmp`
(tmpfs, 16 GB) and failed at link time with `No space left on device` /
`ld terminated with signal 7 [Bus error]`. The rerun with
`OZMA_CLEAN_HOST_TARGET` on `/home` passed. This was an environmental failure,
not a product failure.

## 3. Cutover matrix

Status vocabulary: **Done** = implemented and asserted by a checked-in test
that passed; **Partial** = implemented but missing a required consumer,
provider, live validation, or packaging step; **Gap** = no Rust path.

### 3.1 `softnode/` (~13.3k Python lines)

| Python subsystem | Rust destination | Status | Evidence / remaining gap |
|---|---|---|---|
| `soft_node.py` — per-VM node: mDNS/direct registration, UDP HID, QMP/D-Bus/VNC capture, HLS, WebRTC, power, audio, snapshots, USB, codec | `ozma-node --profile vm` + `controller_compat` | **Partial** | Live `--rust` demo at `d2b83e9` passed mDNS discovery, health, node detail, HLS, snapshots, QMP input, paste, switching (24 PASS), and shutdown (`docs/phase4-live-demo-report.md`). The opt-in VBAN mic ingress and `mic_vban_port` are implemented; host monitor loopback and direct-QEMU non-silent guest capture are validated, while libvirt XML injection/supervisor capture lifecycle remain unproven (see §19). New Linux VM opt-in `--capture-provider virtual` manages a single local VNC→ffmpeg→v4l2loopback source and reports `capture_device` only from its successful actual path; controller use requires the same `/dev` namespace. No live device run here due existing nodes and missing `v4l2loopback-ctl`. Outbound VBAN and full demo WebRTC wiring remain open; `/display/ws` and `/input/ws` are implemented behind the node bearer guard; configured VNC authority/serving and the Python WebRTC helper are available as explicit opt-ins with separate live-validation limits. |
| `virtual_node.py` — multi-VM supervisor, Proxmox/libvirt/QMP discovery, provisioning, agent install, GPU passthrough, ports | `ozma-softnode` / `ozma-virtual-node` | **Partial** | Discovery (`src/discovery/{libvirt,proxmox,qmp_scan}.rs`), port allocation, restart/backoff, `--provision` QMP/display/evdev/audio, guest-agent provisioning, and opt-in child argv forwarding are implemented and tested. `build_child_argv` forwards HLS/codec, display/guest-IP, WebRTC, VNC, USB, Looking Glass, audio, libvirt power/domain, and registration metadata, with `--help` probing and typed unsupported-option warnings. Remaining gaps are live packaged-systemd validation, RTSP/WebTransport host service/firewall setup, and GPU-specific capture validation. |
| `desktop_node.py` — desktop soft node: HID, audio, screen capture, mDNS | `ozma-node --profile desktop` | **Partial** | PipeWire/X11/portal capture, uinput-first input, audio capture/router, `/status`, `/snapshot`, `/display/info`, `/display/mjpeg`, `/health`, `/api/v1/connection`, metrics are implemented and tested. Gaps: Windows/macOS capture/input and live host validation; audio graph/sweep require a configured router and return typed 503s when unavailable. |
| `qmp_client.py`, `hid_to_qmp.py` | `ozma-qmp`, `ozma-input` | **Done** | Unit/fake-QMP and Gate 2 live evidence; HID→qcode state machines, shared QMP client, `screendump`, input events. |
| `evdev_input.py`, `evdev_create.py`, `evdev_service.py` | `ozma-input` `UinputSink` + `ozma-softnode --provision-evdev` | **Partial** | 70 `ozma-input` tests, 1 ignored real-device test; provisioning creates uinput devices and marker/symlink paths. Real `/dev/uinput`/udev validation is opt-in. |
| `qemu_display.py`, `dbus_display.py` | `ozma-capture` QMP/D-Bus providers | **Done** | Unit/fake plus live two-head QEMU D-Bus evidence in the parity/status docs; shared QMP client prevents a second control connection. |
| `virtual_capture.py`, `looking_glass.py` | `ozma-capture` v4l2loopback/KVMFR | **Partial** | VirtualCapture lifecycle and KVMFR parser/provider are tested with fake runners/fixtures. The VM profile now has explicit Linux `--capture-provider virtual`: startup owns one VNC/ffmpeg/loopback lifecycle before discovery, registry readers reuse it, shutdown cleans it after consumers, and registration uses only the actual returned `/dev/videoN`. This controller field is a path on the controller host, so it works only with a shared device namespace. No live startup was attempted here because existing device nodes were present and `v4l2loopback-ctl` was absent. |
| `screen_capture.py` | `ozma-capture` desktop provider | **Done** | PipeWire, X11 (`ffmpeg x11grab`), and portal selection with typed failures; X11 live smoke recorded in status docs. |
| `libvirt_power.py` | `ozma-power` | **Done (unit/fake)** | `QmpPower`, `LibvirtPower`, `virsh` argv/status/fallbacks, typed errors. No live libvirt run in this audit. |
| `gst_webrtc*.py`, `webrtc_*.py` | `controller_compat` WebRTC helper | **Partial** | `WebRtcHelper` supervises an external worker; offer/answer/ICE/trickle/bitrate and Opus audio were live-validated. **The worker is still `softnode/gst_webrtc_worker.py`.** The demo does not pass `--webrtc-helper`, so demo nodes return typed 503. Native WebRTC is absent. |
| `connect_client.py`, `mesh_interface.py` | `ozma-mesh` / node mesh | **Gap** | `ozma-mesh` is a library with keys/tunnel/WireGuard helpers, but no node process wires it. There is no TAP `ozma0`, Connect registration, or remote-access path in `ozma-node`/`ozma-softnode`. |
| `prometheus_metrics.py` | `ozma-node` metrics | **Partial** | `/agent/metrics` exposes flat CPU/RAM/disk/net/uptime; GPU, temperature, fan, and power-draw are explicitly unavailable. |
| `virtual_usb.py`, `usb_mass_storage.py`, `virtual_media.py` | `ozma-usb` + node `/usb`, `/usb/media/*`, `/usb/nbd*` | **Partial** | ConfigFS model/controller, HID/mass-storage/UAC2/FunctionFS models, FAT32/ISO synthesis, read-only/writable NBD, overlay, and USB/IP argv exist and `cargo test -p ozma-usb` is green. Missing: dummy_hcd virtual USB passthrough, a wired FunctionFS mass-storage daemon, live FAT32 synthesis/sync into the SCSI path, node-side USB/IP attach, and the UAC2→ALSA bridge. |
| `hyperv_node.py` | none | **Gap** | No Hyper-V backend in Rust. |
| `wallpaper.py` | `ozma-node` desktop compatibility + controller `/api/v1/nodes/{id}/wallpaper` | **Partial** | Linux X11 (`feh`/`xwallpaper`) and Wayland (`swaybg`) providers are implemented with bounded local-path validation and scoped controller read/write proxies. Windows/macOS providers, remote image transfer, and live host validation remain open. |
| `meeting_detect.py` | `ozma-meeting-detect` (`ozma-softnode`) | **Partial** | Optional binary is installed by `install-rust.sh` when built/present; the supervisor can spawn or attach to it, and the controller exposes its status report. It remains on-demand with no system unit by design because it needs the owning user session's calendar and PipeWire access. |
| `install/install.sh`, udev, AppArmor, libvirt snippet | `scripts/install-system.sh` + `scripts/system/*` | **Done (scripted)** | Renders user/groups, udev, AppArmor drop-in, tmpfiles/modules-load, copy-only `cgroup_device_acl`, and units; rootless verification passes. Privileged host run remains operator work. |

### 3.2 `node/` (~6.1k Python lines)

| Python subsystem | Rust destination | Status | Evidence / remaining gap |
|---|---|---|---|
| `node.py` — hardware node: registration, UDP HID, HID gadget, V4L2, HLS, USB, power, RPA, health/usb API | `ozma-node --profile hardware` | **Partial** | Core HID/capture/HLS/USB/health/connection routes are in `ozma-node`; `/usb` is implemented. Node-scoped controller proxies now cover the implemented RPA subset (including element click and `set_boot_usb`) and serial state/buffer/text/send aliases. Remaining gaps include Python-only RPA operations, `/video` parity details, serial setup, and sensor/RGB/PD endpoints. See §18 and [`phase4-controller-surfaces.md`](phase4-controller-surfaces.md). |
| `capture.py`, `video_stream.py` | `ozma-capture`, `ozma-node/src/hls.rs` | **Done/Partial** | V4L2 + HLS pipeline with hardware/software encoder probing and `/stream/*`; live hardware capture not rerun in this audit. |
| `usb_hid.py` | `ozma-usb` HID function + `ozma-hid` | **Done (model/opt-in)** | HID gadget creation/bind is opt-in (`--usb-gadget --usb-udc`); no real UDC in CI. |
| `usb_audio.py` | `ozma-usb` UAC2 + `ozma-audio` | **Partial** | UAC2 descriptors/ConfigFS attributes are modeled; no ALSA/isochronous audio bridge. |
| `usb_storage.py` | `ozma-usb` mass storage + NBD | **Partial** | Node mass-storage LUN and NBD export are wired; no directory→FAT32 synthesis/sync in the node, no live gadget validation. |
| `usb_emulation.py` | none | **Gap** | Descriptor cloning/passthrough/emulation modes are not ported. |
| `usb_pd.py` | `ozma-node` read-only Type-C sysfs adapter | **Partial** | Opt-in `/pd/state` reads only the explicitly selected Linux `portN` `power_role`/`data_role` attributes and partner presence. Negotiated/measured electrical values, PDO writes, controller I²C probing, role swaps, and USB-PD emulation remain unsupported. |
| `power.py` | `ozma-power` + generic Device IR | **Partial** | QMP/libvirt remain the VM backends. Hardware GPIO power/reset now runs through an operator-bound control-only Device IR artifact and exact `--gpio-allow` lines; external Device IR control artifacts can also bind generic SPI buses through exact `--device-ir-spi-map ID:/dev/spidevX.Y` mappings plus `--spi-allow`, with mode/speed retained in the artifact ([`device-ir-spi-control-acceptance.md`](device-ir-spi-control-acceptance.md)). Pause/resume remain unsupported and no live GPIO/SPI hardware validation is claimed. |
| Generic Device IR control route | `DeviceIrControlService` + `DeviceIrRuntime` | **Partial** | Named external artifact controls run behind the node bearer guard. I²C/SPI mappings are explicit; UART uses `--device-ir-uart-map ID` to attach the existing configured service with exact line settings, and ADC controls now use repeatable `--device-ir-iio-map ID:DEVICE:CHANNEL` entries matched exactly to artifact ADC IDs and `--iio-allow` pairs before any sysfs read. Fake UART and fake-sysfs route tests cover bounded frame operations and raw ADC values. Physical UART/ADC validation remains open ([`device-ir-uart-control-acceptance.md`](device-ir-uart-control-acceptance.md), [`device-ir-iio-control-acceptance.md`](device-ir-iio-control-acceptance.md)). |
| `rpa.py` | `ozma-node` RPA routes + controller proxies | **Partial** | Rust/controller proxies cover the implemented subset, including `click_element`; bitmap BIOS OCR, boot-order automation, and unrestricted script behavior remain unsupported. Focused proxy evidence is recorded in §18; this does not establish live firmware parity. |
| `current_sensor.py`, `expansion_sensors.py` | `ozma-node` opt-in INA219 and generic Device IR sensor providers | **Partial** | Rust provides bounded opt-in INA219 current/history plus explicitly configured SHT31, BME280, INA226, SCD40, LIS3DH, and ADXL345 artifacts through the shared Device IR runtime at `/sensors` and `/sensors/history`; SCD40, LIS3DH, and ADXL345 fill declared address-map entries that had no Python sampling path. Artifact-first embedded catalog IDs and external Device IR files now share generic allowlisted I²C (including optional exact address override), explicit single-ROM 1-Wire temperature, raw IIO, and operator-configured UART bindings; deprecated model aliases translate INA226/SCD40 startup behavior into declared controls; the declarative PMSA003 artifact exercises UART frame resynchronization, additive checksum validation, and field extraction without device-specific Rust ([`device-ir-onewire-acceptance.md`](device-ir-onewire-acceptance.md), [`device-ir-adc-acceptance.md`](device-ir-adc-acceptance.md), [`device-ir-uart-acceptance.md`](device-ir-uart-acceptance.md), [`device-ir-pmsa003-acceptance.md`](device-ir-pmsa003-acceptance.md)). Other 1-Wire protocols remain unsupported. See [`device-ir-artifact-selection-acceptance.md`](device-ir-artifact-selection-acceptance.md). No scanning, calibration inference, or live hardware validation is claimed. |
| `rgb_leds.py` | `ozma-node` opt-in RGB provider | **Partial** | Rust supports bounded solid/off and breathe/chase/wave output through the declarative WS2812B-Mini-V6 Device IR profile and shared allowlisted SPI runtime, with `--rgb-led-count`, `/rgb/state`, `/rgb/set`, and `/rgb/off`. Other WS2812 revisions and SK6812 are not claimed; live LED hardware validation remains outstanding. See [`device-ir-ws2812-acceptance.md`](device-ir-ws2812-acceptance.md). |
| `serial_capture.py` | `ozma-node` serial provider + controller aliases | **Partial** | Explicit-device serial status/state, bounded reads/writes/SSE, buffer/text/send aliases, break/dial/control, and sanitized rotated logs are implemented. Runtime setup/reconfiguration and remaining Python-only behavior are not claimed. See §18 and [`phase4-serial-report.md`](phase4-serial-report.md). |
| `phone_endpoint.py` | none | **Gap** | No phone/USB-C dock endpoint. |
| `self_management.py` | none | **Gap** | No OTA/self-management parity. |
| `hw_detect.py` | partial platform detection | **Partial** | Rust detects profile capabilities and host info, but not the full hardware-board matrix. |
| `connect_client.py` | none | **Gap** | Same Connect/mesh gap as softnode. |
| `prometheus_metrics.py` | `ozma-node` metrics | **Partial** | Same flat metrics limitations. |
| `node/usb_hid_rs/`, `node/usb_hid_udp/` standalone crates | — | **Decision** | Not workspace members; superseded by `ozma-hid`/`ozma-usb` if still needed. Delete or archive with `node/`. |

### 3.3 `agent/` (~24.5k Python lines, including ~13.0k `agent/multiseat`)

| Python subsystem | Rust destination | Status | Evidence / remaining gap |
|---|---|---|---|
| `ozma_desktop_agent.py`, `softnode/desktop_node.py` — desktop agent: HID, audio, screen capture, clipboard, geometry, wallpaper, metrics, room correction | `ozma-node --profile desktop` | **Partial** | Core capture/input/audio, display geometry, wallpaper provider, and opt-in owner-scoped latest-text clipboard sync are implemented. A live three-node Linux X11/Xvfb session verified bidirectional sync between two same-owner nodes and isolation of a different-owner node ([`phase4-clipboard-sync-report.md`](phase4-clipboard-sync-report.md)). Full `ozma-clipboard` image/history integration, room-correction sweep, backup/storage, and Wayland/Windows/macOS sync parity remain. |
| `ozma_agent.py` — host-side clipboard/geometry/resolution agent | `ozma-clipboard` exists, not wired | **Gap/Partial** | Controller remote clipboard reads use the desktop node API with an agent/OCR fallback, and Rust desktop nodes now accept bounded write-through requests; full bidirectional `ozma-clipboard` ring sync remains unwired. |
| `screen_capture.py` | `ozma-capture` desktop | **Done** | Same as softnode desktop capture. |
| `hardware_info.py` (+ `hardware_info.rs` prototype) | `ozma-hardware` + `ozma-node` hardware routes | **Partial** | Rust now exposes cached `/hardware`, `/hardware/summary`, and `/hardware/sensors` (with controller read proxies), collecting a bounded baseline of CPU, memory, GPU, storage SMART/NVMe, motherboard, fans, voltages, battery, PCIe, and network data. It is not full `hardware_info.py` parity: per-core/RAPL/SPD/XMP/report-format depth and live cross-platform validation remain incomplete. |
| `storage_manager.py`, `storage_admin.py`, `backup.py` | none | **Gap** | No `/backup/*` or storage admin surface. Controller backup proxies (`controller/api.py:10621-10693`) would fail. |
| `app_monitor.py` | none | **Gap** | No app monitoring. |
| `chassis_db.py`, `chassis_models/` | none | **Gap** | No chassis database. |
| `tray.py` | none | **Gap** | No tray UI. |
| `ui_hints.py` | `ozma-node` `/ui/hints` and `/ui/windows` | **Partial** | Scene-backed hints and measured Window/Dialog projection are available. Opt-in native accessibility capture has Linux AT-SPI2, Windows UI Automation, and macOS AX implementations; Windows/macOS live hosts and privacy-permission behavior remain unvalidated, and full OS-wide enumeration/process metadata are not provided. See §18. |
| `connect_client.py` | none | **Gap** | Connect/mesh still Python-only. |
| `service.py`, `cli.py`, installers, `agent/install.sh`, `agent/installer/*` | `scripts/install-rust.sh`, `scripts/install-system.sh`, units | **Partial** | Rust install assets exist, but tray/Windows/macOS/packaging parity and update hooks are absent. The top-level `install.sh` defaults to `ozma-node --profile desktop`; the deprecated `ozma-agent` path remains an explicit rollback. |
| `multiseat/*` | `ozma-multiseat` + `ozma-node` | **Partial** | Planner, xrandr/xinput/evdev routing, ownership, per-seat `ozma-node` argv, explicit `seat_id` registration, persisted read-only node report, and a real supervisor with restart/backoff are implemented and tested. Node-owned seat lifecycle, Windows backends, and physical display/audio handoff remain open. |
| `agent/*.rs` prototypes (`hardware_info.rs`, `hid_injector.rs`, `pipewire_audio.rs`, `display_geometry.rs`) | — | **Decision** | Not workspace members; delete or replace with maintained crate code. |

### 3.4 Controller-only and shared features

| Feature | Where it lives | Rust node status | Cutover impact |
|---|---|---|---|
| RDP | `controller/stream_router.py` (`xfreerdp`/`x11grab`) | N/A (controller-side) | Not removed by the node cutover. It is not provided by the Python softnode either. A future Rust controller port must port it. |
| SPICE | `controller/stream_router.py` (`spicy`/`remote-viewer`) | N/A (controller-side) | Same as RDP. |
| VNC | QEMU VNC is the Python softnode capture source and is registered as `vnc_host`/`vnc_port`; controller reads it directly for legacy VNC-only consumers | Rust can capture VNC with `--capture-provider vnc` and emits configured `vnc_host`/`vnc_port` registration fields | HLS/snapshot and scoped display MJPEG/OCR proxies work; legacy VNC consumers still need live multi-host validation and do not imply full Python parity. |
| HLS | Rust `ozma-node/src/hls.rs`, `multi_hls.rs`; controller `stream_hls_proxy` | Done | The controller proxy uses the registered node host/API port and forwards the node bearer header (`ee72a06`); path traversal is rejected. Focused tests pass; live multi-host deployment validation remains pending. |
| Controller node API authority | Done (common proxies) | Common controller node API URL construction now brackets registered IPv6 literals and fails closed for scoped IPv6, malformed hosts, and invalid ports. Typed/raw proxies, USB, audio, Bluetooth import, codec, serial SSE, stream offer/candidate, snapshots, and remote screenshots use the registered host. The separate KVM input helper remains explicitly local-only for same-host softnodes. Focused mocked tests assert IPv6 URL/header construction and invalid-authority rejection. |
| WebRTC | Rust `controller_compat` + external helper | Partial | Helper is Python; demo not wired; audio path partial. |
| Audio | `ozma-audio`, `AudioRouter`, `/audio/*` | Partial | Router-backed `/audio/nodes` and `/audio/sweep` plus room EQ and desktop sink provisioning are implemented; unconfigured routers return typed 503s. Separate opt-in VBAN receive and mic ingress paths feed explicit playback/input sinks; registration exposes `audio_vban_port` and `mic_vban_port` only for successfully started listeners. Host monitor and direct-QEMU guest capture are live-tested; libvirt XML injection/supervisor lifecycle, outbound VBAN, and UAC2/ALSA bridge parity remain open. See [`phase4-vban-report.md`](phase4-vban-report.md) and [`phase4-vban-mic-ingress-report.md`](phase4-vban-mic-ingress-report.md). |
| USB | `ozma-usb`, node `/usb`/NBD | Partial | Model/ConfigFS/NBD good; virtual USB/PD/emulation/FunctionFS media daemon gaps. |
| Mesh/Connect | Python `softnode/connect_client.py`, `mesh_interface.py`, `agent/connect_client.py`; `ozma-mesh` library | Gap | No wired Rust path. Product decision required. |
| Multiseat | Python `agent/multiseat/*`; `ozma-multiseat` | Partial | Controller groups explicit Rust `seat_id` values when configured and retains the name fallback; live display/audio ownership and Windows backends remain open. |
| Camera node fields | Controller `NodeInfo.camera_streams`, `frigate_*`; Python node roles | Partial | Rust emits explicitly configured `camera_streams`, `frigate_host`/`frigate_port`, and `sunshine_port` through `--camera-streams`, `--frigate-*`, and `--sunshine-port`; unset fields remain omitted. No camera/Frigate backend is created by these metadata-only options. |

## 4. Python-only features still required by the controller/demo

These are the concrete consumers that would break or silently degrade when the
Python trees are deleted. Each needs one of: a Rust implementation, a typed
501/404 stub the controller handles, or an explicit product decision to drop
it.

| Consumer | Controller path | Python provider | Current Rust behavior |
|---|---|---|---|
| RPA | `GET/POST /api/v1/nodes/{id}/rpa/*` (`controller/api.py`) | `node/rpa.py`, `node/node.py:437-445` | Node-backed screen/OCR and bounded input/script routes are implemented and exposed through scoped controller proxies; unsupported capabilities remain typed 501s |
| Backup fleet | `/api/v1/backup/nodes/{id}/...` proxies (`controller/api.py:10621-10693`) | `agent/ozma_desktop_agent.py:1167-1183`, `agent/backup.py` | 404 |
| UI windows | `/ui/windows` (`agent/ozma_desktop_agent.py:996`) | Python agent | Rust active-scene window projection is implemented; controller proxy is read-scoped |
| Audio graph/sweep | `GET /audio/nodes`, `POST /audio/sweep` (`controller/api.py`) | `softnode/desktop_node.py`, `softnode/soft_node.py` | Rust router-backed graph enumeration and generated sweep are implemented; unconfigured routers return typed 503s |
| Serial panel | `/serial/*` | `node/serial_capture.py` | Rust provides an opt-in bounded serial provider: status/state, buffered read/text, SSE stream, text/hex write, legacy send, and optional DTR/RTS control, break, and dial routes, with scoped node-controller proxies. Nodes without `--serial-device` return typed `serial.not-configured`; `/serial/setup` remains the only typed 501, and live hardware/driver validation plus runtime reconfiguration remain open. |
| RGB/current/sensors | `/rgb/*`, `/current`, `/sensors/*` | `node/rgb_leds.py`, `node/current_sensor.py`, `node/expansion_sensors.py` | RGB solid/off and breathe/chase/wave effects, opt-in INA219 current/history routes, artifact-first embedded/external Device IR sensor selection across generic I²C/UART/IIO/1-Wire bindings (with legacy SHT31/BME280/INA226/SCD40/LIS3DH/ADXL345 aliases), and explicit raw IIO ADC sampling are implemented with typed unavailable responses when unconfigured; the controller provides scoped read-through for sensor/current routes plus a write-scoped `/rgb/off` proxy; other expansion sensor families and live hardware validation remain open. |
| VNC screen read/OCR | `controller/api.py:3097-3158`, `agent_engine.py:382-408`, `testbench.py:364-366` | QEMU VNC via `vnc_host`/`vnc_port` | No VNC registration; snapshots work instead |
| USB virtual media/passthrough | `/api/v1/nodes/{id}/usb` proxy | `softnode/virtual_usb.py`, `virtual_media.py` | `/usb` + NBD implemented; no dummy_hcd/passthrough/PD |
| Mesh/Connect | controller mesh/Connect APIs | `softnode/connect_client.py`, `mesh_interface.py` | Rust mesh service exposes authenticated status, peers, events, key rotation, and node-scoped controller proxies; TUN/routing/cloud relay parity remains open |
| Seat identity | `controller/seats.py` grouping | `seat_id` in direct registration | Rust emits explicit `seat_id` when `OZMA_SEAT_ID` is configured; controller grouping retains the name fallback |
| Meeting detection | controller meeting report | `softnode/meeting_detect.py` | `ozma-meeting-detect` exists but is not installed/integrated |
| Wallpaper | desktop commands | `ozma-node` desktop compatibility + controller proxy | Linux X11/Wayland provider and node-scoped controller proxy are implemented; Windows/macOS parity, image transfer, and live validation remain open. |
| Hyper-V | VM discovery/supervision | `softnode/hyperv_node.py` | None |

## 5. Runtime references to Python binaries and trees

Exact references found in shipped/runtime/CI paths (excluding docs and
`__pycache__`):

| File | Reference | Impact |
|---|---|---|
| `demo/run_demo.sh:34` | `DEMO_BACKEND="${OZMA_DEMO_BACKEND:-python}"` | Python is still the default demo backend. |
| `demo/run_demo.sh:123` | `"$PYTHON" "$REPO_ROOT/softnode/soft_node.py" ...` | Default demo starts Python softnodes. |
| `demo/run_demo.sh:254` | `"$PYTHON" "$REPO_ROOT/controller/main.py" --virtual-only` | Demo always needs Python for the controller (allowed by the DoD, but not by a literal “no Python” Gate 4). |
| `demo/run_demo.sh:175,180` | `tests/test_e2e_switching.py`, `tests/test_e2e_features.py` under `$PYTHON` | `demo/run_demo.sh test` depends on Python. |
| `demo/record.py:84` | starts `softnode/soft_node.py` | Demo recorder has no Rust backend switch. |
| `install.sh:23,226-227` | `uv pip install ozma-softnode`, `ozma-softnode --name ...` | Controller installer tells users to install the Python softnode. |
| `install.sh:169-173,184-207` | downloads and enables `ozma-agent` AppImage | Installs the deprecated Rust agent skeleton, not `ozma-node --profile desktop`. |
| `docker-compose.yml:10-11` | `uv pip install ozma-softnode` | Container quick-start still points at Python. |
| `Dockerfile:40` | `COPY softnode/ /opt/ozma/softnode/` | Controller image ships the Python softnode tree even though no controller code imports it. |
| `.github/workflows/ci.yml:47` | `ruff check controller/ node/ softnode/ agent/` | CI lint still covers the Python node trees. |
| `.github/workflows/ci.yml:100` | `python -m py_compile controller/*.py node/*.py softnode/*.py` | CI compile check still covers them. |
| `.github/workflows/build.yml:14` | wheels matrix `[controller, softnode, agent]` | Release builds Python wheels for all three. |
| `.github/workflows/build.yml:59-90` | `pyinstaller ... ozma-agent` | Builds Python agent installers for macOS/Windows. |
| `.github/workflows/release.yml:48` | `cargo build --release --bin ozma-agent` | Releases the deprecated Rust `ozma-agent` crate. |
| `scripts/gate2/qemu-preflight.sh:23,330` | default helper script `softnode/gst_webrtc_worker.py` | Gate 2 WebRTC preflight breaks if `softnode/` is deleted. |
| `scripts/gate2/run-gate2.sh:116` | default `OZMA_WEBRTC_HELPER=python3` | Gate 2 helper remains Python. |
| `dev/riscv-node/connect-to-vms.sh:92,198-199` | `pgrep -f soft_node.py`, pauses it for QMP hotplug | Dev workflow depends on Python softnode. |
| `dev/windows-vm/provision.sh:343` | starts `softnode/soft_node.py` | Dev Windows provisioning depends on it. |
| `dev/scripts/build-controller-usb.sh:310-311`, `build-installer-usb.sh:526-527` | `uv pip install ozma-softnode` | Installer media instructs Python softnode install. |
| `softnode/install/install.sh` | udev/AppArmor/libvirt installer | Superseded by `scripts/install-system.sh`, but still present and referenced from docs/READMEs. |
| `agent/install.sh`, `agent/installer/build.sh` | `uv pip install ozma-agent`, PyInstaller | Python agent install/build path. |
| `tests/conftest.py:16` | adds `softnode`, `node`, `agent` to `sys.path` | Test suite imports the Python trees. |
| 24 files under `tests/` | import/start Python softnode/node/agent or multiseat | Must be ported or deleted with the trees. |

Systemd units and the Rust installers are **clean**:

- `scripts/systemd/ozma-node@.service` `ExecStart=@BIN_DIR@/ozma-node --profile %i ...`
- `scripts/systemd/ozma-node-vm@.service` `ExecStart=@BIN_DIR@/ozma-node --profile vm --name %i ...`
- `scripts/systemd/ozma-virtual-node.service` `ExecStart=@BIN_DIR@/ozma-virtual-node --node-bin @BIN_DIR@/ozma-node ...`
- `scripts/install-system.sh` and `scripts/system/*` contain no Python/softnode
  execution; `scripts/verify-system-install.sh:133` actively fails if they do.
- `scripts/install-rust.sh` installs only `ozma-node` and `ozma-virtual-node`
  (`:137-157`), and the three units (`:210`). It does **not** install
  `ozma-multiseat` or `ozma-meeting-detect`.

## 6. Rust CLI / registration gaps the controller expects

| Expected field/route | Controller evidence | Rust evidence | Effect |
|---|---|---|---|
| `seat_id` | `controller/api.py:244`, `controller/state.py:87`, `controller/api.py:1074` | `ozma-node` emits `seat_id` when `OZMA_SEAT_ID` is configured; multiseat also supplies that environment value | Explicit seat grouping works when configured; the name convention remains the fallback. |
| `vnc_host`, `vnc_port` | `controller/discovery.py:125-127`, `controller/api.py:223-224`, `controller/state.py:44-45` | Configured VNC authority is emitted by `build_txt`; absent values remain explicitly unsupported | Rust nodes can be discovered for VNC-backed consumers when configured; live multi-host validation remains open. |
| `audio_vban_port`, `mic_vban_port` | `controller/discovery.py:138-141`, `controller/api.py:231-232` | Separate `audio_vban_port` and `mic_vban_port` are included only when their opted-in listener has started successfully | Controller playback and microphone routes are distinct. The mic listener targets the per-VM input sink under an exact IPv4 source allowlist. Host and direct-QEMU guest capture are proven; the libvirt XML path remains unvalidated. See §19. |
| `camera_streams`, `frigate_host`, `frigate_port`, `sunshine_port` | `controller/discovery.py:144-158`, `controller/api.py:236-239` | Emitted only when explicitly configured (`--camera-streams`, `--frigate-*`, `--sunshine-port`); camera JSON is validated and bounded for mDNS | Metadata discovery works when configured; no camera/Frigate/Sunshine backend is created by these options. |
| `vm_ip` (mDNS) vs `vm_guest_ip` (direct) | `controller/discovery.py:147` reads `vm_ip`; `DirectRegisterRequest` uses `vm_guest_ip` (`controller/api.py:240`) | `build_txt` emits both aliases when the VM guest IP is configured | mDNS and direct registration retain the same guest address. |
| `--hls` in supervisor children | Demo launcher passes `--hls` (`demo/run_demo.sh:119`) | Supervisor emits the opt-in HLS flags and per-VM directory | Packaged children can run HLS; live systemd validation remains open. |
| `--display-output` in supervisor children | Controller display picker expects `display_outputs`; demo direct node can pass it | Supervisor forwards display-output and guest-IP mappings | Multi-console support is available when configured; live packaged validation remains open. |
| WebRTC helper path | Controller `/webrtc/offer` proxy | Helper is installed from `scripts/webrtc/`; native Rust helper is also available as an opt-in backend | Helper-first WebRTC works when configured; native audio/remote parity and a complete default-demo matrix remain partial. |
| `/api/v1/rpa/*` | `controller/api.py:4069-4123` | No route | 404 for hardware-node RPA. |
| `/backup/*`, `/ui/windows` | `controller/api.py:10621-10693`; agent routes | No route | 404; backup/UI features lost. |
| `/audio/nodes`, `/audio/sweep` | `controller/api.py` | Router-backed graph and sweep routes; typed 503 when unconfigured | Feature is available with an audio router; no-router hosts remain explicit partials. |
| `/serial/*`, `/rgb/*`, `/current` | controller legacy panels | Bounded Rust providers plus node-scoped controller proxies | Implemented subsets include current/history reads and RGB state/set/off with scope enforcement; unconfigured or unsupported node effects retain typed unavailable/501 responses. |
| `/display/mjpeg` | controller soft-node stream path | Rust display MJPEG route and scoped node proxy | Rust nodes can serve bounded MJPEG; live cross-host validation remains open. |
| Multiseat / meeting binaries | controller/operator expectations | `install-rust.sh` packages both binaries and the multiseat unit when built | Privileged host installation and node-owned seat lifecycle remain operator/integration work. |

## 7. Safe cutover mechanics validation

### 7.1 Demo

`demo/run_demo.sh --rust` covers the **required VM demo** as last live-tested
at `d2b83e9`:

- starts two `ozma-node --profile vm` processes with QMP capture/input, HLS,
  PipeWire monitor audio when `pactl` exists, and the Python controller;
- mDNS discovery without `--register-url`, health, node list/detail, dashboard
  cards, local and controller-proxied HLS, snapshots, QMP input, paste,
  switching E2E (24 PASS), and graceful SIGTERM all passed.

It does **not** cover:

- WebRTC (no `--webrtc-helper`; typed 503; helper proven separately),
- USB gadget/media,
- multi-console/`--display-output`,
- seat_id/multiseat,
- a Rust controller,
- `demo/record.py` (still hard-coded to Python softnodes).

Also, Python remains the default (`DEMO_BACKEND:-python`), so “switch `demo/`
to Rust binaries” is only half done: the Rust path exists, the default does
not use it.

### 7.2 Installers

| Asset | Covers | Does not cover |
|---|---|---|
| `scripts/install-rust.sh` | `ozma-node`, `ozma-virtual-node`, user/system units, env examples, dry-run, prefix/system modes | controller, `ozma-multiseat`, `ozma-meeting-detect`, Python-free whole-stack install |
| `scripts/install-system.sh` | user/group, dirs, udev, AppArmor, libvirt snippet, tmpfiles/modules-load, units; `--dry-run`, `--root`, profiles, `--no-user` | privileged run, `qemu.conf` merge, real UDC/ConfigFS, actual service start |
| `scripts/verify-system-install.sh` | 77 checks host / 75 container, idempotence, modes, profile groups | real host install, AppArmor syntax when parser absent |
| `scripts/systemd/verify-units.sh` | 3 system + 3 user units | multiseat/meeting units (none exist) |
| `install.sh` (top level) | Python controller venv, `ozma-agent` AppImage, user service | `ozma-node`, `ozma-node --profile desktop`, Rust node install |

### 7.3 Systemd

The three checked-in units are Rust-only and pass `systemd-analyze verify`.
The packaged supervisor unit starts `ozma-virtual-node`, whose child argv gap
(section 6) means a systemd deployment is not demo-equivalent yet.

### 7.4 Tests

On clean `4b3b875`:

- clean-host `--host`: 20/20; `ozma-node --lib` 390 passed / 3 ignored;
  `ozma-softnode` 111 passed; synthetic desktop `/health` pass.
- parity: 22 passed.
- multiseat: all green.
- USB: all green.
- controller pytest and full `cargo test --workspace` were not rerun in this
  audit; the last recorded controller pytest was 2496 passed / 7 skipped /
  1 xfailed at `d2b83e9` (`phase4-live-demo-report.md`). Re-run both on the
  cutover commit.

## 8. Blockers

### P0 — must be fixed before any default switch or deletion

1. **Freeze the tree.** The audit baseline moved during the audit
   (`4db92e1` → `4b3b875`) and the working tree was dirty. No cutover
   decision can be made against a moving tree.
2. **Supervisor argv parity.** Resolved in the current tree: the
   `ozma-softnode` supervisor forwards opt-in HLS, display-output/guest-IP,
   WebRTC, VNC, USB, and audio flags and probes unsupported child options.
   The remaining work is a live packaged-systemd validation run.
3. **WebRTC helper ownership.** The helper is installed from
   `scripts/webrtc/` and no longer depends on a softnode checkout. The
   remaining gap is that the default demo does not claim native Rust WebRTC
   or a full helper ownership cutover; this is tracked as an explicit partial
   capability.
4. **Real install path.** Resolved in `install.sh`: the default installs the
   Rust node profiles and `scripts/install-rust.sh`; `--legacy-python` is the
   explicit rollback path. A privileged fresh-host install remains unvalidated.
5. **Registration parity decisions (original audit snapshot).** `seat_id`,
   configured VNC authority, `vm_ip`/`vm_guest_ip`, and `audio_vban_port` for
   an active opted-in inbound listener were emitted when available. At that
   snapshot `mic_vban_port` was unsupported; it is implemented now as described
   in §19. Camera/Frigate and Sunshine metadata remain configuration-only.
6. **Controller-only proxies.** The implemented RPA subset and serial aliases
   now have node-scoped controller routes, and scene-backed `/ui/windows` is
   available. For every remaining Python-only consumer in §4, record a Rust
   implementation, a typed outcome the controller handles, or an explicit
   removal decision before deleting that Python tree. These completed subsets
   do not satisfy the common deletion gate in §9.
7. **Runtime references.** Remove/redirect the demo, CI, build, Dockerfile,
   dev-script, Gate 2, and test references in section 5.
8. **Install multiseat/meeting binaries** if multiseat and meeting detection
   are in scope; wire `seat_id` into registration.

### P1 — scope decisions required

- `node/` hardware features: USB PD/emulation, sensors, RGB, serial, phone,
  GPIO power, self-management.
- `agent/` desktop features: backup, storage, hardware info, app monitor,
  tray, clipboard, geometry/resolution, wallpaper, Windows/macOS.
- Mesh/Connect, Hyper-V, room correction, outbound VBAN transport, and UAC2
  audio bridge. Opt-in VBAN microphone ingress is implemented; live guest
  capture status is recorded in §19.
- `ozma-agent` Rust crate and `release.yml`/`install.sh` dependency.
- `softnode-qmp` standalone crate and `node/usb_hid_*` standalone crates.

### P2 — validation/environment

- Fresh-host **privileged** install and a Python-free node install on a real
  host.
- Full `cargo test --workspace` and controller `pytest tests/unit/controller`
  on the frozen cutover commit.
- Live `demo/run_demo.sh --rust` rerun on the frozen commit.
- Remote-node HLS proxy is implemented using the registered node host/API
  port and node bearer headers. Focused controller tests cover a non-loopback
  registered hostname, authorization forwarding, and traversal/unsupported
  filename rejection. Live multi-host deployment validation remains pending.

## 9. Deletion criteria

### Common gate (all trees)

Do not delete any tree until **all** are true on a frozen, tagged commit:

- [ ] `cargo test --workspace` passes, including `ozma-node`, `ozma-softnode`,
      `ozma-multiseat`, `ozma-usb`, and the parity suite.
- [ ] `pytest tests/unit/controller -q` passes.
- [ ] `scripts/clean-host/run.sh --host` passes (20/20 or better).
- [ ] `scripts/clean-host/run.sh --container --full` passes on the release
      image (or the failure is documented as environmental).
- [ ] `demo/run_demo.sh` **default** (no flag) uses Rust and passes the live
      demo; `--python` still works.
- [ ] `bash demo/run_demo.sh test` passes with the Rust backend.
- [ ] `scripts/install-rust.sh --dry-run` and a staged install pass; a
      privileged fresh-host install uses no Python node package.
- [ ] `scripts/verify-system-install.sh` and `scripts/systemd/verify-units.sh`
      pass.
- [ ] `git grep` shows no runtime/CI/build/Dockerfile/test reference to the
      deleted tree outside historical docs/changelogs.
- [ ] The one-release overlap has shipped and the rollback tag exists.
- [ ] The parity matrix has no `not-implemented`/`partial` row whose only
      provider is the tree being deleted, unless an explicit product decision
      records the drop.

### `softnode/`

- [ ] WebRTC helper relocated out of `softnode/`, and demo/Gate 2/docs updated;
      or native WebRTC replaces it.
- [ ] `ozma-virtual-node` child argv matches the demo (HLS, display outputs,
      guest IP, WebRTC, VNC/USB as scoped) and the systemd supervisor path is
      live-tested.
- [ ] `virtual_node.py` parity is closed for discovery (Proxmox/libvirt/QMP),
      provisioning (QMP/display/evdev/audio), agent install, GPU passthrough,
      and restart/status.
- [ ] Virtual USB/media/UAC2/FunctionFS/PD work is either ported to
      `ozma-usb` + node routes or explicitly dropped, with controller `/usb`
      behavior documented.
- [ ] Hyper-V, mesh/Connect, meeting detection, VNC registration, and
      v4l2loopback `capture_device` are ported, stubbed, or dropped.
- [x] Wallpaper has a bounded Linux X11/Wayland provider and scoped controller
      proxy; Windows/macOS parity and live validation remain open.
- [ ] `softnode/install/install.sh` is deleted or reduced to a pointer to
      `scripts/install-system.sh`; no docs tell operators to run it.
- [ ] `tests/unit/softnode/*`, `tests/test_virtual_node_agent.py`, the Proxmox
      tests that load Python softnode, and `tests/conftest.py:16` are ported or
      removed.
- [ ] CI `ruff`/`py_compile`, the `build.yml` `softnode` wheel, the Dockerfile
      `COPY softnode/`, `demo/record.py`, dev scripts, and Gate 2 defaults no
      longer reference `softnode/`.

### `node/`

- [ ] `ozma-node --profile hardware` covers `/health`, `/usb`,
      `/api/v1/connection`, `/metrics`, HID gadget, V4L2/HLS, audio, and power.
- [ ] RPA (`/api/v1/rpa/*`), `/video`, serial, RGB/current, PD, emulation,
      sensors, phone endpoint, and self-management are ported, typed-stubbed,
      or explicitly dropped; controller proxies (`controller/api.py:4069-4123`)
      and tests are updated.
- [ ] GPIO power/reset behavior is ported or declared out of scope.
- [ ] `node/usb_hid_rs`, `node/usb_hid_udp`, and `node/README.md` references are
      resolved.
- [ ] CI `ruff`/`py_compile` and tests that load `node/` are updated.

### `agent/`

- [ ] `ozma-node --profile desktop` closes items 1–3 and 9 of
      `ozma-agent/README.md` (portal fd/restore token, X11 live, desktop audio
      sink provisioning, `/status` keys) or the product decision records the
      drop.
- [ ] `/audio/nodes`, `/audio/sweep`, `/ui/windows`, `/backup/*`, clipboard,
      geometry/resolution, wallpaper, room correction, and Windows/macOS are
      ported, typed-stubbed, or dropped; controller proxies/tests updated.
- [x] `ozma-multiseat` registration and packaging are wired: the node emits
      explicit `seat_id`/read-only SeatStore status, and the systemd/install
      surface includes the multiseat binary and unit when built. Remaining
      work is node-owned seat lifecycle/physical handoff and porting or
      removing the Python `agent/multiseat` tests.
- [ ] `ozma-agent` Rust crate, `release.yml`, `install.sh`, `build.yml`
      PyInstaller jobs, and `agent/install.sh` are retired/replaced.
- [ ] `agent/*.rs` prototypes are deleted or moved into maintained crates.
- [ ] `tests/unit/agent/*`, `tests/multiseat/*`, and `tests/conftest.py:16`
      are ported or removed.

### `src/`

Already deleted at Phase 0; `src/` does not exist in `4b3b875`. The stale row
in `docs/rust-reconciliation-plan.md:26` is historical; no deletion action is
needed. Verify no new `src/` prototype appears.

## 10. Rollback tag strategy

Current state:

- `rust-cutover-preview-4db92e1` exists and is annotated. It dereferences to
  `4db92e1`; its message calls it a “Verified Rust preview” and a rollback
  target. It is **not** the required
  `rust-cutover-<version>-python-rollback` tag, and it is one commit behind the
  audit baseline (`4b3b875`).
- Python is still the default, so the last Python-default tree is the current
  line, not an older release.

Recommended tagging (do not move or reuse tags):

| Tag | Points at | When | Purpose |
|---|---|---|---|
| `rust-cutover-<version>-python-default` | last frozen commit where Python is the default and the full validation matrix is green | before changing the default | exact rollback target |
| `rust-cutover-<version>-rust-preview` | frozen commit where Rust is the default preview | after Stage B validation | preview/rollback for the Rust-default line |
| `rust-cutover-<version>` | release commit where Rust is the default and the overlap release ships | release | cutover record |
| `python-nodes-removed-<version>` | deletion commit | after overlap | audit trail for the irreversible step |

Annotated tag messages must include: commit SHA, date, validator, the exact
test/demo commands and results, and the rollback command. Do not embed a short
SHA in the tag name (the existing name embeds `4db92e1` and will drift as the
tree moves); put the SHA in the annotation.

Rollback procedure:

```bash
git checkout rust-cutover-<version>-python-default
# Python nodes:
bash demo/run_demo.sh --python
# or:
OZMA_DEMO_BACKEND=python bash demo/run_demo.sh
```

The Rust systemd units do not reference Python, so a rollback also requires
reinstalling the prior unit/binary package or checking out the tag’s install
assets; document that per release.

## 11. Staged cutover plan

### Stage 0 — freeze and baseline (no product change)

1. Stop parallel edits; choose one commit.
2. Run: `cargo test --workspace`; `scripts/clean-host/run.sh --host`;
   `scripts/clean-host/run.sh --container --full`;
   `pytest tests/unit/controller -q`; `bash demo/run_demo.sh --rust` and
   `bash demo/run_demo.sh --python`; `scripts/verify-system-install.sh`;
   `scripts/systemd/verify-units.sh`.
3. Create `rust-cutover-<version>-python-default` with the evidence.
4. Record the result in this document and `plan-execution-status.md`.

Exit: one frozen commit with a complete evidence bundle.

### Stage 1 — Python freeze (policy only)

1. Declare `softnode/`, `node/`, `agent/` security-fix-only in their READMEs
   and CI/review policy (no feature work).
2. Keep all runtime references working; no deletion.
3. Add a CI guard that fails if new Python feature files land outside the
   approved list (optional).

Exit: no new Python node features; the rollback line is stable.

### Stage 2 — default Rust demo (still no deletion)

1. Change `demo/run_demo.sh` default to `rust`; keep `--python` and
   `OZMA_DEMO_BACKEND=python`.
2. Update `demo/record.py` to honor the backend or start `ozma-node`.
3. Validate the already-implemented `ozma-virtual-node` child argv (§6) in a
   packaged systemd run, including HLS, display outputs/guest IP, and scoped
   WebRTC/USB.
4. Keep the relocated WebRTC helper and native-helper limitations explicit;
   complete a live audio/geometry matrix before claiming full parity.
5. Validate the Rust-default `install.sh` path on a privileged fresh host;
   `--legacy-python` remains the explicit rollback path.
6. Keep explicit `seat_id` registration as the preferred grouping path, with
   the name convention documented as fallback.

Validation:

```bash
bash demo/run_demo.sh                 # default must be Rust
bash demo/run_demo.sh --python        # rollback still works
bash demo/run_demo.sh test
pytest tests/unit/controller -q
scripts/clean-host/run.sh --host
scripts/install-rust.sh --dry-run --prefix /tmp/ozma-audit-dry
```

Exit: Rust is the default demo; Python remains a working fallback.

### Stage 3 — one-release overlap

1. Publish both node install paths for one release; release notes state the
   default and the rollback tag.
2. Run a privileged fresh-host install (node profiles + desktop) with no Python
   node package; keep the controller Python if that is the decision.
3. Run the full regression matrix on the release commit:
   `cargo test --workspace`, controller pytest, clean-host host+container,
   live demo, switching E2E, HLS/snapshot/input, WebRTC (if in scope),
   USB/media (if in scope), multiseat (if in scope).
4. Create `rust-cutover-<version>`.

Exit: one release shipped with Rust default and Python available.

### Stage 4 — deletion

1. Delete `softnode/`, `node/`, `agent/` (and any new `src/` prototype).
2. Remove the runtime/CI/build/Dockerfile/dev/test references in §5.
3. Port or delete the 24 Python tests and update `tests/conftest.py`.
4. Remove the `softnode`/`agent`/`node` wheel/installer jobs; retire
   `ozma-agent` and its release jobs, or re-point them to `ozma-node desktop`.
5. Update docs: `rust-reconciliation-plan.md` DoD, `parity-matrix.md`,
   `plan-execution-status.md`, `clean-host.md`, READMEs, and this audit.
6. Run the full matrix again; create `python-nodes-removed-<version>`.

Exit: no Python node/agent process, installer, service, CI job, or test remains;
rollback is the tagged release.

## 12. Controller cutover decision

**Recommendation: keep the Python controller for the node cutover (compat
bridge), do not port it in Phases 0–4.**

Rationale:

- The controller is now ~107.7k Python lines (`controller/*.py`), larger than
  the 82.7k estimate. Porting it would dwarf the node cutover and couple the
  deletion to a rewrite.
- The compat surface is real and live-tested: discovery/registration,
  `/health`, `/api/v1/connection`, `/input/*`, `/audio/*`, `/power/*`, `/codec`,
  HLS, snapshots, WebRTC proxy, USB, and display selection.
- The Definition of Done allows the Python controller to remain if it
  discovers/activates/inputs/streams Rust nodes through the compat adapter.
- The literal Gate 4 phrase “fresh-host install uses no Python” conflicts with
  this DoD. Split it: **Gate 4a** = Python-free node install; **Gate 4b** =
  whole-stack Python-free install, owned by Phase 5. Do not let 4b block the
  node deletion.

Conditions for the compat decision:

1. Every controller call to a Python-only surface is either implemented in
   Rust or a typed, documented 501/404 the controller handles.
2. `seat_id` and (if VNC features remain) `vnc_host`/`vnc_port` are registered,
   or the controller’s fallbacks are documented.
3. **Done (code + focused tests):** the controller HLS proxy uses the
   registered node address and API port, sends node authorization headers,
   validates playlist/segment paths, and keeps the existing response body and
   inferred content-type behavior. Live multi-host deployment validation is
   still pending.
4. Controller tests cover the compat routes on the frozen commit.
5. The controller is versioned/pinned with the node release; no silent drift.

Phase 5 decision gate (after Stage 3): either port the controller in slices
(registry/activation/streams → API → UI) or make the native session plane
authoritative and reduce the controller to discovery/authorization. Do not
start the port during the node overlap release.

## 13. Evidence required per stage

| Stage | Required evidence |
|---|---|
| 0 | Frozen commit; `cargo test --workspace`; controller pytest; clean-host host+container; live demo Rust+Python; system install verify; units; rollback tag annotation |
| 1 | README/policy diff; CI guard; no feature commits in Python trees |
| 2 | Default `demo/run_demo.sh` starts Rust; `--python` rollback; `demo test`; supervisor child argv test; WebRTC decision; install.sh diff; seat_id test |
| 3 | Overlap release notes; privileged fresh-host node install (no Python node package); full matrix; live demo; HLS/snapshot/input; WebRTC/USB/multiseat if in scope; `rust-cutover-<version>` tag |
| 4 | `git grep` clean; `cargo test --workspace`; controller pytest; clean-host; live demo; fresh install; `python-nodes-removed-<version>` tag; docs updated |

## 14. Cleanup and artifacts

Audit artifacts:

- Clean worktree: `/tmp/opencode/ozma-head-4db92e1` (removed after the audit).
- Build target for the clean run: `/home/matt/ozma/ozma-audit-target` (removed).
- Clean-host log: `/tmp/ozma-clean-host-1000/logs/host-run.log` (final
  `RESULT: PASS`).
- No Python file, product source, commit, or tag was created or modified by
  this audit. The only repository writes are this document and the status/parity
  links in §15.

## 15. Related documents updated by this audit

- [`plan-execution-status.md`](plan-execution-status.md) — Phase 4 audit row
  and blockers.
- [`parity-matrix.md`](parity-matrix.md) — Phase 4 cutover-audit section.
- [`rust-reconciliation-plan.md`](rust-reconciliation-plan.md) — status header
  points at this audit; Gate 4a/4b split noted.
- [`clean-host.md`](clean-host.md) — rollback/tag criteria point at the audit.
- [`README.md`](README.md) — index entry.
- Existing Phase 4 reports: [`phase4-clean-host-report.md`](phase4-clean-host-report.md),
  [`phase4-live-demo-report.md`](phase4-live-demo-report.md),
  [`phase4-system-install-report.md`](phase4-system-install-report.md).

## 16. Refresh (2026-11-25)

This section supersedes §2–§9 for the current cutover decision. The historical
sections above are kept as the record of the `4b3b875` audit.

- Refresh baseline: `437468ac342da1b5c2b99b349dde301e22f0ffe9`
  (`feat(phase4): seat node report, USB/IP URB relay, live VNC validation`),
  8 commits after `4b3b875`.
- Evidence was taken in a detached worktree at that commit,
  `/tmp/opencode/ozma-refresh-437468a`, verified clean before the run. The
  primary checkout was **not** used because it holds uncommitted AIDA64 work
  (`ozma-node/src/aida64.rs`, `ozma-hardware`, routing docs, `controller/
  mesh_network.json`, `nodes_meta.json`, and other modified files).
- Read-only with respect to product code: no Python or Rust source was changed,
  no commit or tag was created. This section and the two short pointers in §16.6
  are the only repository writes.

### 16.1 Evidence run

Exact commands (from the detached worktree unless noted):

```bash
git worktree add --detach /tmp/opencode/ozma-refresh-437468a 437468ac342da1b5c2b99b349dde301e22f0ffe9
cd /tmp/opencode/ozma-refresh-437468a
CARGO_TARGET_DIR=/home/matt/ozma/ozma-audit-refresh-target \
    cargo test --workspace --no-fail-fast
CARGO_TARGET_DIR=/home/matt/ozma/ozma-audit-refresh-target \
    cargo check --workspace --all-targets
OZMA_CLEAN_HOST_TARGET=/home/matt/ozma/ozma-audit-refresh-target \
    scripts/clean-host/run.sh --host
python -m pytest tests/unit/controller/test_seats.py \
    tests/unit/controller/test_mesh_connect_proxy.py \
    tests/unit/controller/test_discovery_fields.py \
    tests/unit/controller/test_node_api_token_direct.py \
    tests/unit/controller/test_node_api_token_proxy.py \
    tests/unit/controller/test_node_token_store.py \
    tests/unit/controller/test_dashboard_node_token_ui.py \
    tests/unit/controller/test_screen_reader.py -q
python -m pytest tests/unit/controller -q --continue-on-collection-errors
```

Controller pytest used a disposable venv with `--system-site-packages`; the
seven missing pure-Python/ABI3 packages (`pynacl`, `mido`, `toml`,
`strawberry-graphql`, `graphql-core`, `cross-web`, `python-multipart`) were
installed **offline from the local uv cache**. No network install, sudo, or
global package was used.

| Check | Result | Exact evidence |
|---|---|---|
| `cargo test --workspace --no-fail-fast` | **PASS** | **2442 passed, 0 failed, 42 ignored** across **192** test binaries (unit, integration, and doc-tests). `ozma-node` lib 469 passed / 3 ignored; `ozma-node` bin 18; parity 22; `ozma-softnode` 125 (also independently run by the harness). |
| `cargo check --workspace --all-targets` | **PASS** | exit 0, `Finished dev profile in 36.01s`; one pre-existing `unused_mut` warning in `ozma-node/src/controller_compat.rs:3511`. |
| `scripts/clean-host/run.sh --host` | **PASS** | `RESULT: PASS`; harness summary **20 passed, 0 failed, 0 skipped**; dependency report 17 passed / 0 failed / 2 skipped (`apparmor_parser`, `shellcheck` absent); `ozma-node --lib` **469 passed / 3 ignored**; `ozma-softnode` **125 passed**; 6/6 unit files + `systemd-analyze verify`; `install-rust.sh --dry-run` wrote nothing; system install surface rendered to a temp root; synthetic desktop `/health` `ok:true`. |
| Focused controller pytest (seats, mesh, discovery/VNC screen, node token) | **PASS** | **167 passed, 0 failed**, 1 deprecation warning, 84.90 s. |
| Full controller pytest `tests/unit/controller` | **PASS** | **2579 passed, 4 skipped, 1 xfailed, 0 failed**, 1 warning, 103.94 s. |
| `scripts/clean-host/run.sh --container --full` | **SKIP (environment)** | No cached `localhost/ozma-clean-host:1.95` image exists (`podman image exists` → 1). Building it needs a network `apt-get` for the Containerfile packages, which this task prohibits. The previous audit's cached image also predated `libxdo-dev`. Not a product failure, but **the container gate is unproven on this commit**. |
| Live `demo/run_demo.sh` (default Rust) | **NOT RERUN** | Last live evidence is `1cd866d` for the default demo and `a7586a3` for the WebRTC/VNC revalidation (`phase4-live-cutover-report.md`). `437468a` changed `controller/seats.py`/`api.py`, `ozma-node/src/seats.rs`, VNC liveness, and `ozma-usb` libraries; a frozen-HEAD live rerun is still required. |
| Privileged fresh-host install | **NOT RUN** | No sudo/global install, per constraints. Rootless scripted install surface is green. |
| Freeze hygiene (`--locked`) | **FAIL** | The committed `Cargo.lock` is stale: `cargo metadata --locked --offline` exits 101 and the first build rewrites the lock (`ozma-node` loses `futures-util`/`sysinfo`, `ozma-hardware` gains `sysinfo`, `axum` gains `futures-util`). Regenerate and commit the lock before tagging a frozen baseline. |

Environment note: the earlier audit's `/tmp` target exhaustion did not recur;
this run used `/home/matt/ozma/ozma-audit-refresh-target` (20 GB). A parallel
workstream was editing the primary checkout during the run (including a
`cargo test -p ozma-node --lib webrtc::tests` invocation and a `touch` of
`ozma-hardware/src/lib.rs`); it did not touch the detached worktree.

### 16.2 Revised Python → Rust matrix

Status vocabulary is unchanged: **Done** = checked-in test asserts it and passed
here; **Partial** = implemented but missing a consumer/provider/live/packaging
step; **Gap** = no Rust path.

#### `softnode/` — 12,432 Python lines in 30 files

| Python subsystem | Rust destination | Previous | Now | Still Python-only / remaining |
|---|---|---|---|---|
| `soft_node.py` — per-VM node | `ozma-node --profile vm` + `controller_compat` | Partial | **Partial (narrower)** | This Nov 25 snapshot added `seat_id`, `vm_ip`, configured `vnc_host`/`vnc_port`, supervised child `--hls`/display/guest-IP/USB/WebRTC/VNC argv, a real RFB server, and bearer-guarded `/display/ws`. Its statements that VBAN mic transport and the Rust v4l2loopback `capture_device` feed were absent are historical: mic status is in §19 and the new explicit virtual-capture opt-in is in §20. Outbound VBAN and no auth/TLS/Tight VNC remain open. |
| `virtual_node.py` — supervisor | `ozma-softnode` / `ozma-virtual-node` | Partial | **Partial** | `build_child_argv` includes repeatable per-VM `--virtual-capture-device VM=VIDEO_NUMBER` routing and target-node flag probing. Still: GPU passthrough is discovered but not turned into capture/agent argv; no `--libvirt-domain` power/PCI metadata; no live packaged systemd supervisor run; USB is single-VM. |
| `desktop_node.py` | `ozma-node --profile desktop` | Partial | **Partial** | Core capture/input/audio/routes plus router-backed `/audio/nodes`, `/audio/sweep`, and `/display/mjpeg` are implemented. Still: portal fd/restore-token persistence, Windows/macOS validation, and no-router/live-host coverage. |
| `gst_webrtc*.py`, `webrtc_*.py` | `controller_compat` WebRTC helper | Partial | **Partial (relocated)** | The canonical worker now lives at `scripts/webrtc/gst_webrtc_worker.py`; `softnode/gst_webrtc_worker.py` is a compatibility shim. Demo wires `--webrtc` with `--webrtc-fit-capture`; two live peers survived a 720x400→1280x800 modeset. Still Python (no native Rust WebRTC), helper can fit the transient boot head, audio unvalidated, geometry absent from `/api/v1/connection`. |
| `connect_client.py`, `mesh_interface.py` | `ozma-node --mesh` / `ozma-mesh` | Gap | **Partial** | Opt-in service with real userspace WireGuard backend, honest states, status/peers/events plus explicitly confirmed key rotation, and node-scoped controller proxies; the rotation proxy requires write scope and bounded grace. Still: no TUN interface, routes, nftables, forwarding, mDNS peer browsing, automatic handshake/promotion, or full Connect cloud/CA relay parity. |
| `virtual_usb.py`, `usb_mass_storage.py`, `virtual_media.py` | `ozma-usb` + node USB routes | Partial | **Partial (deeper)** | New: FunctionFS SCSI bulk loop with overlay-backed writable media and persistence; `/usb/media` start/stop/status + bounded `/usb/hotplug`; UAC2 ALSA/PipeWire bridge with `/usb` state; USB/IP DEVLIST/IMPORT control plane and SUBMIT/RET/UNLINK relay library. Still: no real UDC/kernel mount, no wired USB/IP data session, no `usbip-host`/`vhci_hcd` adapter, no dummy_hcd passthrough, no PD/emulation, no VBAN. |
| `evdev_input.py`, `evdev_create.py`, `evdev_service.py` | `ozma-input` + `--provision-evdev` | Partial | **Partial** | Unchanged; real `/dev/uinput`/udev validation remains opt-in. |
| `qmp_client.py`, `hid_to_qmp.py`, `qemu_display.py`, `dbus_display.py`, `screen_capture.py`, `libvirt_power.py` | `ozma-qmp`, `ozma-input`, `ozma-capture`, `ozma-power` | Done / Done (unit) | **Done** | No change; fake/real-provider split unchanged. |
| `virtual_capture.py`, `looking_glass.py` | `ozma-capture` | Partial | **Partial** | The earlier audit snapshot had no Rust v4l2loopback feed or node path registration. Section §20 now records the Linux VM opt-in implementation, exact successful-start path contract, local-controller device namespace condition, and remaining lack of a live run here. |
| VNC registration/serving | `ozma-node --vnc-server` | Gap/Partial | **Partial (server green)** | RFB 3.8 (3.3/3.7/3.8), Raw, loopback default, real geometry, key/pointer into the shared sink; live `asyncvnc`/TigerVNC. Optional security type 2 via `--vnc-password-file`; non-loopback binds require a password or `--vnc-allow-unauthenticated`. Registration liveness retracts a stopped listener. Transport is still plaintext (no TLS); password auth is not encryption. Raw only, one source, one shared input sink. |
| `meeting_detect.py` | `ozma-meeting-detect` | Partial | **Partial** | Optional binary is installed by `install-rust.sh` when built/present; the supervisor can spawn or attach to it, and the controller exposes its status report. It remains on-demand with no system unit by design because it needs the owning user session's calendar and PipeWire access. |
| `hyperv_node.py`, `wallpaper.py` | `ozma-node` desktop compatibility for wallpaper; no Hyper-V backend | Gap / Partial | **Partial (wallpaper)** | Wallpaper has Linux X11/Wayland providers plus a scoped node controller proxy. Hyper-V remains absent; Windows/macOS wallpaper parity and live validation remain open. |
| `prometheus_metrics.py` | `ozma-node` metrics | Partial | **Partial** | Flat CPU/RAM/disk/net/uptime only; GPU/temp/fan/power explicitly unavailable. |
| `install/install.sh`, udev/AppArmor/libvirt | `scripts/install-system.sh` + `scripts/system/*` | Done (scripted) | **Done (scripted)** | Still present at `softnode/install/install.sh` for the overlap; privileged run outstanding. |

#### `node/` — 6,082 Python lines in 20 files

| Python subsystem | Rust destination | Previous | Now | Still Python-only / remaining |
|---|---|---|---|---|
| `node.py` — hardware node | `ozma-node --profile hardware` | Partial | **Partial** | Core registration/HID/capture/HLS/USB/health/connection routes remain. Rust `/video` MJPEG/encoded streaming and node-scoped controller proxies are implemented; this does not match the legacy Python README's V4L2-info description. Typed `supported:false` 501s remain for unsupported RPA/serial/RGB/current sub-surfaces, while bounded RGB/current providers and their controller read/write subsets are advertised in `/api/v1/connection.controller_surfaces`. Sensor/PD/phone/self-management gaps remain. |
| `power.py` | `ozma-power` + generic Device IR | Partial | **Partial** | QMP/libvirt remain VM backends; GPIO relay power/reset/status are driven by an operator-bound IR artifact through the exact GPIO allowlist and `/power/*` adapter. Pause/resume are typed unsupported. Live GPIO validation remains open. |
| `usb_audio.py` | `ozma-usb` UAC2 + `ozma-audio` | Partial | **Partial (software bridge)** | Node bridge reports `configured/running/stopped` and requires observed PCM; ALSA/PipeWire adapters exist. Real UDC/host enumeration, isochronous stalls, hotplug, and non-S16 node selection unproven. |
| `usb_storage.py`, `usb_emulation.py`, `usb_pd.py` | `ozma-usb` + `ozma-node` Type-C sysfs status | Partial/Gap | **Partial/Gap** | SCSI/FunctionFS/overlay path implemented at library+route level; read-only `/pd/state` covers one explicitly selected Linux Type-C port. USB emulation, controller I²C operations, PDO/profile writes, negotiated/measured PD telemetry, role swaps, dummy_hcd, and the remaining USB/IP gates are absent. |
| `rpa.py`, `serial_capture.py`, `rgb_leds.py`, `current_sensor.py`, `expansion_sensors.py`, `phone_endpoint.py`, `self_management.py` | `ozma-node` bounded providers and typed routes | Gap | **Partial (Device IR sensor subset)** | RPA/serial/RGB/current retain their documented bounded/typed behavior; INA219 current/history, artifact-first embedded/external Device IR sensors over generic I²C/UART/IIO/1-Wire bindings, explicit raw IIO ADC sampling, and one UART Device IR sensor bound to the configured serial service are available without scanning or calibration inference, and the controller provides scoped read-through for sensor routes ([`device-ir-artifact-selection-acceptance.md`](device-ir-artifact-selection-acceptance.md)). Other sensor families, phone, and self-management remain unsupported. |
| `hw_detect.py` | partial platform detection | Partial | **Partial** | Profile/capability detection only; no full board matrix. |
| `prometheus_metrics.py`, `connect_client.py` | node metrics / mesh | Partial/Gap | **Partial** | Same flat metrics; mesh service now exists but no dataplane. |
| `node/usb_hid_rs/`, `node/usb_hid_udp/` standalone crates | — | Decision | **Decision outstanding** | Directories still present, outside the workspace; delete/archive with `node/`. |

#### `agent/` — 24,508 Python lines in 39 files (10,267 in `agent/multiseat`)

| Python subsystem | Rust destination | Previous | Now | Still Python-only / remaining |
|---|---|---|---|---|
| Desktop agent core (capture/input/audio/clipboard/geometry/metrics) | `ozma-node --profile desktop` | Partial | **Partial** | Capture/input/audio, display geometry, desktop wallpaper, and opt-in owner-scoped latest-text clipboard sync are implemented. Full `ozma-clipboard` image/history integration, room correction, backup/storage, app monitoring, chassis DB, tray, and Windows/macOS remain absent or partial. |
| `multiseat/*` | `ozma-multiseat` + `ozma-node` | Partial | **Partial (substantially narrowed)** | New: explicit `seat_id` registration (`OZMA_SEAT_ID`), read-only public `GET /api/v1/seats` from a persisted plan, per-seat Xvfb private display with real X11 handshake, and a privileged `ozma-seat-input` helper (`EVIOCGRAB` + uinput, rollback/SIGTERM cleanup) with supervisor integration. `install-rust.sh` packages the binary when built/present and includes its service/env assets. Still: no node-owned seat start/stop, no DRM leasing/compositor/physical handoff, node/compositor does not consume the per-seat uinput devices, no cgroups/namespaces, and `ozma-softnode` is not integrated; privileged host installation remains operator work. |
| `ozma_agent.py` (clipboard/geometry) | `ozma-clipboard` | Gap/Partial | **Partial** | The standalone crate still is not wired into `ozma-node`; desktop nodes now expose opt-in owner-scoped latest-text controller sync, while image/history sync and geometry parity remain open. Controller remote clipboard retains bounded read/write coverage for Rust desktop nodes. |
| `backup.py`, `storage_manager.py`, `storage_admin.py`, `hardware_info.py`, `app_monitor.py`, `chassis_db.py`, `tray.py` | mixed Rust routes/providers | Gap | **Partial** | Controller `/backup/*` proxy now receives a stable typed 501 and storage/backup providers remain absent. A partial Rust hardware-inventory baseline is available through `/hardware`, `/hardware/summary`, and `/hardware/sensors`, but full per-core/RAPL/SPD/XMP/report-format parity and chassis-model enrichment are not implemented; app monitoring, chassis DB, and tray remain absent. |
| `ui_hints.py` | `ozma-node /ui/hints` | Partial | **Partial** | Honest empty hint document; no window/control discovery. |
| `service.py`, `cli.py`, installers | `scripts/install-rust.sh`, units, `install.sh` | Partial | **Partial (default switched)** | `install.sh` defaults to Rust `ozma-node`/`ozma-virtual-node` with `--dry-run`; `--legacy-python` is labelled and prints the old `uv pip install ozma-softnode`. Privileged install and tray/Windows/macOS packaging remain. |
| `agent/*.rs` prototypes | — | Decision | **Decision outstanding** | `hardware_info.rs`, `hid_injector.rs`, `pipewire_audio.rs`, `display_geometry.rs` still present outside the workspace. |

### 16.3 Remaining blockers

**P0 — blocks deletion, and blocks an unconditional overlap release**

1. **Freeze is not lock-clean.** `Cargo.lock` at `437468a` is stale; `cargo
   metadata --locked --offline` fails and cargo rewrites the lock on first
   build. Regenerate and commit it, then tag the frozen baseline.
2. **Container gate unproven.** `scripts/clean-host/run.sh --container --full`
   has no offline-cached image on this host. Either rebuild it in a network-
   allowed window or record the container gate as an explicit, time-bounded
   exception before an overlap release claims the full harness.
3. **Privileged fresh-host install not run.** `scripts/install-rust.sh` +
   `scripts/install-system.sh` are only validated by dry-run/`--root`. Gate 4a
   requires a real node install with no Python node package.
4. **No live demo or `demo test` at the frozen HEAD.** Last live evidence is
   `1cd866d`/`a7586a3`; `demo test` last ended 73 passed / 3 failed on
   controller-only Connect assertions. Full unit pytest is now green
   (2579 passed), but the demo harness itself was not rerun here.
5. **Several controller surfaces remain partial.** Unsupported RPA, backup,
   serial, and UI-window sub-surfaces still return honest typed 501s, while
   bounded Rust providers now cover real RPA/serial subsets, RGB effects,
   INA219 current/history, explicit-address SHT31 sensors, and a partial
   hardware-inventory baseline (with scoped controller read-through where
   implemented). Meeting detection, Hyper-V, VBAN, v4l2loopback capture,
   GPIO power, USB PD/emulation, and agent storage/backup remain open.
6. **Runtime/CI references to the Python trees remain.** `ruff`/`py_compile`
   still cover `softnode/`, `node/`, `agent/`; `build.yml` still builds
   `softnode`/`agent` wheels and PyInstaller agents; `release.yml` still builds
   `ozma-agent`; dev scripts (`dev/riscv-node`, `dev/windows-vm`,
   `dev/scripts/*usb*.sh`) still start or instruct `softnode/`; Python tests
   still import the trees.
7. **Packaging assets are resolved; host and integration work remains.**
   `install-rust.sh` packages `ozma-multiseat` and `ozma-meeting-detect` when
   their binaries are built/present (with opt-outs), and includes the
   multiseat service/env assets. Privileged host installation remains an
   operator step. Multiseat still lacks node-owned seat start/stop, physical
   display/input handoff, compositor consumption of per-seat uinput devices,
   cgroups/namespaces, and `ozma-softnode` integration. The meeting detector
   is on-demand in its owning user session and has no system unit by design;
   supervisor spawn/attach and controller status reporting are implemented.
8. **One-release overlap and rollback tag not shipped.** Several
   `rust-cutover-preview-*` tags exist (latest at `437468a`), but none is the
   required `rust-cutover-<version>-python-rollback` tag.

**P1 — required before claiming Phase 4 complete, but not all block the overlap**

- **Controller VNC OCR garbling — resolved for auto mode.** Large frames prefer
  Tesseract over bitmap OCR in `controller/screen_reader.py`; regression
  coverage is in
  `tests/unit/controller/test_screen_ocr.py::test_large_terminal_frame_prefers_tesseract_over_bitmap`.
  Live VNC evidence later in
  [`phase4-live-cutover-report.md`](phase4-live-cutover-report.md) records
  readable Alpine console text at 1280x800 (`ocr_method=tesseract`, confidence
  0.82). This depends on Tesseract being installed and available; OCR quality
  still depends on the captured frame and should be validated for other guests
  and display modes. Explicit bitmap OCR remains available and may be unsuitable
  for anti-aliased text. `testbench._capture_results` uses the same controller
  OCR path.
- **Native WebRTC remains partial.** A Rust `ozma-webrtc` helper is implemented;
  the Python GStreamer helper remains available. Settled-head probing and
  `webrtc_geometry` reporting are implemented: Rust tests cover settled versus
  alternating capture sizes, and later live evidence in
  [`phase4-live-cutover-report.md`](phase4-live-cutover-report.md) records
  native 1280x800 geometry with connected direct and controller-proxy peers.
  Remaining gaps are the browser/TURN interoperability matrix, remote-audio
  receive, end-to-end audio quality/synchronization validation, and the
  controller-port decision. See
  [`phase4-native-webrtc-integration-report.md`](phase4-native-webrtc-integration-report.md).
- **UAC2 real hardware.** No UDC/host enumeration, no isochronous stall/xrun
  evidence, node format fixed at 48 kHz/S16, no hotplug/recreate.
- **USB/IP kernel adapter.** Control codec and URB relay are library-green, but
  the relay is not wired into `UsbIpServer` after IMPORT and there is no
  `usbip-host`/`vhci_hcd` endpoint; default remains `usbip-kernel-required`.
- **Mesh parity remains partial.** Opt-in `--mesh-dataplane` programs the TUN,
  address, IPv4 forwarding, routes, and bounded TUN↔tunnel packet pump. Signed
  mDNS discovery admits trusted peers and reconciles their `/32` routes; node
  status/peers/events/key-rotation routes and node-scoped controller proxies
  are implemented. The live two-netns run passed encrypted ping/UDP traffic
  through the TUN and teardown; see
  [`phase4-mesh-live-report.md`](phase4-mesh-live-report.md) and
  [`phase4-mesh-discovery-auth-report.md`](phase4-mesh-discovery-auth-report.md).
  Remaining gaps include no controller-issued CA/full Connect cloud parity,
  shared out-of-band cluster-key distribution and trust constraints, IPv6,
  multi-hop and richer route/firewall policy, and no live controller↔node mesh
  integration run. Kernel WireGuard mode does not apply the userspace
  dataplane's forwarding/NAT setup; static peers may need an explicit underlay
  endpoint. See [`phase4-mesh-node-report.md`](phase4-mesh-node-report.md) and
  [`phase4-mesh-dataplane-report.md`](phase4-mesh-dataplane-report.md).
- **DRM/compositor and seat input remain partial.** `ozma-multiseat` implements
  DRM lease handoff and an opt-in bounded, single-output KMS scanout proof;
  live vkms evidence covers the lease and scanout paths in
  [`phase4-drm-lease-report.md`](phase4-drm-lease-report.md) and
  [`phase4-kms-scanout-report.md`](phase4-kms-scanout-report.md). Per-display
  Xorg input isolation and headless Weston/sway seat paths also have focused
  live evidence ([`phase4-xorg-seat-report.md`](phase4-xorg-seat-report.md),
  [`phase4-wayland-input-report.md`](phase4-wayland-input-report.md)). These
  pieces do not form an end-to-end node-owned graphics seat: there is no
  compositor/window management, `ozma-node` does not consume the DRM lease fd,
  and no physical-output handoff or host-desktop isolation is established.
  Seat lifecycle and input attachment remain opt-in/provider-specific rather
  than integrated with node capture and display ownership.
- **FunctionFS/SCSI remains hardware- and protocol-limited.** The durable
  `FunctionFsMediaDaemon` owns the FunctionFS function; `FunctionFsHandoff`
  sequences mount → daemon start → `ep0` readiness → UDC bind and rolls back
  failed phases. `--usb-media-export` supports bounded auto-start/restart, and
  the daemon's polling endpoint IO enforces transfer deadlines. See
  [`phase4-functionfs-media-report.md`](phase4-functionfs-media-report.md).
  No real UDC transfer has been validated. The userspace FunctionFS export is
  not reconciled with the ConfigFS kernel LUN; support is limited to one LUN
  and a SCSI command subset, with no class-control requests or Bulk-Only Mass
  Storage Reset. Writes remain in the bounded overlay and persist only through
  its checksummed overlay file.
- **VNC remains plaintext and has limited session controls.** Without a
  password file the server offers Security None; an optional password enables
  RFB type-2 VNC authentication. Supported encodings are Raw, Hextile, ZLib,
  Tight, and ZRLE, and ExtendedDesktopSize reports resize events from the
  capture source. See [`phase4-vnc-server-report.md`](phase4-vnc-server-report.md).
  Authentication uses weak shared-password DES and does not encrypt traffic;
  there is no TLS/VeNCrypt or rate limiting. Client-initiated resize is denied,
  continuous-updates and fence are unsupported, and the server has one source
  and one shared input sink.
- **Node/desktop parity remains partial.** Desktop geometry/layout and
  wallpaper have implemented subsets; remote clipboard currently supports
  one-way controller reads, not bidirectional sync. Active room EQ uses a
  disposable private filter chain, but it targets one existing sink, does not
  move streams or change the default device, and has no live room-correction
  measurement of microphone input. Read-only `/storage`, `/apps`, and `/self` plus opt-in exact-PID
  process controls provide bounded host observability/control, not the missing
  full hardware/chassis inventory parity or policy-based app monitoring. The
  Rust baseline is exposed through `/hardware`, `/hardware/summary`, and
  `/hardware/sensors`, but deeper per-core/RAPL/SPD/XMP/report-format coverage
  and chassis-model enrichment remain open. See
  [`phase4-display-layout-report.md`](phase4-display-layout-report.md),
  [`phase4-room-eq-report.md`](phase4-room-eq-report.md), and
  [`phase4-storage-apps-report.md`](phase4-storage-apps-report.md). Remaining
  gaps include GPIO power, sensors, USB PD/emulation, phone endpoint, broader
  self-management metrics, app policy monitoring, tray, and Windows/macOS.

### 16.4 Deletion criteria status

Common gate (§9):

| Criterion | Status now |
|---|---|
| `cargo test --workspace` | **Satisfied** — 2442 passed / 0 failed / 42 ignored. |
| `pytest tests/unit/controller -q` | **Satisfied** — 2579 passed / 4 skipped / 1 xfailed. |
| `clean-host --host` (20/20 or better) | **Satisfied** — 20/20, node lib 469, softnode 125. |
| `clean-host --container --full` | **Outstanding** — no offline-cached image; not run. |
| Default demo uses Rust and passes live | **Outstanding at this HEAD** — last live evidence `1cd866d`; not rerun at `437468a`. |
| `demo/run_demo.sh test` with Rust backend | **Outstanding** — last run 73/3 (controller-only Connect tests); not rerun after the green unit suite. |
| `install-rust.sh --dry-run` / staged install | **Satisfied (dry-run/staged)**; privileged install **outstanding**. |
| `verify-system-install.sh` / `verify-units.sh` | **Satisfied** — via clean-host host run. |
| `git grep` has no runtime/CI/build/Dockerfile/test reference | **Outstanding** — CI, `build.yml`, `release.yml`, dev scripts, and Python tests still reference the trees. Dockerfile is controller-only and `demo/record.py` now defaults to Rust. |
| One-release overlap shipped + rollback tag | **Outstanding** — no rollback tag, no overlap release. |
| No parity row whose only provider is the deleted tree | **Outstanding** — typed 501s cover several surfaces, but Hyper-V, meeting detection, mesh dataplane, PD/emulation, GPIO power, and agent storage/backup/inventory still have Python-only providers (or no provider at all). |

Per tree:

- **`softnode/` — not ready.** Satisfied: WebRTC helper relocated; supervisor
  child argv parity (code+tests); real VNC server and registration liveness;
  FunctionFS/SCSI media and UAC2 software bridge; mesh service; registration
  parity for seat/VNC/vm_ip. Outstanding: live packaged supervisor run; GPU
  passthrough into argv; libvirt power/PCI metadata; real UDC/USB-IP kernel
  path/PD/emulation; Hyper-V, meeting detection wiring, VBAN,
  v4l2loopback `capture_device`; `softnode/install/install.sh` still present;
  softnode tests/conftest still import the tree; CI/build/dev references.
- **`node/` — not ready.** Satisfied: hardware core routes, typed 501s for
  unsupported sub-surfaces, and bounded RPA/serial/RGB/current providers.
  Outstanding: remaining RPA/serial parity, additional expansion sensor
  catalog coverage, phone/self-management/PD/emulation; GPIO power; board matrix;
  `node/usb_hid_*` crates; CI/tests.
- **`agent/` — not ready.** Satisfied: `seat_id`, read-only seat report,
  per-seat Xvfb, input-isolation helper, Rust-default installer. Outstanding:
  `ozma-multiseat`/`ozma-meeting-detect` packaging; node-owned seat lifecycle;
  DRM/compositor and per-seat input consumption; `/audio/nodes`, `/audio/sweep`,
  `/ui/windows`, `/backup/*` real behavior; room correction; Windows/macOS;
  `ozma-agent` crate/release/PyInstaller retirement;
  `agent/*.rs` prototypes; agent tests/conftest.
- **`src/`** — already absent; no new prototype detected. Keep it that way.

### 16.5 Go / no-go

- **One-release overlap: GO, conditional.** The overlap ships both node paths
  while the Python trees remain the rollback. Preconditions before tagging:
  regenerate and commit `Cargo.lock` (`--locked` green); rerun the default Rust
  demo and `demo test` on the frozen commit; resolve or explicitly waive the
  three controller-only demo-test failures; record the container gate as
  environment-waived or rerun it with network access; and create the
  `rust-cutover-<version>-python-rollback` tag with the evidence bundle. The
  Rust default, Rust-first units, typed 501 surfaces, relocated WebRTC helper,
  and green workspace/pytest/clean-host results make the overlap safe now;
  they do **not** make deletion safe.
- **Deletion: NO-GO.** Phase 4 §9 is not met. The specific blockers are the
  stale lockfile, unrun container and privileged-install gates, no live
  demo/test at this HEAD, unresolved Python-only providers and packaging, and
  the entire set of remaining `git grep` references and Python tests. Per §12,
  the Python controller may remain under Gate 4a/4b; that does not relax these
  node-tree criteria.

### 16.6 Pointers

- [`rust-reconciliation-plan.md`](rust-reconciliation-plan.md) — status header
  now points at this refresh.
- [`clean-host.md`](clean-host.md) — current-state paragraph now points at this
  refresh instead of the superseded `4b3b875` counts. `parity-matrix.md` and
  `plan-execution-status.md` are intentionally **not** edited here.

### 16.7 Post-audit update (2026-11-25)

The audit's lockfile P0 was a real defect and is fixed in `abef162`: a filtered
staging pass had moved `futures-util` and `sysinfo` edges to `ozma-node`
instead of restoring them to `axum`/`ozma-hardware`, so `cargo metadata
--locked` failed. The lock was regenerated from the committed manifests and
`cargo metadata --locked --offline` now passes. The container gate, privileged
install, and a live default-Rust demo/`demo test` at the frozen commit remain
outstanding; deletion is still **NO-GO**.

**Update (final validation, `7b9c0a1`):** the live default demo, `demo/run_demo.sh
--webrtc`, VNC server + controller `screen/read` OCR, and `scripts/clean-host/run.sh
--host` all passed at this HEAD. Settled fit produced native 1280x800 on both
nodes with three concurrent peers; OCR returned readable Alpine console text at
0.82 confidence. `demo test` reproduced only the known controller Connect drift
plus two environment-induced macro/automation timeouts. The container gate is
still blocked by a stale cached image missing `libxdo` (rebuild needs network
`apt-get`), and the privileged install remains unrun. Deletion remains **NO-GO**.

## 17. Refresh 2 (2026-11-25)

This section supersedes §16 for the current go/no-go. §16 remains the record of
the `437468a` run.

- Refresh baseline: `28ffd6986c7c09844982d12096c39a4035281567`
  (`feat(phase4): VNC Hextile/ZLib, mesh discovery, systemd runtime`), **13
  commits after `437468a`**.
- Evidence was taken in a detached worktree at
  `/tmp/opencode/ozma-refresh2-28ffd69`, verified `git status --porcelain`
  empty before the run. Two test-generated untracked files
  (`nodes_meta.json`, `controller/mesh_network.json`) appeared during the
  controller suite and were removed; no tracked file changed and the committed
  `Cargo.lock` was not rewritten. The primary checkout was not used because it
  holds unrelated display/AIDA64 work.
- Read-only with respect to product code: no Python or Rust source changed, no
  deletion, no commit or tag. Repository writes are this section and the two
  short pointers in §17.6. `docs/parity-matrix.md` and
  `docs/plan-execution-status.md` were **not** edited.

### 17.1 Evidence run

Exact commands (from the detached worktree unless noted):

```bash
git worktree add --detach /tmp/opencode/ozma-refresh2-28ffd69 28ffd6986c7c09844982d12096c39a4035281567
cd /tmp/opencode/ozma-refresh2-28ffd69
CARGO_TARGET_DIR=/home/matt/ozma/ozma-audit-refresh2-target \
    cargo metadata --locked --offline --format-version 1
CARGO_TARGET_DIR=/home/matt/ozma/ozma-audit-refresh2-target \
    cargo test --workspace --no-fail-fast
CARGO_TARGET_DIR=/home/matt/ozma/ozma-audit-refresh2-target \
    cargo check --workspace --all-targets
OZMA_CLEAN_HOST_TARGET=/home/matt/ozma/ozma-audit-refresh2-target \
    scripts/clean-host/run.sh --host
/tmp/opencode/refresh2-venv/bin/python -m pytest \
    tests/unit/controller/test_meeting_status_proxy.py \
    tests/unit/controller/test_screen_ocr.py \
    tests/unit/controller/test_seats.py \
    tests/unit/controller/test_mesh_connect_proxy.py \
    tests/unit/controller/test_discovery_fields.py \
    tests/unit/controller/test_node_api_token_direct.py \
    tests/unit/controller/test_node_api_token_proxy.py \
    tests/unit/controller/test_node_token_store.py \
    tests/unit/controller/test_dashboard_node_token_ui.py \
    tests/unit/controller/test_screen_reader.py -q
/tmp/opencode/refresh2-venv/bin/python -m pytest tests/unit/controller -q
bash scripts/systemd/verify-units.sh
bash scripts/verify-system-install.sh
```

Controller pytest used a disposable venv (`/tmp/opencode/refresh2-venv`) with
offline `uv pip install -r controller/requirements.txt`. Missing pure-Python
packages came from the local uv cache; `fontTools` was absent from the cache
and was copied from the host's global Python 3.14 site-packages (pure Python,
no network). No sudo or global package install was used.

| Check | Result | Exact evidence |
|---|---|---|
| `cargo metadata --locked --offline` | **PASS** | exit 0; 3,358,318-byte JSON; lock not rewritten (the §16.7 `abef162` fix holds). |
| `cargo test --workspace --no-fail-fast` | **PASS** | **2738 passed, 0 failed, 51 ignored** across **206** result blocks; finished `test` profile in 2m 52s. `ozma-node` lib **557 passed / 4 ignored**; bin 20; parity **22**; `ozma-virtual-node` **139**; `ozma-multiseat` lib 30; all `ozma-usb`, `ozma-mesh`, `ozma-audio`, `ozma-capture` suites green. No `FAILED`, panic, or compile error. |
| `cargo check --workspace --all-targets` | **PASS** | exit 0 in 34.07 s. One `ozma-node` lib warning: pre-existing `unused_mut` at `ozma-node/src/controller_compat.rs:4803`; other crates carry pre-existing warnings only. |
| `scripts/clean-host/run.sh --host` | **PASS** | `RESULT: PASS`; harness **22 passed, 0 failed, 0 skipped**; dependency report **17 passed / 0 failed / 2 skipped** (`apparmor_parser`, `shellcheck` absent); `ozma-node --lib` **557 passed / 4 ignored**; `ozma-softnode` **139 passed**; `install-rust.sh --dry-run` covered multiseat + meeting-detect and wrote nothing; `systemd-analyze verify`; synthetic desktop `/health` `ok:true`. |
| `scripts/systemd/verify-units.sh` | **PASS** | **8/8**: `PASS system` and `PASS user` for `ozma-node@`, `ozma-node-vm@`, `ozma-virtual-node`, `ozma-multiseat`. |
| `scripts/verify-system-install.sh` (normal user) | **PASS** | **82 passed, 0 failed, 1 skipped** (`apparmor_parser` absent); `RESULT: PASS`. |
| Focused controller pytest (10 files: meeting proxy, screen OCR/reader, seats, mesh proxy, discovery, node token direct/proxy/store, dashboard token UI) | **PASS** | **185 passed, 2 skipped, 0 failed**, 82.64 s, 1 deprecation warning. |
| Full controller pytest `tests/unit/controller` | **PASS** | **2813 passed, 20 skipped, 1 xfailed, 0 failed**, 108.34 s. |
| `scripts/clean-host/run.sh --container --full` | **NOT RERUN at this HEAD** | Last PASS at `08393e7`: rootless Podman, container harness 20/0/1 skip, workspace 2469/0/42, image digest `sha256:c39f7af3…571a64`. A first image build still needs network `apt-get`; this task forbids it. |
| Default live demo / `demo test` | **NOT RERUN at this HEAD** | Default-Rust live demo PASS at `7b9c0a1` and `e40e62c` (HLS, snapshot, QMP input, WebRTC, VNC, `/video`). Latest `demo test` is **70 passed / 5 failed** (3 controller-only Connect assertions + F19/F20 environment timeouts). |
| Privileged fresh-host install | **PASS on a dirty tree, not this HEAD** | Debug install at `5ae55e7` + uncommitted work; release build/install at `8b951af` + uncommitted work; `verify-system-install.sh` 82/0/1, `verify-units.sh` 8/8, no unit enabled/started. |
| Systemd/udev runtime | **PASS (fake source)** | Packaged `ozma-node@vm.service` at `4547cd4` + uncommitted work: `/health`, `/snapshot`, `/video`, HLS, bearer 401, SIGTERM stop, no leftovers. No real QMP/V4L2/USB/gadget data. |
| Live demo HEAD cleanliness | **PASS** | Worktree clean before/after; test artifacts removed; no commit/tag. |

Environment note: the clean-host run recompiled into the same 29 GB target on
`/home` (no `/tmp` exhaustion). No sudo, network install, global package, or
Python-tree deletion was used.

### 17.2 Revised evidence matrix

Status vocabulary is unchanged: **Done** = a checked-in test or live run on the
named baseline asserts it; **Partial** = implemented but missing a consumer,
live/frozen validation, or provider; **Gap** = no Rust path.

| §9 area | Evidence (baseline) | Now | Still not proven / remaining |
|---|---|---|---|
| Privileged fresh-host install (P0 3) | Debug `5ae55e7`+uncommitted; release `8b951af`+uncommitted | **Done (capability)** | Baseline is a dirty tree, not a frozen tag; AppArmor parser absent (skip). |
| Container gate (P0 2) | `08393e7` rootless Podman, `--container --full` | **Done at `08393e7`** | Not rerun at `28ffd69`; first build needs network. |
| Release binaries | `8b951af` release build 105 s; 4 binaries + WebRTC helper installed to both layouts | **Done** | Not rebuilt/installed at `28ffd69`; not at a frozen tag. |
| Systemd/udev runtime | `4547cd4`+uncommitted packaged unit + real udev/tmpfiles/modules | **Partial** | Fake capture/recording input only; no real QMP/V4L2/PipeWire/USB; `ozma-virtual-node` supervisor path not live-run. |
| USB / `dummy_hcd` | Mass storage, node `--usb-gadget`, FunctionFS (62 CBW/62 CSW), USB/IP `vhci_hcd` all PASS | **Partial (strong)** | UAC2 kernel-blocked (`dummy_hcd` has no ISO); no real UDC; PD/emulation and real HID gadget absent; transient `-121` URBs. |
| Mesh dataplane/discovery | Two-netns encrypted ping/UDP, TUN/routes/forwarding, teardown; mDNS discovery + key trust + route reconciliation | **Partial (strong)** | No Connect cloud/CA relay, kernel WireGuard is typed unsupported, no key rotation, no production multi-hop; discovery run still needed operator trust config. |
| Xorg seats | Real Xorg `:90`/`:91` + libinput; `EVIOCGRAB`+uinput targeting; keys reached only their seat | **Partial** | No DRM scanout/compositor/window manager, no session/cgroup/namespace, no config generation, node does not consume the private display/input session. |
| DRM leases | vkms live lease: lessee fd, `GET_LEASE`, exec inheritance, duplicate error, revoke, re-acquire | **Partial** | Lease-only; no compositor/scanout/plane selection; node receives `OZMA_DRM_*` but has no KMS consumer; default vkms is logind-mastered. |
| VNC / OCR | RFB 3.8, VncAuth, Raw/Hextile/ZLib/ZRLE, asyncvnc + TigerVNC; controller OCR tesseract 0.82, 235 regions | **Done (opt-in)** | Plaintext TCP, no TLS/VeNCrypt; no Tight/JPEG/H.264; no desktop resize/continuous updates; one source; one shared input sink. |
| Default live demo | `7b9c0a1` and `e40e62c` default Rust live PASS | **Partial at this HEAD** | Not rerun at `28ffd69`; `demo test` still fails. |
| RPA | `/rpa/type`, `/rpa/key`, `/rpa/screenshot`, `/rpa/ocr`, `/rpa/screen`, coordinate and text click, bounded script, text waits, and Tesseract-confirmed BIOS entry implemented | **Partial** | Element click, bitmap BIOS OCR, unrestricted script commands, and `/rpa/set_boot_usb` remain unsupported; current additions have not been test-run. |
| Serial console | Rust status/read/write/stream plus opt-in DTR/RTS/break/dial control; controller proxies and serial-console cursor polling | **Partial** | One explicit device; configured Rust nodes now advertise bounded `serial_port`/`serial_baud` metadata in mDNS/direct registration, while break and dial remain bounded write-scoped controller proxies with 1 KiB JSON caps. Sanitized rotated logging and legacy `/serial/buffer`, `/send`, `/state`, and `/text` aliases are implemented; `/serial/setup` remains typed unsupported. Controller falls back to timestamped line buffers for older Python nodes. |
| Desktop compat | `/display/geometry`, `/clipboard`, `/wallpaper` with real tools and read-back | **Partial** | Node `GET/POST /wallpaper` has a node-scoped controller proxy with read/write scopes, an 8 KiB body cap, a 4 KiB path cap, and typed errors; paths refer to files already present on the target node. Opt-in latest-text clipboard sync now uses per-node bearer auth and explicit same-owner delivery with bounded in-memory state. Remaining gaps include clipboard image/history integration, room correction, app monitor, chassis DB, tray, and Windows/macOS. See [`phase4-clipboard-sync-report.md`](phase4-clipboard-sync-report.md). |
| Meeting detection | Detector → supervisor `/status.meeting` → controller `/api/v1/meeting/status` | **Done (opt-in)** | No system unit by design; live calendar/PipeWire detection not rerun here. |
| Packaging | `ozma-multiseat` + `ozma-meeting-detect` installed (binaries, unit, env example) | **Done** | No `rust-cutover-<version>-python-rollback` tag. |
| CI/build/release | Rust-first blocking Rust gate; Python legacy optional/non-blocking | **Partial** | `ci.yml` ruff/py_compile, `build.yml` legacy wheels/PyInstaller, `release.yml`, dev scripts, `demo --python`, proxmox plugin, tests still reference the trees. |
| Python-only breadth | — | **Gap/typed 501** | Hyper-V, VBAN, v4l2loopback `capture_device`, USB PD/emulation, remaining legacy serial operations, RGB/current, sensors/phone/self-management, backup/storage, native WebRTC, Wayland/compositor, Windows/macOS. GPIO power has a new IR compatibility backend; USB-PD parity remains open. |

### 17.3 Remaining blockers

**P0 — blocks deletion; most also block an unconditional overlap tag**

1. **No frozen, tagged baseline for the new evidence.** The privileged install,
   release install, systemd/udev runtime, USB hardware, mesh live, Xorg seat,
   DRM lease, and VNC evidence were collected on dirty trees or commits at or
   before `4547cd4`. Only the unit/workspace/pytest/host checks above are at
   `28ffd69`. Freeze and tag first, then rerun the live/privileged gates.
2. **`demo test` is still red.** Latest is 70 passed / 5 failed (three
   controller-only Connect assertions plus environment-induced F19/F20). The §9
   common gate says `bash demo/run_demo.sh test` must pass with the Rust backend;
   a waiver is not recorded.
3. **No one-release overlap release or rollback tag.** Only
   `rust-cutover-preview-*` tags exist (latest preview `4547cd4`, not `28ffd69`);
   none is `rust-cutover-<version>-python-rollback`.
4. **Python-only providers still back parity rows.** `/backup/*`,
   `/ui/windows`, remaining legacy serial operations (`/serial/buffer`,
   `/send`, `/state`, `/text`, `/setup`), `/rgb/*`, `/current`, remaining
   unsupported RPA element click/bitmap BIOS OCR/boot-order automation,
   Hyper-V, VBAN,
   v4l2loopback `capture_device`, USB PD/emulation, GPIO power,
   sensors/phone/self-management, room correction, app monitor, tray,
   storage/backup, and Windows/macOS have no Rust provider (many are honest 501s
   or no route). No product decision records these as dropped.
5. **Runtime/CI/build/test references remain.** `ci.yml` ruff and py_compile
   (advisory/optional), `build.yml` legacy softnode/agent wheels and PyInstaller
   jobs, `release.yml`, `dev/*` scripts, `demo/run_demo.sh --python`,
   `scripts/gate2/qemu-preflight.sh` helper fallback, `tests/conftest.py:16`,
   **28 test files** that import the trees, the proxmox plugin, and README
   references.
6. **Container gate is not proven at this HEAD.** It passed at `08393e7`; the
   only blocker to rerunning is the network `apt-get` image build.
7. **`ozma-virtual-node` systemd supervisor path is not live-tested.** Child
   argv parity is code/test complete and a direct packaged `ozma-node@vm`
   service ran, but the supervisor service itself has not supervised real VMs
   under systemd.

**P1 — required before claiming Phase 4 complete, not all block the overlap**

- Native WebRTC (still the Python GStreamer helper), helper→browser trickle,
  audio quality/sync, and controller-port decision.
- Real UAC2 hardware (real UDC/host, ISO/stall/hotplug) and USB PD/emulation/
  real HID gadget; USB/IP ISO.
- Wayland/compositor support and a node-owned seat lifecycle; DRM scanout and
  plane selection; physical output handoff; per-seat session/cgroup/namespaces.
- Mesh Connect cloud/CA, kernel WireGuard, key rotation, multi-hop routing.
- VNC TLS/VeNCrypt, Tight/JPEG, resize/continuous updates, multi-source.
- Remaining RPA element click/bitmap BIOS OCR/boot-order automation; desktop
  audio graph/sweep, backup/storage, full hardware-inventory parity and
  chassis-model enrichment, room correction, app monitor, tray; Windows/macOS.
- CI formatting/clippy are still advisory; legacy Python CI jobs remain.

### 17.4 Deletion criteria status

Common gate (§9):

| Criterion | Status now |
|---|---|
| `cargo test --workspace` | **Satisfied** — 2738 passed / 0 failed / 51 ignored at `28ffd69`. |
| `pytest tests/unit/controller -q` | **Satisfied** — 2813 passed / 20 skipped / 1 xfailed / 0 failed at `28ffd69`. |
| `clean-host --host` (20/20 or better) | **Satisfied** — 22/22; node lib 557, softnode 139. |
| `clean-host --container --full` | **Outstanding at this HEAD** — PASS at `08393e7`, not rerun at `28ffd69` (network image build). |
| Default demo uses Rust and passes live | **Outstanding at this HEAD** — PASS at `7b9c0a1`/`e40e62c`; not rerun at `28ffd69`. |
| `demo test` with Rust backend | **FAIL** — 70/5 latest; controller Connect + environment failures. |
| Install dry-run/staged + privileged fresh-host install | **Satisfied in capability** — dry-run at HEAD, privileged debug/release installs on dirty trees; no frozen-tag run. |
| `verify-system-install.sh` / `verify-units.sh` | **Satisfied** — 82/0/1 and 8/8 at `28ffd69`. |
| `git grep` no runtime/CI/build/Dockerfile/test reference | **Outstanding** — CI, build/release, dev scripts, demo `--python`, tests/conftest, 28 test files, proxmox plugin, README. |
| One-release overlap shipped + rollback tag | **Outstanding** — no rollback tag, no overlap release. |
| No parity row whose only provider is the deleted tree | **Outstanding** — the Python-only list in §17.3 P0 4 remains, with no recorded drop decision. |

Per tree:

- **`softnode/` — not ready.** Closed since §16: helper relocation, child argv
  parity (including UAC2/VNC/multiseat/mesh), real VNC server + registration,
  FunctionFS/SCSI + USB/IP kernel path + UAC2 software bridge, live mesh
  dataplane/discovery, meeting-detection wiring, real Xorg/DRM seat support.
  Outstanding: live `ozma-virtual-node` systemd supervisor run; GPU passthrough
  argv; libvirt PCI/power metadata; real UDC/UAC2, PD/emulation, HID gadget;
  Hyper-V, VBAN, v4l2loopback `capture_device`; `softnode/install/install.sh`
  still present; `tests/conftest.py`, 28 test files, CI/build/dev references.
- **`node/` — not ready.** Closed: hardware core routes, typed 501s, the bounded
  RPA subset (including element click), `/video`, desktop controls, serial
  status/read/write/stream with opt-in DTR/RTS/break/dial control, bounded
  declarative WS2812B-Mini-V6 RGB effects and INA219 current/history providers, and explicit-
  address SHT31 sensors. The node also exposes a partial hardware-inventory
  baseline and scoped controller proxies for the implemented current/RGB/sensor
  surfaces; wallpaper has a bounded Linux desktop provider. Outstanding: real
  providers for backup/UI-windows, remaining RPA bitmap BIOS OCR/boot-order and
  unrestricted script behavior, serial setup/runtime reconfiguration, additional
  sensor catalog coverage, phone/self-management, live sensor/RGB hardware validation,
  PD/emulation, GPIO power, board matrix, HID gadget hardware,
  `node/usb_hid_*` crates, and CI/tests.
- **`agent/` — not ready.** Closed: desktop geometry/clipboard/wallpaper,
  `seat_id` + read-only seat report + packaging, per-seat Xorg/libinput and
  EVIOCGRAB/uinput isolation, DRM lease handoff, Rust-default installer.
  Outstanding: node-owned seat lifecycle and DRM/compositor consumer;
  `/audio/nodes`, `/audio/sweep`, `/ui/windows`, `/backup/*` real behavior; room
  correction, app monitor, chassis DB, tray, storage/backup, Windows/macOS;
  `ozma-agent` crate and legacy release/PyInstaller retirement; `agent/*.rs`
  prototypes (`display_geometry.rs`, `hardware_info.rs`, `hid_injector.rs`,
  `pipewire_audio.rs`); agent tests/conftest.
- **`src/`** — absent; no new prototype. Keep it that way.

### 17.5 Go / no-go

- **(a) One-release overlap: GO conditional.** The Rust path is now safe to
  ship alongside Python: default Rust demo is live-proven, the lock is clean,
  the privileged release install/verify gates and the container gate have
  passed, and systemd/udev/VNC/RPA/seat work has real evidence. **Conditions
  before tagging:** freeze `28ffd69` (or successor), rerun the default Rust demo
  and `demo test` on that commit, repair or explicitly waive the five known
  `demo test` failures, rerun `--container --full` on the freeze commit or
  record a time-bounded environmental waiver, and create the
  `rust-cutover-<version>-python-rollback` tag with the evidence bundle. Until
  then the overlap is not taggable.
- **(b) Python tree deletion: NO-GO.** §9 is not met: `demo test` fails, the
  required rollback tag and overlap release do not exist, the container gate
  and live demo were not rerun at the freeze HEAD, the new privileged/systemd/
  live evidence is not on a frozen tag, Python-only providers still back parity
  rows with no recorded drop decision, and CI/build/dev/test references to
  `softnode/`, `node/`, and `agent/` remain. The Python controller may remain
  under Gate 4a/4b; that does not relax these node-tree criteria. **No tree was
  deleted.**

### 17.6 Pointers

- [`rust-reconciliation-plan.md`](rust-reconciliation-plan.md) — status header
  points at this Refresh 2 and keeps deletion **NO-GO**.
- [`clean-host.md`](clean-host.md) — current-state paragraph points at this
  Refresh 2 and the `28ffd69` host/verify counts.
- [`parity-matrix.md`](parity-matrix.md) and
  [`plan-execution-status.md`](plan-execution-status.md) are intentionally **not**
  edited here; the orchestrator updates them.

### 17.7 Overlap gate resolution (2026-11-25)

The frozen overlap gates were run at `6b881a1` (see
[`phase4-overlap-gates-report.md`](phase4-overlap-gates-report.md)): workspace
2,755/0/51, `metadata --locked`, container `--container --full` (20/0/1 and
2,755/0/51), default Rust demo, and a live `ozma-virtual-node` systemd supervisor
with a disposable libvirt VM all passed. `demo test` remained 70/5 with the five
controller-only macro/automation/Connect assertions.

The release owner recorded **waiver W1** for those five controller-only
assertions (core switching/audio and all node/media/HLS/snapshot/input checks
passed; risk is controller macro/automation behaviour, not the Rust node) and
created the rollback tag **`rust-cutover-0.1.0-python-rollback`** on
`6b881a1` for the one-release overlap. **Python-tree deletion remains NO-GO**:
the §9 criteria and the Python-only parity providers are unchanged.

## 18. Current worktree continuation (updated 2026-12-01)

This is an incremental evidence update through `ee72a06`, not a frozen cutover
audit. The 2026-11-30 continuation below records the earlier state based on
`d454c61`; commits since that snapshot are summarized at the end of this
section. Neither snapshot is a cutover go/no-go run.
The Stage 1 Python feature-freeze policy is now recorded in the three legacy
tree READMEs and `CONTRIBUTING.md`. The Rust demo ledger was corrected to match
the current script: Rust default, Python rollback, and opt-in `--webrtc` helper.

The RPA parity slice adds coordinate-only `POST /api/v1/rpa/click`, bounded
`POST /api/v1/rpa/wait_for_text`, and `GET /api/v1/rpa/screen`. Click maps display
pixels through known frame geometry and uses the input sink's press/release
path. Text wait polls Tesseract for at most 60 seconds; the controller proxy
allows 65 seconds. Screen read returns actual Tesseract text and frame metadata
without claiming bitmap BIOS OCR or text-region coordinates. These additions
were rechecked with `cargo test -p ozma-node --lib rpa:: --offline` (11 passed)
and `cargo test -p ozma-node --lib controller_compat::tests::rpa_ --offline`
(14 passed). The OCR subprocess now caps retained stdout/stderr while draining
both pipes; its fake-child cap test is included in the RPA unit run. No live OCR
or cutover go/no-go claim follows from these tests.
The supervisor also preserves libvirt domain identity and forwards
`--power-provider libvirt --libvirt-domain <domain>` when the child advertises
both flags. Under Warn policy, an older child missing either flag retains QMP
power; Reject policy reports the unsupported flag. This is covered by the
supervisor child-argv tests below.
Follow-up validation confirms the supervisor's child argv builder also forwards
configured HLS/codec, explicit display mappings, guest IP, WebRTC, VNC capture,
USB, Looking Glass, audio routing, and shared registration metadata, subject to
the child's probed flag support. `cargo test -p ozma-softnode
supervisor::tests --offline` passed 24 tests. This closes the earlier argv
parity gap; RTSP/WebTransport host service and firewall allocation remain
deferred. The broader package test count is recorded in
[`phase4-supervisor-parity.md`](phase4-supervisor-parity.md).
Libvirt PCI hostdev and Proxmox `hostpci` discovery retain validated host BDFs
and pass non-empty metadata through `--pci-devices-json`; the supervisor argv
tests cover forwarding, but no live PCI passthrough run is claimed.
Automatic display discovery remains deferred: current Proxmox/libvirt/QMP
discovery does not establish guest console count and geometry. The supervisor
continues to accept explicit `--display-output` mappings rather than inventing
dimensions from a socket or VNC port.
Shared host registration metadata (`register-host`, role, machine class,
hardware/firmware labels, heartbeat interval, and capabilities) is now an
opt-in supervisor option forwarded to each child. Defaults remain owned by
`ozma-node`; configured argument forwarding is covered by the supervisor tests.
Per-VM USB remains deferred: the node uses a fixed ConfigFS gadget name and
UAC2 path, and the supervisor has no distinct-UDC lifecycle coordinator.
RTSP and WebTransport listeners also remain deferred; forwarding one non-zero
port to every child would collide in the shared host network namespace. They
need per-VM allocation and host firewall/service integration.
The RPA subset includes `POST /api/v1/rpa/wait_for_any_text`, which scans
captured frames with Tesseract and returns the first caller-ordered match.
`POST /api/v1/rpa/click_text` now matches measured Tesseract line boxes and
uses the validated input sink to click the matched center; its TSV OCR path and
controller proxy are covered by the focused node and proxy test runs above.
Screen and OCR reads also accept `regions=true` to return measured TSV line
boxes while preserving the existing plain-text default; fake OCR and route
tests cover the contract.
`POST /api/v1/rpa/script` now executes a bounded local subset (key/type/click/
click_text/wait/wait_for_text), with command, byte, typed-character, and
cumulative-wait caps. The controller proxy allows 85 seconds; the focused route
tests above passed.
`POST /api/v1/rpa/enter_bios` also repeats the validated key and requires
Tesseract to detect a common setup marker before returning success; BIOS boot
order navigation remains unsupported. Tests cover the bounded request and route
contract; live firmware/OCR validation remains outstanding.
`GET /ui/windows` now projects measured Window/Dialog nodes from the configured
active physical scene, with labels, bounds, and focus. No scene returns an
explicit `available:false`; PID/process/class/minimized fields and full OS-wide
enumeration remain unsupported. The active-scene and unavailable cases passed
the focused `ui_hints` tests, and the controller-surface advertisement test
passed.

### 18.1 Follow-up commits (2026-12-01)

The following pushed commits advance specific rows above:

- `18b4bc1` enables `--ui-accessibility` with AT-SPI2 (Linux), UI Automation
  (Windows), and AX (macOS). Linux accessibility tests and a Windows GNU
  `cargo check` passed. No live Windows/macOS host or privacy-permission test
  is claimed; the macOS cross-check could not run here because Apple assembler
  and SDK tooling are unavailable. `e706711` clarifies that `/ui/windows`
  projects measured active-scene windows and does not enumerate the desktop.
- `3dd5051` adds controller aliases for serial state/buffer/text/send; 10
  focused proxy tests passed. `7e34a61` adds the controller `click_element`
  proxy; 45 focused proxy tests passed. `c726d82` reconciles the RPA report.
  Bitmap BIOS OCR, boot-order automation, unrestricted script behavior, and
  runtime serial setup remain unsupported.
- `bc55621` removes unreferenced legacy capture/server/task sketches after a
  module/include/build-script/reference audit; the workspace check passed.
- `32ec725` adds the controller's remote clipboard read fallback: it tries the
  legacy agent first, then the registered Rust node's bearer-authenticated
  `GET /clipboard`, then the existing OCR/none fallback. It accepts only a 200
  JSON object with `ok:true` and a string `text` within the node's 64 KiB bound.
  Three focused proxy tests cover node response/token forwarding, malformed
  response to the OCR fallback, and unavailable-node/no-frame fallback. Commit
  `4d979bb` restores the OCR fallback through the supported
  `ScreenReader.read_screen` API, decoding only bounded JPEGs (8 MiB/16 MP
  maximum) and returning `ScreenState.raw_text`. Six focused clipboard tests
  cover node response/token forwarding, malformed-response OCR fallback,
  invalid/oversized frames, and no-frame behavior. This provides remote
  clipboard reads; `?source=ocr` explicitly bypasses agent/node clipboard data,
  and unknown source values return 400. It does not provide bidirectional
  clipboard sync or wire in `ozma-clipboard`.
- `ee72a06` routes HLS through the registered node host/API port and node bearer
  header; 7 focused tests passed. Live multi-host deployment validation remains
  pending.
- `8504046` centralizes controller node API URL construction, brackets IPv6
  literals, rejects scoped/malformed authorities and invalid ports, and uses
  registered node hosts for core typed/raw, USB, audio, Bluetooth, codec,
  serial SSE, WebRTC offer/candidate, and snapshot routes. Ten focused tests
  passed; the sole remaining literal loopback proxy is the documented
  same-host KVM input path.

### 18.2 Follow-up commits (2026-12-02)

The current branch continues the bounded hardware and controller parity work:

- `2c78e78`, `db65d08`, and `a62f608` add opt-in SHT31 expansion sensing,
  periodic INA219 current sampling, animated RGB effects (now routed through
  the declarative WS2812B-Mini-V6 profile), and
  success-only `sensors`, `current`, and `rgb` capability registration. The
  providers remain explicitly configured and hardware validation is still open.
- `11a0828` adds scoped controller reads for SHT31 state/history/metrics;
  `015dc48` adds current-history reads and RGB-off writes; `b4d43cd` caps
  controller RGB-set JSON at 8 KiB before forwarding. Focused controller
  coverage reached 395 passing tests for the proxy module.
- `b8318f9` records the partial Rust hardware-inventory baseline, while
  `339a1c7`, `434fc77`, `c8ab968`, `0f877c3`, `1452451`, and `b394909`
  reconcile wallpaper, RPA/serial/current/RGB summaries, serial-panel status,
  controller-surface details, and the current per-tree cutover summary with
  the implemented subsets and remaining gaps.
- `89215a1` and `f12a3e1` connect and document the shared audio graph; the
  implementation remains subject to the existing live-host and cross-platform
  validation limits in the audio reports.

These commits narrow the parity gaps but do not alter the cutover decision:
Python-tree deletion remains **NO-GO** pending the frozen-tree gates, runtime
and CI reference cleanup, live hardware/provider validation, and the unresolved
Hyper-V, mesh/Connect, USB PD/emulation, GPIO, backup/storage, and platform
parity work.

The default Rust demo startup initially stopped before controller startup
because system Python lacked declared controller dependencies (`nacl`, then
`toml`). After installing `controller/requirements.txt` into a temporary
system-site-packages virtualenv, the default `demo/run_demo.sh` started the
controller, both Rust nodes, and both demo VMs successfully; `demo/run_demo.sh
stop` then cleaned them up. This is a current-head startup smoke, not the
`demo/run_demo.sh test` regression suite or the frozen Gate 4 run.

These results do not replace the full controller suite or frozen-tree Gate 4
checks. The current worktree contains unrelated changes and is not a frozen
baseline. Python-tree deletion remains **NO-GO**: §9 still requires every
common and per-tree checkbox to pass on a frozen commit, and the Python-only
provider/runtime/test references and product decisions documented in §§4–8
remain unresolved.

Python-tree deletion remains **NO-GO** until the required parity and reference
gates are resolved.

### Device IR sensor follow-up (2026-12-02)

The embedded SCD40 definition now executes through the generic Device IR
sensor provider at address `0x62`, with a datasheet-derived five-second
minimum sampling interval and a one-time periodic-measurement startup control.
The serialized interval capability increments Device IR runtime ABI to 4;
embedded catalog artifacts are rebuilt for that ABI. Transcript and provider
mock tests cover the published response vector, CRC rejection, conversion,
polling interval, and exact allowlist. No live SCD40 hardware validation was
performed; frozen-tree cutover remains **NO-GO** for the other gates listed
above.

The embedded LIS3DH definition now executes through the same generic Device IR
sensor provider at address `0x18` (SA0 low). It checks `WHO_AM_I`, configures
100 Hz XYZ high-resolution ±2 g output, and emits scaled milligravity vectors
from the six auto-incremented output registers. The legacy address map listed
LIS3DH, but the Python sampler never implemented it; this is newly enabled
support. Transcript and provider mocks cover the chosen mode, scaling and
allowlist. No live hardware validation was performed; frozen-tree cutover
remains **NO-GO** for the other gates listed above.


### GPIO power Device IR follow-up (2026-12-02)

The hardware power/reset path now uses the generic GPIO Device IR runtime via
an operator-supplied artifact; no board GPIO line numbers are embedded in the
binary. The adapter preserves `/power/state` and `/power/{action}`, translates
the declared power-on/off/reset/force-off/cycle controls, maps the power LED
input to running/shutoff status, and reports pause/resume as unsupported. The
artifact initializes relay outputs low and uses bounded restoring GPIO pulses
under exact `--gpio-allow CHIP:LINE:input|output` checks. Transcript and mock
provider coverage passed; no live GPIO hardware test is claimed. Frozen-tree
cutover remains **NO-GO** for the other gates listed above.

The embedded ADXL345 definition now executes through the generic Device IR
sensor provider at address `0x53` (ALT ADDRESS low). It validates `DEVID`,
configures 100 Hz full-resolution ±2 g measurement, and converts signed output
counts to integer milligravity using the nominal 256 LSB/g scale with division
truncated toward zero. The legacy address map listed ADXL345, but Python had
no sampling implementation; this is newly enabled support. Transcript and
provider mocks cover identity, scaling, sequential reads, and the exact
allowlist. No live hardware validation was performed; frozen-tree cutover
remains **NO-GO** for the other gates listed above.

### STUSB4500 Device IR telemetry follow-up (2026-12-02)

The embedded `stusb4500` artifact and explicit `--expansion-sensor-type
stusb4500` provider add new, read-only telemetry at an operator-selected
allowlisted address in `0x28..=0x2B`. It reads only `PORT_STATUS_1` (`0x0E`),
`CC_STATUS` (`0x11`), and `TYPEC_STATUS` (`0x15`), avoiding read-clear status
and alert registers. The 2000 ms minimum sample interval is bounded by the
Device IR validator. Transcript/provider tests cover these three reads, the
decoded register fields, address override, interval, and exact allowlist; no
live hardware test is claimed. This does **not** migrate `node/usb_pd.py`:
its STUSB4500 I²C code only probes presence and its state provider reads Linux
Type-C sysfs. The legacy `/pd/state` route and broader USB-PD/emulation parity
remain open; no PDO write, reset, or VBUS control is exposed.

### Linux Type-C sysfs status follow-up (2026-12-03)

The opt-in `--typec-port portN` adapter exposes the legacy `GET /pd/state`
route for one operator-selected Linux Type-C port. Its read-only ABI allowlist
contains `power_role`, `data_role`, and the `portN-partner` relationship; it
does not scan other ports or accept caller-supplied file paths. When the
partner disappears, connection-scoped roles reset. Negotiated voltage/current,
source maxima, measured values, cable rating, and device classification remain
unknown (`null`/`unknown`) because the Type-C class facts do not establish
those values. The route is behind the node bearer guard. Fixture tests cover
port selection, disconnect reset, missing ports, invalid names, and symlinked
attribute rejection. No live Type-C hardware was available. This is an OS
status adapter rather than a chip driver; STUSB4500 I²C support and broader
USB-PD profiles remain separate and no write operations are exposed.


### Read-only display WebSocket follow-up (2026-12-03)

The Rust VM compatibility router now provides bearer-guarded `GET
/display/ws`, which sends binary JPEG frames (not multipart chunks) using the
existing capture and console-selection path. Its default is 30 fps; explicit
`fps` values retain the existing 1–30 clamp. A one-value watch slot replaces
stale frames for slow clients. The route shares `/video`'s stream cap and
releases capture resources and its slot when the client disconnects. Multipart
`/video` and `/display/mjpeg` behavior is unchanged. Focused coverage checks
JPEG frames, non-active console selection, query/default frame rate, bearer
authentication, stream-cap enforcement, latest-frame replacement, and
disconnect cleanup. The guarded input WebSocket contract is recorded below.


### Guarded input WebSocket follow-up (2026-12-03)

The Rust VM compatibility router now serves bearer-guarded `GET /input/ws`
for the Python node's real-time event subset: `key` uses Linux evdev
`keycode` and optional `down`; `pointer` uses absolute `x`/`y`, button mask
defaulting to `-1` (valid values `-1`/`0`/`1`), and optional `was_pressed`; and `click` uses coordinates and
an optional button code. The endpoint has a 4 KiB frame cap, accepts text JSON
only, rejects unknown fields and unsupported `type` messages, and limits each
node to one active state-owning input socket. That socket tracks at most 16
held keycodes and releases its owned keys and left button on disconnect or
invalid input. The controller's browser-facing websocket separately enforces
write scope; the node compat route uses the node bearer-token guard. Focused
tests cover auth, events, connection exclusivity, malformed/oversized/binary/
unsupported messages, and release cleanup.


## 19. VBAN mic ingress and disposable guest capture (2026-12-03)

The opt-in controller-to-node VBAN mic path is implemented in the Rust node,
softnode supervisor, registration contract, and controller route. The node
uses a dedicated per-VM PipeWire input sink; `mic_vban_port` is distinct from
playback `audio_vban_port` and appears only after its listener starts. Exact
IPv4 source allowlists and matching host Pulse server/runtime settings are
required.

The ignored
`live_vban_frames_reach_the_exact_managed_sink_monitor` test passed against
PipeWire/PulseAudio. It created a temporary null sink, sent valid packets, and
captured non-silent monitor bytes. For guest evidence, a new Alpine 3.21 live
guest booted from the read-only ISO under direct QEMU 11.1.3/KVM. A known
440 Hz, amplitude-11,000 VBAN stream (3,750 packets over 20 seconds) went
through the actual `ozma-node` listener on 127.0.0.1:6992 with an exact
loopback source ACL. QEMU's Pulse capture stream was bound to
`ozma-vban-mic-guest-proof.monitor`, the source name the libvirt provisioner
emits in `<input name='...monitor'/>`. A guest ALSA helper read 48,000 stereo
frames and reported peak 10,998 and RMS 7,537.59; its approximate
zero-crossing estimate was 415.0 Hz. Capture exited successfully as
non-silent. This proves guest signal capture, but not frequency fidelity.

The direct-QEMU run did **not** exercise libvirt XML injection or the
`ozma-softnode` supervisor lifecycle end to end. No user VM was used. The
system libvirt name listing showed existing domains, none of which were
started, modified, or stopped. The disposable guest used a read-only ISO and
temporary state under `/dev/shm/ozma-vban-guest-proof`; the ISO hash stayed
unchanged. QEMU and `pw-cat` used the same `/run/user/1000/pulse/native`
server with `XDG_RUNTIME_DIR=/run/user/1000`. The detailed procedure and
limitations are recorded in
[`phase4-vban-mic-ingress-report.md`](phase4-vban-mic-ingress-report.md).


## 20. VM-local v4l2loopback capture provider (2026-12-03)

The Linux VM profile now accepts explicit `--capture-provider virtual` with
`--vnc-host`/`--vnc-port`. `--vnc-width`/`--vnc-height`/`--vnc-fps` configure
the VNC feeder; optional `--virtual-capture-device-number` pins the loopback
index and `--virtual-capture-card-label` selects the label prefix. The
`VirtualCaptureProvider` starts one managed v4l2loopback + ffmpeg lifecycle
before discovery, keeps it alive for the node's capture consumers, and
registers V4L2 readers that reuse that active device rather than starting
duplicate feeders. Shutdown stops capture consumers before the provider
removes its owned loopback device. The node sets `capture_device` only from the
concrete `/dev/videoN` path returned by successful startup; missing endpoint,
tool, module, loopback creation, or ffmpeg startup yields no path and no local
capture fallback.

The `capture_device` registration field describes a path on the **controller
host** (`controller/state.py`), so this opt-in is useful only when the
controller and node share the same `/dev` device namespace. The softnode
supervisor exposes `--virtual-capture-device VM=VIDEO_NUMBER`, which selects
only the mapped child and pins a unique number. It forwards that child's
discovered VNC endpoint and provider flags; GPU passthrough and missing-VNC
cases stay on their existing paths. A target node that does not advertise
`--virtual-capture-device-number` receives a warning/rejection and never gets
the `virtual` provider value. A live packaged supervisor run remains
unvalidated.
Live device startup was intentionally not attempted in this environment:
existing `/dev/video0`, `/dev/video1`, `/dev/video10`, and `/dev/video11` were
present, the v4l2loopback module was loaded, and `v4l2loopback-ctl` was absent.
No existing device or module state was changed. Fake-runner tests exercise the
managed lifecycle, rollback, repeated reader opens, configuration, and exact
registration path behavior.
