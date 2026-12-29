# Ozma on Hisense MTK9655 (Lane 4 standalone)

The `vidaa` backend uses Rust 2021 and `libc`. It needs no C shim, vendor SDK,
link-time DirectFB library or browser. Build from this crate:

```sh
cargo test --no-default-features --features vidaa
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc \
  cargo build --release --target armv7-unknown-linux-gnueabihf --no-default-features --features vidaa
readelf -l -d -V target/armv7-unknown-linux-gnueabihf/release/ozma-appliance-native
```

The generic GCC link above requires `GLIBC_2.34`, too new for the observed
65U7SAU (`/lib/ld-linux-armhf.so.3` → `ld-2.31.so`). Use `package.sh` with
Zig on PATH or set `ZIG` to its absolute path. `arm-link.sh` targets glibc
2.31 and the package checks the final ELF version requirements. The observed
SystemUI library is `/basic/lib/directfb/libdirectfb-1.4.so.0.2.0`; verify the
supervisor supplies this search directory and matching SONAME. Host tests do
not verify the vendor ABI.

## Standalone local dashboard

`bash package.sh --node` builds `target/ozma-node-home-armv7.tar.gz` with
the same `--local` launch and an optional fifth Home entry, Queen / Shared
timer. Down twice and OK opens the existing paired transport to the fixed
lounge origin `https://ozma-tv.hrdwrbob.net`. Back drops its channels and
returns to the local model. The pairing grant is session-only. The local
timer remains separate and counts by monotonic deadline. `--check-queen`
requests a pending pairing and returns after presenting the prompt; it does
not approve a role. Neither mode implements a controller node listener.
Use `bash package.sh --local` for the network-free fallback.

`ozma-appliance-native --local` runs entirely in the foreground without
pairing or a controller. The `vidaa`-only build above omits network features.
Use the D-pad to open Timer, Hardware, OzmaVideo or Preferences. Back returns
to the launcher; Back at the launcher or Home exits. Timer keeps counting
across pages (60-minute maximum, visual expiry, discarded on exit). OK in
Preferences cycles the step through 1, 5 and 10 minutes. Provide a private,
writable app HOME for `.ozma-timer-minutes`; failed saves are session-only.
The read-only Television interface reads Linux uptime and available memory
every five seconds and GPU and virtual framebuffer information at launch.
Unavailable fields do not require raising privileges. The local
action handler only receives events from the built-in layout. No SSH or
root access is needed by the app itself. This mode has no background service,
autostart, or integration with the paired timer.

The launcher uses the dependency-free OzmaVideo `live.rs` and `tiles.rs`
snapshot from `ov-runtime/ozma/ozma-video/src` (29 December 2026, AGPL-3.0-only).
Those sources were uncommitted in a separate checkout. Preserve the appliance
extension to `tiles.rs` when refreshing: `LocalTiles` retains native pixels
and scans only tiles intersecting canvas damage. Local byte counts estimate
equivalent OVO1 seeds. No packets are allocated for local presentation.
Normal wire encoding retains residual selection.
The first update covers all 1280×720 pixels. The union of changed 128-pixel
tiles clipped to canvas damage drives presentation using shared source pixels;
there is no loopback decode. The OzmaVideo page displays previous operation
counts and bytes, not network traffic or media playback. This adds CPU and
memory costs; no 120 fps performance claim. Test with `cargo test --workspace
--locked --no-default-features --features vidaa`.

`bash package.sh --local` produces `target/ozma-home-armv7.tar.gz` with
ID `ozma-home`, `runAs: ui`, Home SIGTERM and `--local` as the only argument.
Set `ALVIDAA_DIR` to the validator checkout. Packaging does not install it.
For a foreground diagnostic run the executable with `--check-local` instead.
It visits the four views, changes the timer step in memory, starts a timer
and exits via Back. It never injects device input or opens the preference
file. External input interrupts the check. `encode_us` covers pixel conversion,
tile encoding and region selection, excluding canvas drawing and EGL.

For a two-process restart test, run `--check-local-storage write` followed
by `--check-local-storage read` in the same disposable writable HOME. The
first process expects `.ozma-step-check` to be absent, navigates Preferences
and saves five minutes there. The second requires that value and starts the
timer. Both exit through Back. The harness owns cleanup of this diagnostic
file; neither mode touches the regular `.ozma-timer-minutes` preference.

During an observed `--local` trial, `OZMA_DFB_STATS=1` logs mapped VIDAA
navigation actions and presented page names. Scripted navigation bypasses
the remote reader. On Q0618 the physical sequence Right, OK, Back, Down, OK,
Back, Back opened Hardware and Preferences and returned cleanly to the
previous screen. No input grab is used. Home and standby remain unqualified.

## Runtime contract

The [Mali EGL presenter](ACCELERATION.md) is tried first. Use
`OZMA_PRESENTER=cpu` for synchronized software presentation. Test with
`--check-remote` to show a local two-button layout for up to 30 seconds.
Left/Right change focus, Back exits, and no action is transmitted. The
evdev measurement uses EVIOCSCLOCKID on the app's own descriptors. When
unavailable, only dispatch latency is reported. On EGL the historical
`*_to_flip_us` metrics end at swap return. No key codes are logged.

* Run as one foreground standalone app under the existing supervisor (`runAs: ui`),
  with its hardware groups, library search paths and access to Fusion session 0,
  layer 1, graphics buffers and readable remote devices. The installed runtime
  must resolve `libdirectfb-1.4.so.0` and its dependencies and implement the
  documented ARM32 interface slots. A different ABI can crash the process.
* DirectFB joins as a slave with `no-init-layer` and `no-sighandler`. Initialization
  fails if any required option fails. Only DirectFB manages Fusion. The backend
  creates a 1920×1080 ARGB window at the origin, checks the returned surface,
  expands exactly 1280×720 native `0xFFRRGGBB` words by nearest neighbor with
  pitch-aware writes, and flips with sync. Present once before polling. Focus
  request is best effort. Full-frame CPU uploads and sync can limit frame rate.
* MTK9655 can leave key delivery with the launcher. Input uses nonblocking,
  read-only `/dev/input/event0` through `event31` without grabbing. At least one
  device advertising Up, Down and Enter/KPEnter/OK/Select must exist at open.
  Rescans run every two seconds. Arrows repeat; confirmation, Back/Esc/Backspace
  and Home/Homepage/Exit act on press. Identical codes from different devices
  within 80 ms are suppressed. System services can still see keys, including the
  supervisor's double-Home shortcut. No keys are logged or persisted.
* Poll regularly and drop the window promptly on Quit or error. Window close,
  destruction, focus loss, Home/Exit and SIGTERM/SIGINT request Quit; Back returns
  `Key::Back` for the caller to handle. Signals set a flag; a blocked native call
  can delay exit. One window owns the process signal handlers and restores them
  on drop. Normal teardown releases child interfaces, hides and destroys the
  app window if still present, and releases the layer and connection. No launcher
  replacement, service changes, input grabs or direct Fusion device access.

## ABI references

Consulted alvidaa revision `e7da0d098f9789177bde8f95681639ee9e98e1ab`, under
`backends/directfb-launcher/`: `dfb_abi/include/directfb.h` for slot indices,
60-byte window description and 84-byte event union; `examples/native-app-starter/`
README and `main.c` for the 100U7SAU input limitation, window geometry and
standalone lifecycle. This backend implements the subset directly in Rust.
