# Ozma native appliance client

The first [appliance plan](../docs/appliance-endpoints-plan.md) surface is the
room timer. Rust draws 1280×720 opaque ARGB pixels and handles D-pad focus and
actions. The X11 development window and VIDAA target use the same model and
renderer. No browser, HTML or WebAssembly is involved in the native UI.

This is a standalone Cargo workspace to keep the TV build independent of the
desktop/controller dependency graph. The font is Lato Bold, distributed with
its [OFL notice](assets/copyright). Build from this directory.

```sh
cargo test --locked
cargo build --locked
target/debug/ozma-appliance-native --demo
target/debug/ozma-appliance-native --connect https://your-ozma-host.example.org
target/debug/ozma-appliance-native --preview > target/preview.ppm
xvfb-run -a -s '-screen 0 1280x720x24' python3 check_window.py
```

The last command requires XTest, ImageMagick `import` and Tesseract. It uses
an isolated X server, reads back the actual rendered window, and tests Enter,
Right, Enter and Escape. The demo runs a local countdown. Arrows change focus,
OK activates, Back exits. Pairing and disconnected screens disable actions.

The live owner remains the [paired Ozma service](../web/display/appliances/README.md).
Use a dedicated remote grant; the paired touch peer can run in Firefox. Keep
pairing codes off logs and screenshots. A live timer is shared with all
admitted peers, so reserve it before testing.

## VIDAA build

```sh
rustup target add armv7-unknown-linux-gnueabihf
ALVIDAA_DIR=/path/to/alvidaa bash package.sh https://your-ozma-host.example.org
```

Requires Zig (`ZIG` or PATH) and the ARM hard-float Linux cross compiler.
See [VIDAA ABI](VIDAA.md) and [transport](TRANSPORT.md). The optional `ALVIDAA_DIR`
selects the local alvidaa native package validator. The output is
`target/ozma-armv7.tar.gz`. The manifest asks a compatible native supervisor
to run as the UI user. This build does not install a supervisor, modify stock
Home, or change the Browser registry. The ARMv7 application cannot load the
TV's 64-bit ONNX library. No microphone or inference runtime is loaded.
