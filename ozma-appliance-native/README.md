# Ozma native Display receiver

One receiver handles controller-selected Display definitions, partial updates,
definition replacements and D-pad interactions. It uses `ozma-display-protocol`
(`DisplayMessage`, `DisplaySession`) and `ozma-display-definition` from the
parent checkout. Rust draws 1280×720 opaque ARGB pixels and handles D-pad focus and
actions. The X11 development window and VIDAA target use the same model and
renderer. No browser, HTML or WebAssembly is involved in the native UI.

This is a standalone Cargo workspace to keep the TV build independent of the
desktop/controller dependency graph. The font is Lato Bold, distributed with
its [OFL notice](assets/copyright). Build from this directory.

```sh
cargo test --locked
cargo build --locked
target/debug/ozma-appliance-native --display ws://127.0.0.1:7391/ lounge
target/debug/ozma-appliance-native --connect https://your-ozma-host.example.org
target/debug/ozma-appliance-native --preview examples/studio.json > target/preview.ppm
xvfb-run -a -s '-screen 0 1280x720x24' ../.venv/bin/python check_window.py
```

The last command requires the controller dependencies, Python 3.11+ with
`websockets`, XTest, ImageMagick `import` and Tesseract. It starts the existing
`ScreenWebSocketServer` and `ScreenManager` on loopback, renders `panel-status`,
changes a single field, replaces the layout with a library view, and verifies
the button ID and bound value received by the controller. Arrows move through
actions in layout order, OK activates, Back exits. Disconnection clears controls.

`--display` is the general screen socket. See [registration](TRANSPORT.md) for
WSS and private token provisioning. `--connect` uses the paired trial endpoint.
The preview file supplies a canonical definition and example values only.
The renderer supports nested rows/columns/grids, positioned `widgets`, labels,
text, scalar metrics, units, bar and gauge levels and action controls. Other
metric widgets fall back to scalar text. Layouts are limited to 64 cards and
12 nesting levels. Images, plots, video, remote desktop and scene compositing
are outside this renderer. Actions requiring confirmation are disabled.
The trial uses layout-local `enabled_when` equality/list checks and typed
`{field}` substitutions in top-level `params`. The owner still authorizes each
operation. These hints do not change the SDK or make UI visibility a grant.

The live owner remains the [paired Ozma service](../web/display/appliances/README.md).
Use a dedicated remote grant; the paired touch peer can run in Firefox. Keep
pairing codes off logs and screenshots. A live timer is shared with all
admitted peers, so reserve it before testing.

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
