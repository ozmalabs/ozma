# ozma-agent — deprecated

**Do not add features here.** This binary is the legacy desktop-agent skeleton
and is frozen (bug fixes only). Desktop seats are moving to
`ozma-node --profile desktop`; see
[`docs/desktop-profile.md`](../docs/desktop-profile.md) and
[`docs/rust-reconciliation-plan.md`](../docs/rust-reconciliation-plan.md) for operation-specific cutover checks.

The current `capture.rs` still only logs a tick and `mesh.rs` is a TODO. The
binary keeps its five tasks (API, capture, metrics, mesh, registration) alive so
packaging/tests do not break, but it does not provide a real desktop media path.

## What `ozma-node --profile desktop` already covers

- PipeWire video capture with a configurable `Video/Source` target.
- `uinput`-first input on Linux with QMP only when configured, then HID gadget,
  then a recording-only fallback that never claims injection; non-Linux desktop
  sinks (`WindowsSendInputSink` / `MacOsCgEventSink` in
  `ozma-input/src/desktop_nonlinux.rs`) wired via `SinkKind::SendInput` in
  `ozma-node`.
- Desktop compatibility controls for X11 (`xrandr`/`cvt`, `xclip`/`xsel`,
  `feh`/`xwallpaper`) and Wayland (`wlr-randr`, `wl-copy`/`wl-paste`, `swaybg`).
- RPA element targeting via `POST /api/v1/rpa/click_element` and
  `click_element` inside `POST /api/v1/rpa/script`.
- PipeWire audio capture target (`default`, named object/node, or existing sink
  monitor), `--audio-router pipewire|pulseaudio` for `/audio/*`, and opt-in
  `--desktop-audio-provision` for per-seat `ozma-desktop-<seat>` null sinks.
- Opt-in XDG Portal ScreenCast restore-token persistence
  (`--portal-restore-token-file`, atomic `0600` `RestoreTokenStore`) and
  `PortalFdHandoff` / `PipeWireCapture::open_fd` plumbing.
- Opt-in Connect registration, heartbeat, and WireGuard relay client
  (`--connect-url` / `--connect-token`, `ConnectRelayClient`).
- `/health`, `/status`, `/node/status`, `/snapshot`, `/display/snapshot`,
  `/display/info`, `/api/v1/connection`, `/api/v1/capabilities`,
  `/agent/metrics`, `/ui/hints`.
- Real registration capabilities (`capture`, `encode`, `input`, `display`,
  `capture_device`) from providers that actually started.

## Remaining parity items before deletion

These are the gaps that still block deleting this crate. Each needs either a
real provider or a documented product decision:

1. **Portal ScreenCast live consent validation.** `ozma-node` now runs the
   portal `CreateSession`/`SelectSources`/`Start`/`OpenPipeWireRemote`
   handshake, supports `PortalFdHandoff` / `PipeWireCapture::open_fd` plumbing,
   and persists returned restore tokens when `--portal-restore-token-file` is
   set (while `--portal-restore-token` accepts an explicit token). Live
   compositor consent/fd validation remains env-gated (`OZMA_PORTAL_TEST=1`).
2. **X11 live validation.** The real ffmpeg `x11grab` provider is wired through
   `--capture-provider x11 --x11-display`, but CI uses fake children and the
   checked-in real test is `#[ignore]`d (`OZMA_X11_TEST=1`).
3. **Desktop audio sink live validation.** `--desktop-audio-provision` now
   wires `DesktopAudioProvisioner` into `ozma-node --profile desktop` to
   create/reuse `ozma-desktop-<seat>` null sinks via `pactl` and unload
   node-created modules on shutdown. CI tests use an injected fake command
   runner rather than a live PulseAudio/PipeWire daemon.
4. **`GET /audio/nodes` and `POST /audio/sweep`.** The Rust desktop profile now
   exposes a bounded read-only audio graph snapshot and a bearer-guarded
   generated-sweep measurement through the configured PipeWire/PulseAudio
   router. The routes return typed `503` responses when no router is configured;
   fake-runner coverage is in `ozma-node` and live-server validation remains
   host-gated.
5. **Multiseat.** The Python agent has `multiseat/` seat assignment and device
   ownership. [`ozma-multiseat`](../ozma-multiseat) now includes display/input
   backends, hub grouping, seat plans, per-seat `ozma-node` argv, real-process
   `ProcessLauncher` supervisor tests, and status reporting, while
   `ozma-node` reports persisted seat plans via `--multiseat --seats-file`.
   See [`docs/multiseat-rust.md`](../docs/multiseat-rust.md).
6. **Tray, installer, and service integration.** The Python/Rust legacy agent
   owns tray UI, Windows/Linux installers, service units, and update hooks. The
   node is a daemon; packaging parity is not complete.
7. **Windows and macOS capture/input live validation.** `ozma-input/src/desktop_nonlinux.rs`
   now provides `WindowsSendInputSink` (`SendInput`) and `MacOsCgEventSink`
   (`CGEvent`) wired into `ozma-node` (`SinkKind::SendInput`), and
   `ozma-node` wires `WindowsDisplayProvider` / `MacOsDisplayProvider` capture
   selection (`cargo test -p ozma-input --offline`: 87 passed, 1 ignored). Live
   Windows/macOS host validation remains external to Linux CI.
8. **Mesh/Connect relay live validation.** `ozma-node` now wires opt-in
   `ConnectRelayClient` (`--connect-url` / `--connect-token`) for registration,
   heartbeat, metrics push, mesh peer fetch, and WireGuard relay setup, tested
   against a mock Connect server. Live Connect/relay validation remains
   external.
9. **Agent-shaped response fields.** The Python desktop node's `/status` returned
   `{name, audio_sink, screen}` and `/snapshot` returned a bare JPEG/503. The Rust
   `/status` aliases the richer `/api/v1/connection` document; verify no
   controller consumer requires the old exact keys.
10. **UI hints / accessibility.** `/ui/hints` and `/ui/scene` now project
    `BrowserSceneHub`, opt-in Linux AT-SPI2 (`--ui-accessibility`), visual
    detection (`--ui-vision`), and CDP (`--ui-cdp-endpoint`) scenes; Windows
    and macOS accessibility adapters remain unimplemented.
11. **Screen-capture HLS/MJPEG shape.** The Python agent exposed an MJPEG/HLS
    screen-capture backend. The node's `/display/mjpeg` is a typed 501; HLS is a
    separate opt-in pipeline over the same capture registry.

Delete this crate only after items 1–3 and 9 have automated coverage (or an
explicit product decision to drop them) and `docs/parity-matrix.md` no longer
lists an `ozma-agent`-only behavior.
