# Ozma native Display receiver

One receiver handles controller-selected Display definitions, partial updates,
definition replacements and D-pad interactions. It uses `ozma-display-protocol`
(`DisplayMessage`, `DisplaySession`) and `ozma-display-definition` from the
parent checkout. Rust draws 1280×720 opaque ARGB pixels and handles D-pad focus and
actions. The X11 development window and VIDAA target use the same model and
renderer. No browser, HTML or WebAssembly is involved in the native UI.

### Accessible presentation

`OZMA_HIGH_CONTRAST=1` requests black panels, white text and yellow focus.
`OZMA_LARGE_TEXT=1` enlarges text within existing bounds. Long labels still
fit to available width. `OZMA_REDUCED_MOTION=1` suppresses animated feedback.
Tab advances through available controls, including explicit Apply and Cancel
in adjustments. Desktop Shift+Tab reverses direction; OK selects.

Optionally set `OZMA_ACCESSIBILITY_SOCKET` to the canonical absolute path of an
existing same-user Unix datagram listener in a private directory. The trusted
launcher provides this listener. The receiver emits best-effort, deduplicated
version-1 JSON snapshots with focus, roles, static labels, numeric readings,
scan commands and outcomes. Treat those readings as private. Pairing codes,
bound text, action payloads and media artwork are excluded. This is a one-way
semantic feed; the operating system speech adapter is supplied by the host.

This is a standalone Cargo workspace to keep the TV build independent of the
desktop/controller dependency graph. The font is Lato Bold, distributed with
its [OFL notice](assets/copyright). Build from this directory.

```sh
cargo test --locked
cargo build --locked
target/debug/ozma-appliance-native --display ws://127.0.0.1:7391/ lounge
target/debug/ozma-appliance-native --connect https://your-ozma-host.example.org
target/debug/ozma-appliance-native --capabilities
OZMA_WIDGET_ASSET_DIR=examples target/debug/ozma-appliance-native --preview examples/rich.json > target/preview.ppm
xvfb-run -a -s '-screen 0 1280x720x24' ../.venv/bin/python check_window.py
```

The last command requires the controller dependencies, Python 3.11+ with
`websockets`, `aiohttp`, XTest, ImageMagick `import` and Tesseract. It starts the existing
`ScreenWebSocketServer` and `ScreenManager` on loopback, renders `panel-status`,
changes a single field, replaces the layout with a library view, and verifies
the button ID and bound value received by the controller. A second connection
negotiates a scene, checks actual pixels after a late PNG and removes it via
an incremental commit. Arrows move through
actions in layout order, OK activates, Back exits. Disconnection clears controls.

`--display` is the general screen socket. See [registration](TRANSPORT.md) for
WSS and private token provisioning. `--connect` uses the paired trial endpoint.
The preview file supplies a canonical definition and example values only.
The renderer supports nested rows/columns/grids, positioned `widgets`, labels,
text, scalar metrics, units, bar and gauge levels and action controls. Other
metric widgets fall back to scalar text. Layouts are limited to 64 cards and
12 nesting levels. Actions requiring confirmation are disabled.
The trial uses layout-local `enabled_when` equality/list checks and typed
`{field}` substitutions in top-level `params`. The owner still authorizes each
operation. These hints do not change the SDK or make UI visibility a grant.

The live owner remains the [paired Ozma service](../web/display/appliances/README.md).
Use a dedicated remote grant; the paired touch peer can run in Firefox. Keep
pairing codes off logs and screenshots. A live timer is shared with all
admitted peers, so reserve it before testing.

## Read-only publication on a paired service

From the runtime root on a service host with the publisher installed, use the
same grants database as the paired service. Only the current approved native
remote receives the presentation. Browser clients retain their timer. The
server rejects interactions during publication, including taps on visible
buttons. Clear or expiry restores the timer. Updates preserve the deadline.

```sh
python -m controller.appliance_publish --grants /data/grants.db publish --seconds 120 < ozma-appliance-native/examples/rich.json
echo '{"load":42}' | python -m controller.appliance_publish --grants /data/grants.db update
python -m controller.appliance_publish --grants /data/grants.db clear
```

The deployment archive must include `controller/appliance_publish.py` alongside
`controller/appliance_timer.py`. No public publish endpoint is exposed.

## Presentation paths

See [local navigation](NAVIGATION.md) for controller-defined pages and
[responsiveness](RESPONSIVENESS.md) for measurements and benchmarks.

* **Widgets:** `layout.widget_ir` may contain a validated `WidgetIR` or array;
  the shared translator converts it to a screen layout. Use `examples/rich.json`
  for theme tokens, thresholds, font size and tracking, an arc gauge, a filled
  sparkline and a PNG. Samples expire by time and generation. `asset://` names
  resolve only under `OZMA_WIDGET_ASSET_DIR`, with a 16-entry cache, 1 MiB
  encoded and 262,144 decoded pixels per image. No network image downloads.
* **Scene:** the WebSocket profile supports flat PNG placements and the native
  QUIC client can composite images over decoded video. See [transport](TRANSPORT.md).
* **Local playback:** `--media FILE` uses FFmpeg helpers, not arbitrary URLs
  received over the network. See [requirements and tests](MEDIA.md).
* **Desktop KVMA:** `cargo build --features kvma` enables [view, audio and
  explicit control](KVMA.md) with an authorized QUIC session. The default
  receiver needs none of the desktop capture dependencies.
* **Portable KVMA:** `OZMA_PORTABLE_KVMA=1 bash package.sh https://your-ozma-host.example.org`
  includes a [direct QUIC viewer](KVMA-PORTABLE.md) with FFmpeg H.264 and
  optional keyboard input. The manifest still launches Display pairing. Invoke
  `--kvma` separately with a private offer and trusted node certificate.
* **Inputs:** X11 pointer clicks and [Linux framebuffer touch](FRAMEBUFFER.md)
  activate the topmost card at the selected point. VIDAA uses the D-pad.

## VIDAA build

```sh
rustup target add armv7-unknown-linux-gnueabihf
ALVIDAA_DIR=/path/to/alvidaa bash package.sh wss://screens.example.org/ws lounge
```

Requires Zig (`ZIG` or PATH) and the ARM hard-float Linux cross compiler.
See [VIDAA ABI](VIDAA.md) and [transport](TRANSPORT.md). The optional `ALVIDAA_DIR`
selects the local alvidaa native package validator. For the paired trial use
the bare HTTPS origin as the only argument. The output is
`target/ozma-armv7.tar.gz`. The manifest asks a compatible native supervisor
to run as the UI user. This build does not install a supervisor, modify stock
Home, or change the Browser registry. The ARMv7 application cannot load the
TV's 64-bit ONNX library. No microphone or inference runtime is loaded.
