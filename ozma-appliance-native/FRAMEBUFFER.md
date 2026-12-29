# Linux framebuffer appliance

Build from `ozma-appliance-native` with `cargo build --release --no-default-features --features framebuffer,network`. Use the normal `--connect` or `--display` arguments from the README. `--preview` bypasses the window entirely.

Set these environment variables in the appliance service. Example paths are placeholders; use the actual device paths assigned to the appliance.

```sh
export OZMA_FB_DEVICE=/dev/fb0
export OZMA_TOUCH_DEVICE=/dev/input/by-path/platform-panel-event
export OZMA_KEYPAD_DEVICE=/dev/input/by-path/platform-keypad-event
export OZMA_FB_ROTATION=90
```

The display and at least one input are required. Omit unused input variables. Set both input variables to the same absolute path for a combined device. Stable udev symlinks work. There is no device discovery, fallback, input grab or VT switch. Grant the service account read/write access to the selected framebuffer and read access only to the chosen evdev nodes. Other listeners still receive events. Use a dedicated panel with no competing console or compositor.

## Display and touch coordinates

The backend stretches the opaque 1280×720 ARGB canvas to the visible screen using nearest-neighbor sampling. A different aspect ratio distorts the picture. `OZMA_FB_ROTATION` rotates the picture clockwise by 0 (default), 90, 180 or 270 degrees. Touch axes must correspond to the unrotated framebuffer, increasing right and down. Touch uses the same inverse rotation and scaling as rendering. Key directions remain logical.

* Linux fbdev major 29, packed truecolor, native-endian RGB565/BGR565 or XRGB/ARGB/XBGR/ABGR8888. Requires an unrotated kernel mode with readable and writable positioned I/O. Each dimension is limited to 8192. Row padding and offscreen pages are left alone.
* The current visible pixels are saved in RAM at startup (width × height × bytes per pixel). Normal Rust cleanup attempts to restore them if the layout still matches, including after a partial write failure. A mode change, crash, abort, signal termination or device failure can prevent restoration. Avoid concurrent mode changes. No modesetting, page flipping or vsync; tearing is possible.
* Linux evdev major 13. Touch requires `ABS_X`, `ABS_Y` and `BTN_TOUCH`. Axis limits and initial positions come from `EVIOCGABS`. A press emits one action at `SYN_REPORT`; movement and release do not activate controls. Multitouch-only devices, gestures and independent axis calibration are unsupported. Input overflow (`SYN_DROPPED`) or disconnect ends the session; restart to reopen devices.
* Keypad: arrows navigate and may repeat. Enter, keypad Enter, OK or Select activate. Esc, Backspace or Back go back. Q or Exit quits. Releases and other keys are ignored.

## Synthetic tests

```sh
cargo test --offline --locked --no-default-features --features framebuffer framebuffer::tests
```

These tests exercise layout validation, pixel packing, padded rows, rotation, touch reports and key mapping in memory. They do not open devices or connect to a server. Driver compatibility, real panel alignment, restoration and presentation speed require separate hardware verification.
