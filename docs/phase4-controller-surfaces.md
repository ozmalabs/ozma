# Phase 4 — controller-only node surfaces

Status: RPA, local Restic backup, Bluetooth, an opt-in serial/UART console, and
scene-backed `/ui/windows` hints have real, honest subsets; remaining
controller-only surfaces stay **typed stubs**. No stub returns a fabricated
success, empty buffer, or fake image, and RPA actions report only input and text
they actually produced.

This document covers the Rust `ozma-node` side of the controller-only proxies
(`/rpa/*`, `/backup/*`, `/ui/windows`, `/serial/*`, `/buses/*`, `/thermal/*`,
`/rgb/*`, plus `/current`) and the controller behaviour that preserves typed
results.

The controller's local broadcast/OBS routes are also scope-guarded: status,
scene/source inventory use `SCOPE_READ`; scene changes, transitions, recording,
streaming, and audio controls use `SCOPE_WRITE`.

The controller's stream-router routes follow the same contract: route inventory
uses `SCOPE_READ`; creating, deleting, starting, and stopping routes use
`SCOPE_WRITE`.

Controller agent tooling follows the same scope contract: `GET /api/v1/agent/tool-schema`
and `GET /api/v1/vision/providers` require `SCOPE_READ`, while
`POST /api/v1/agent/control` requires `SCOPE_WRITE`; pending-action approval and
configuration retain their existing read/write/admin scopes.

Visual test and TestBench inventory/results reads require `SCOPE_READ`; starting,
loading, aborting, or running visual/TestBench jobs requires `SCOPE_WRITE`.
These routes preserve the runner's unavailable and validation responses.

Controller management reads for notifications, replay status, ITSM status, and
scheduler rules require `SCOPE_READ`; notification tests/mark-read, replay
saves, and scheduler rule deletion require `SCOPE_WRITE`. Agent job result
callbacks remain dedicated telemetry paths.

Provisioning inventory and status reads require controller `SCOPE_READ`; bay and
profile changes, job creation/completion, and directory synchronization require
`SCOPE_WRITE`.

Guacamole status, deployment, connection, and user-list reads require
`SCOPE_READ`; deployment/teardown and user creation require `SCOPE_WRITE`.

Local capture inventory, MJPEG, OCR, text, and resolution reads require
`SCOPE_READ`; capture EDID changes require `SCOPE_WRITE`. These routes expose
the configured capture manager only and preserve its unavailable-source errors.

Controller device-metrics reads and queries (`GET /api/v1/metrics*` and
`POST /api/v1/metrics/query`) require `SCOPE_READ`; metric push requires
`SCOPE_WRITE`.

Controller screen-reader capture and programmable-keyboard/layout reads require
`SCOPE_READ`; `/api/v1/paste/key` is a `SCOPE_WRITE` input mutation.

OCR trigger inventory and vision detection are read operations and require
`SCOPE_READ`, including the POST vision request because it only analyzes a
captured frame and does not change controller state.

Camera inventory, snapshots, access logs, and advice reads require `SCOPE_READ`;
camera creation, privacy/capture controls, advice application, and WHIP ingest
mutations require `SCOPE_WRITE`.

Controller terminal session listing requires `SCOPE_READ`; terminal creation,
close, and resize require `SCOPE_WRITE`. The authenticated terminal WebSocket
keeps its existing connection-level authentication.

Description-pack, widget-pack, layout, and screen inventory reads require
`SCOPE_READ`; selecting/installing packs, changing widget options/themes,
removing packs, and changing screen templates require `SCOPE_WRITE`.
`POST /api/v1/descriptions/describe` is a read-only description query and uses
`SCOPE_READ` despite its POST method.

The controller-local Bluetooth migration helpers are also scope-guarded:
device discovery and pair-key listing/export require `SCOPE_READ`, while
discovery actions, pairing, connection changes, key import, and pushing keys to
a node require `SCOPE_WRITE`.

The controller routing-graph snapshots (`/api/v1/graph`, `/graph/devices`,
`/graph/devices/{id}`, and `/graph/links`) require `SCOPE_READ`; they are
observational views and do not mutate the graph.

Controller control-surface inventory (`GET /api/v1/controls`) requires
`SCOPE_READ`; action and hotkey execution require `SCOPE_WRITE`.

Wi-Fi audio status and KDE Connect device inventory require `SCOPE_READ`.
KDE Connect ping, phone finding, and media actions require `SCOPE_WRITE`.

Connect status remains an auth-exempt health document; feature checks require
`SCOPE_READ`, and Connect login/logout require `SCOPE_WRITE`. Connect webhook
listing/testing remains read/write scoped separately.

## Decisions

| Surface | Controller consumer | Decision | Exact provider gap |
|---|---|---|---|
| `GET /api/v1/nodes`, `/api/v1/nodes/{id}`, and `/api/v1/seats` | Controller fleet inventory and seat grouping | **Implemented (read-scoped)** | Fleet/node discovery and persisted seat grouping require controller `SCOPE_READ`; registration and heartbeat remain exempt telemetry paths. Responses never include node bearer tokens. |
| `GET /api/v1/users/me` | Controller identity document | **Implemented (authenticated, read-scoped)** | Authenticated callers need `SCOPE_READ`; auth-disabled mode still returns the anonymous dashboard identity. |
| `/api/v1/security/{status,pending}` and `/security/{approve,revoke}` | Controller mesh pairing administration | **Implemented (scope-guarded)** | Security status and pending-pairing reads require `SCOPE_READ`; certificate approval and revocation require `SCOPE_WRITE`. |
| `GET /api/v1/nodes/{id}/pd/state` | `controller/api.py::node_pd_state` | **Implemented (read-scoped proxy)** | Proxies the node's `/pd/state` status verbatim, including unknown (`null`) telemetry and an unconfigured/missing-port response. The controller forwards the registered per-node bearer token; no direct node credentials are exposed to the caller. |
| `/api/v1/rpa/type` | `controller/api.py::_node_rpa_proxy` (`/api/v1/nodes/{id}/rpa/type`) | **Implemented** | Uses the same `SharedSink` and keyboard-layout mapping as `/input/type`. Replies 503 `input-unavailable` when no sink is configured. |
| `/api/v1/rpa/key` | `controller/api.py::_node_rpa_proxy` (`/api/v1/nodes/{id}/rpa/key`) | **Implemented** | Named keys, printable characters, the Python node's integer `modifier` bitmask, `modifiers` names, and the `keys` hotkey form all dispatch HID events through the sink. |
| `/api/v1/rpa/click` (coordinate) | `controller/api.py::_node_rpa_proxy` (`/api/v1/nodes/{id}/rpa/click`) | **Implemented** | Pixel coordinates are scaled using known display dimensions and sent through the validated mouse input sink; element targeting is not inferred. |
| `/api/v1/rpa/click_text` | `controller/api.py::node_rpa_click_text` | **Implemented (Tesseract)** | Matches case-insensitive text in measured line boxes and clicks the box center; returns `clicked:false` if no match is present. |
| `/api/v1/rpa/click_element` | `controller/api.py::node_rpa_click_element` | **Implemented (write-scoped proxy)** | Forwards the JSON selector to the node, which matches a visible scene element by id/label or uses OCR line regions when no scene is available. Typed node errors pass through; malformed or non-object JSON is rejected locally. |
| `/api/v1/rpa/script` | `controller/api.py::node_rpa_script` | **Implemented (bounded subset)** | Executes `key`, `type`, `click`, `click_text`, `click_element`, `wait`, `wait_for_text`, `wait_for_any_text`, `screenshot`, `ocr`, and `set_boot_usb`; 64-command/16 KiB/1024-character limits, 60-second cumulative wait cap; controller timeout is 85 seconds. Filesystem writes and arbitrary scripts are excluded. |
| `/api/v1/rpa/enter_bios` | `controller/api.py::node_rpa_enter_bios` | **Implemented (bounded detection)** | Repeats a validated key for up to 60 seconds and detects common setup markers with Tesseract or configured bitmap/pixel/contrast marker fallback; this does not add bitmap BIOS text regions to general OCR routes. |
| `/api/v1/rpa/wait_for_text` | `controller/api.py::node_rpa_wait_for_text` | **Implemented (Tesseract)** | Bounded case-insensitive substring polling over captured frames; the controller allows 65 seconds for the node's maximum 60-second wait. Bitmap BIOS OCR remains unsupported. |
| `/api/v1/rpa/wait_for_any_text` | `controller/api.py::node_rpa_wait_for_any_text` | **Implemented (Tesseract)** | Bounded list of case-insensitive candidates over captured frames; controller allows 65 seconds for the node's maximum 60-second wait. |
| `/api/v1/rpa/screen` | `controller/api.py::node_rpa_screen` | **Implemented (Tesseract)** | Returns actual OCR text and frame metadata; optional `?regions=true` returns measured TSV line boxes. Supports `?console=`. Bitmap BIOS OCR remains unsupported. |
| `/api/v1/rpa/screenshot` (GET/POST) | `controller/api.py::node_rpa_screenshot` / `_proxy_node_raw` | **Implemented** | Both controller methods and optional `?console=` are forwarded to the node; both methods require `SCOPE_READ` and return the real JPEG from the selected capture source. Missing sources stay typed errors. |
| `/api/v1/rpa/ocr` (POST) | `controller/api.py::node_rpa_ocr` | **Implemented when tesseract exists** | Controller proxy requires `SCOPE_READ`, forwards optional `console` and `regions` query values, captures one real frame, and pipes it to the `tesseract` CLI. Without tesseract it returns 503 `rpa.ocr-unavailable`; it never invents text. |
| remaining unsupported `/api/v1/rpa/*` capabilities | `controller/api.py::_node_rpa_proxy` | **Typed stub** (501) | Unrestricted script execution and bitmap BIOS text OCR remain unsupported. Bounded scripts, `click_element`, Tesseract-confirmed setup entry with marker fallback, and OCR/HID `set_boot_usb` are implemented by `ozma-node`. |
| `/backup/{status,init,run,snapshots,restore,stats,verify,estimate}` and `DELETE /backup/snapshots/{id}` | `controller/api.py` backup proxy routes | **Implemented (opt-in, local only)** | Opt-in `--backup-repo` + `--backup-password-file` (0600) provider wrapping the local `restic` CLI. Sources and restore targets are explicit allow-lists; stats/verify/estimate are local restic operations; no cloud destination, app inventory, DB hooks, scheduling, or retention policy. See [`phase4-backup-report.md`](phase4-backup-report.md). |
| remaining `/backup/*` (`config`, `apps`, `apps/restore`, `onboarding`, cloud) | `controller/api.py` backup proxy routes | **Typed stub** (501) | Python `agent/backup.py` owns app inventory, cloud/S3/SFTP/REST destinations, scheduling, macOS Time Machine, and DB hooks. A restic repository cannot supply an OS app inventory, so the Rust node advertises and returns `backup.unsupported` for those sub-surfaces. |
| `/bluetooth/{status,devices,scan,pair,connect,disconnect,forget,power,trust,a2dp}` | `controller/api.py` node-scoped Bluetooth proxies | **Implemented (opt-in, guarded)** | Opt-in `--bluetooth` provider wrapping `bluetoothctl`. Explicit-address pair/connect/disconnect/forget/trust and A2DP selection, adapter power control, bounded scans with cleanup, and bounded device lists. Mutations require `SCOPE_WRITE`; reads require `SCOPE_READ`; typed Bluetooth errors pass through. Pair-key import/push remains separate from these node routes. See [`phase4-bluetooth-report.md`](phase4-bluetooth-report.md). |
| `/api/v1/connect/{status,peers,events,rotate}` | Rust mesh service; controller node-scoped Connect proxy | **Implemented (opt-in, guarded)** | Status, peers, and events require `SCOPE_READ`; key rotation requires `SCOPE_WRITE`, a ≤1 KiB JSON object with `confirm:true`, and optional `grace_secs` in 5–600. Typed `mesh.*` errors pass through. This exposes the existing node rotation operation; it does not imply full mesh or Connect cloud parity. |
| `/api/v1/automation/{run,status,cancel}` | Controller automation engine | **Scope-guarded** | Starting and cancelling background automation runs require `SCOPE_WRITE`; listing and inspecting run status require `SCOPE_READ`. Missing engines remain typed 503s and no run is reported as successful without an engine result. |
| Node seat metadata and activation (`/seats`, `/owner`, `/sharing`, `/activate`) | Controller node registry | **Implemented (scope-guarded)** | Seat, owner, and sharing reads require `SCOPE_READ`; activation requires `SCOPE_WRITE`. The controller returns registered metadata and does not claim guest-side seat lifecycle control. |
| Room correction (`/audio/room-correction/*`) | Controller audio/room-correction routes | **Implemented (scope-guarded)** | Device, profile, status, model, and phone-detection reads require `SCOPE_READ`; sweeps, playback, Connect contributions, profile writes/deletes, and measurement processing require `SCOPE_WRITE`. Node-backed sweeps and profiles preserve typed audio errors; local processing remains bounded and reports unavailable hardware explicitly. |
| Audio outputs (`/api/v1/audio/outputs`) | Controller audio target controls | **Implemented (scope-guarded)** | Listing requires `SCOPE_READ`; enabling and disabling output targets require `SCOPE_WRITE`. Unconfigured audio returns a typed 503 instead of claiming an output changed. |
| Codec management (`/api/v1/codecs`) | Controller codec manager | **Implemented (scope-guarded)** | Inventory and codec resolution are read operations requiring `SCOPE_READ`; configuration updates require `SCOPE_WRITE`. |
| `/buses/*` documented GET/POST operations | `controller/api.py::node_bus_surface` | **Implemented (allowlisted proxy)** | Forwards only explicit 1-Wire/I²C/SPI/GPIO/CAN/PMBus/IIO/PWM/DDC routes; GET requires `SCOPE_READ`, POST requires `SCOPE_WRITE`. Preserves typed `bus.*` errors, forwards query values, and bounds JSON bodies. Unknown bus paths/methods are rejected. See [`phase4-bus-protocols-report.md`](phase4-bus-protocols-report.md). |
| `/ui/scene` | `controller/api.py::node_ui_scene` → guarded `controller_compat::ui_scene` | **Partial (browser scene/OCR, pushed DOM snapshot, optional provider)** | Returns a physical scene as JSON, region hints, or a bounded wireframe (240×100 maximum); scenes retain at most 2,048 nodes. The bearer-guarded route forwards through the controller. Live `BrowserSceneHub` placements use captured viewport dimensions and fuse with Tesseract regions; guarded node `POST /api/v1/rpa/scene` and controller `POST /api/v1/nodes/{id}/rpa/scene` accept a `PhysicalScene` or CDP DOM snapshot and feed `/ui/hints` and `/ui/scene`; the controller proxy requires `SCOPE_WRITE` and limits the body to 2 MiB. Oversized serialized `PhysicalScene` trees receive typed 413 errors; CDP target lists are capped at 256 KiB, snapshot messages at 8 MiB, and converted scenes at 2,048 nodes. Native accessibility providers are opt-in through `--ui-accessibility`: AT-SPI2 on Linux, UI Automation on Windows, and Accessibility (AX) on macOS; heuristic vision and CDP are also opt-in desktop modes (`--ui-vision` or `--ui-cdp-endpoint`), and the modes are mutually exclusive. CDP requires an explicit debugging endpoint and viewport; no endpoint is discovered automatically. The vision detector rejects frames above 16,777,216 pixels, bounds candidate boxes at 8,192, and caps output at 2,048 nodes. Windows GNU cross-target `cargo check` for `ozma-node` passes; the macOS cross-check is not validated on this Linux host because the `ring` build requires Apple tooling. Live Windows/macOS UI Automation/AX behavior and privacy-permission handling still need target-host validation. |
| `/ui/windows` | Python desktop agent (`agent/ozma_desktop_agent.py:996`); controller `/api/v1/nodes/{id}/ui/windows` → node `/ui/windows` | **Implemented (active-scene subset, read-scoped proxy)** | Projects measured `Window`/`Dialog` scene nodes to the Python-compatible `windows` and `focused` fields. Adds `scope: active_scene`; it does not enumerate all OS windows or invent PID/process/class/minimized state. With no configured or pushed scene, returns `available:false`, empty windows, and null focus. Linux AT-SPI2, Windows UI Automation, macOS Accessibility (AX), vision/CDP providers, and pushed scenes can feed this projection; native adapters expose only their captured scene, not full OS window metadata. The controller requires `SCOPE_READ`. |
| `/api/v1/thermal/{status,zones,fans,profiles}` | `controller/api.py` node-scoped thermal proxies | **Implemented (read-only proxy)** | Forwards to the Rust node's authenticated `/api/v1/thermal/{status,zones,fans,profiles}` endpoints and requires controller `SCOPE_READ`. Preserves typed `thermal.*` errors. These routes do not change fan control; node PWM writes still require `--thermal-control` and a valid policy. |
| `/power/{state,action}`, `/current`, `/rgb/{state,set}` | `controller/api.py` node-scoped compatibility proxies | **Implemented (scope-guarded proxy/stub)** | Power state and actions require `SCOPE_READ`/`SCOPE_WRITE`; current and RGB reads/writes use the matching scopes before forwarding typed Rust support responses. Unsupported current/RGB providers remain typed `501` surfaces. |
| `/api/v1/nodes/{id}/usb/{media,nbd,hotplug}` plus `/api/v1/nodes/{id}/usb/media/{start,stop,attach,detach}` and `/usb/nbd/{start,stop}` | `controller/api.py` USB status/control proxies | **Implemented (read-only status + bounded controls)** | All USB status routes, including gadget summary `/usb`, require `SCOPE_READ`; mutations require `SCOPE_WRITE`. Typed USB errors pass through. Hotplug accepts `since` from 0 through `u64.MAX` and `limit` from 0 through 64. Media and NBD starts accept only their allowlisted request fields; stop accepts no body. Mutation bodies are strict JSON objects capped at 16 KiB. Paths refer to files already present on the target node; the controller does not upload files. |
| `GET /video` | `controller/api.py::node_video_stream` → node `GET /video` | **Implemented (read-only streaming proxy)** | Requires `SCOPE_READ`; allowlists `codec`, `fps`, `quality`, `bitrate`, and `console`, forwards the registered node authority and bearer token, and relays status/body incrementally. Numeric values match Rust `u64` parsing and clamp at node-side bounds; codec aliases match `VideoParams`. Preserves the full upstream Content-Type including the MJPEG multipart boundary and closes the upstream response/client when streaming ends or is cancelled. This exposes the Rust stream only and does not claim parity with the legacy Python README's V4L2-info description. |
| `GET /display/mjpeg` | `controller/api.py::node_display_mjpeg` → node `GET /display/mjpeg` | **Implemented (read-only streaming proxy)** | Requires `SCOPE_READ`; forwards bounded `fps`, `quality`, and `console` query values with the registered node bearer token, preserves the multipart Content-Type and typed `display.*`/`video.*` errors, and closes the upstream stream on completion or cancellation. |
| Controller stream inventory and media/signaling routes (`/api/v1/streams`, `.../{node}/mjpeg`, `/hls/{file}`, `/snapshot`, `/webrtc`, `/webrtc/candidate`, and stream URL lookup) | Controller stream compatibility routes | **Implemented (scope-guarded)** | Stream inventory, MJPEG/HLS/snapshot, and URL/stat reads require `SCOPE_READ`; WebRTC offer and candidate signaling require `SCOPE_WRITE`. Node bearer forwarding and bounded HLS filenames remain unchanged. |
| `GET /display` and `/display/info`; `POST /display/select` | `controller/api.py` display proxies | **Implemented (scoped display picker)** | Overview and per-console info require `SCOPE_READ`; console selection requires `SCOPE_WRITE`. The controller forwards the registered node bearer token, preserves typed node limitations, and refreshes cached display outputs after a successful switch. |
| KVM input and WebRTC bitrate (`/api/v1/nodes/{id}/proxy/input/{key,mouse,type}`, `/proxy/webrtc/bitrate`, `/api/v1/input/{id}/{key,pointer}`) | Controller compatibility input routes | **Implemented (write-scoped)** | All input injection and bitrate mutations require `SCOPE_WRITE`; the legacy loopback softnode helper remains loopback-only and forwards the registered node bearer token. |
| `/api/v1/macros` | Controller macro manager | **Implemented (scope-guarded)** | Macro listing requires `SCOPE_READ`; creation, recording, playback, deletion, and script execution require `SCOPE_WRITE`. |
| `GET/POST /wallpaper` | Rust desktop compatibility router; controller `/api/v1/nodes/{id}/wallpaper` | **Implemented (node-scoped proxy)** | GET reads tool/last-applied status (`SCOPE_READ`); POST accepts exactly one local `path` string (`SCOPE_WRITE`, request body ≤8 KiB and path ≤4 KiB UTF-8) and preserves typed `desktop.*`/`wallpaper.*` errors. The image must already exist on the target node; the controller does not upload it. |
| `/serial/{status,state,write,send,buffer,text,read,stream,control,break,dial}` | Node serial routes; `controller/serial_console.py::_poll_node_serial` consumes cursor reads with a legacy line-buffer fallback | **Implemented (opt-in, bounded)** | Opt-in `--serial-device PATH` plus `--serial-baud`, `--serial-data-bits`, `--serial-parity`, `--serial-stop-bits`, `--serial-timeout-ms`. Opens only that explicit device, keeps a fixed raw ring plus a 1,000-line decoded ring, returns exact text/hex writes, and streams bounded SSE. `GET /serial/state` projects `connected`, `port`, `baud`, and `buffer_lines`; Python retains up to 5,000 lines, while Rust deliberately caps this compatibility projection at 1,000 lines. Rust drops records over 16 KiB through the next newline and counts them as `line_overflows`. `POST /serial/send` writes JSON `text` exactly without adding a newline and returns `{"ok":false}` for disconnected/write failures; the decoded request is bounded by the existing write limit. `GET /serial/buffer?lines=N` returns measured timestamp/text records; `/serial/text?lines=N` returns newline-joined text. Both default to 200 and cap at 1,000 retained lines. Node-scoped controller proxies expose state/buffer/text/read/stream as reads (`SCOPE_READ`), send/write/control/break/dial as writes (`SCOPE_WRITE`); break/dial JSON is strictly an object ≤1 KiB, proxy timeouts cover the node's 2 s break and 10 s dial maxima, and typed `serial.*` errors pass through. DTR/RTS, break, and dial require node `--serial-control`. Only `/serial/setup` remains a typed 501. See [`phase4-serial-report.md`](phase4-serial-report.md). |
| remaining `/serial/*` (`setup`) | legacy panels | **Typed stub** (501) | Serial setup and device configuration remain startup-only; no route claims to change line configuration at runtime. |
| `/rgb/*` and `/motion/*` | `controller/api.py` local device routes plus node-scoped RGB proxies | **Partial (scope-guarded)** | Local RGB zone/compositor reads require `SCOPE_READ`; ambient/note mutations and motion move/stop/preset require `SCOPE_WRITE`. Opt-in Rust nodes provide bounded WS2812B-Mini-V6 Device IR `/rgb/state`, `/rgb/set`, and `/rgb/off` routes through the generic allowlisted SPI runtime; SK6812 support is not claimed. Node-scoped state reads require `SCOPE_READ`, writes require `SCOPE_WRITE`, and the controller caps forwarded `/rgb/set` JSON at 8 KiB. Motion providers remain optional and local hardware validation is outstanding. |
| `/current` (and `/current/history`) | `controller/api.py::node_current`, `node_current_history` | **Partial (opt-in, read-only)** | Configured Rust nodes provide bounded INA219 voltage/current/power samples and history; node-scoped current and history reads require `SCOPE_READ`. Unconfigured nodes return typed `current.not-configured`; broader sensor families and live hardware validation remain open. |
| `GET /hardware[/{summary,sensors}]` | `controller/api.py::node_hardware*` | **Implemented (read-only, `SCOPE_READ`)** | Rust host hardware snapshots and sensor projections are bounded and preserve typed availability errors; refresh remains node-controlled. |
| `GET /storage` | `controller/api.py::node_storage` (`/api/v1/nodes/{id}/storage`) | **Implemented (read-only, `SCOPE_READ`)** | `/proc/mounts` + `statvfs`, real `/dev` block filesystems only, at most 64 entries. No ZFS/md/multipath/SMART/admin surface. |
| `GET /apps?limit=N` | `controller/api.py::node_apps` (`/api/v1/nodes/{id}/apps`) | **Implemented (read-only, `SCOPE_READ`)** | Bounded `/proc` pid/name/CPU/RSS/user list, `limit` 1–100 (default 20). Never reads `cmdline` and never kills a process; no parental-control policy. |
| `POST /apps/{pid}/{terminate,signal,suspend,resume}` | `controller/api.py::_node_app_control` | **Implemented (write-scoped control)** | Exact-PID process controls require `SCOPE_WRITE`; the controller forwards the caller body and preserves typed `apps.*` policy errors. Node-side `--app-control` remains the authority for PID, ownership, start-time, and escalation checks. |
| `GET /self` | `controller/api.py::node_self` (`/api/v1/nodes/{id}/self`) | **Implemented (read-only, `SCOPE_READ`)** | This process's pid, procfs uptime, version/profile, RSS/virtual memory, cgroup unit, and `OZMA_RESTART_COUNT` when exported. No network/Wi-Fi/load/temperature/RTT yet. |

No surface was dropped: the controller routes remain, and every one has either
a real implementation backed by a node primitive or a discoverable typed result.

### Why the remaining surfaces are not implemented

- RPA **type/key/screenshot** reuse existing, tested primitives: the shared
  input sink (`/input/*`), keyboard-layout mapper, capture registry, console
  broker, and JPEG encoder.
- RPA **OCR** is a thin, bounded wrapper around the system `tesseract` CLI. It
  adds no Rust OCR dependency and never fabricates output; absent tesseract is a
  typed 503.
- RPA actions now include a bounded script subset, Tesseract text waits/clicks,
  scene/OCR-backed element click, and bounded BIOS entry/USB boot-order flows.
  Unrestricted scripts and bitmap BIOS text OCR remain unsupported; those
  capabilities keep typed errors rather than claiming work was performed.
- `ozma-usb` and `ozma-hid` expose ConfigFS gadget, mass-storage/NBD, and HID
  injection primitives. They do not contain an SPI/WS2812 LED output path.
- Serial is now an opt-in `serialport` provider over one explicit device path.
  It deliberately does not auto-detect ports or expose a second device. The
  node now has bounded `/serial/send`, `/serial/buffer`, and `/serial/text` aliases.
  Buffer entries use measured receive timestamps; setup remains a typed stub.
- Backup **status/init/run/snapshots/restore/delete** are implemented in
  `ozma-node/src/backup.rs` as a bounded, opt-in wrapper around the local
  `restic` CLI. Only explicitly allow-listed sources and restore roots are
  accepted; every platform-global default, cloud destination, app inventory,
  DB hook, scheduler, and retention policy remains absent and typed 501.
- Full `/ui/windows` parity still requires a whole-desktop window provider;
  the current endpoint exposes only active-scene Window/Dialog nodes and does
  not claim OS-wide window enumeration or process metadata.

Implementing a partial surface (for example RGB state tracking without hardware
output, or a script runner that logs but does not execute) would create exactly
the fake success this work is meant to remove.

## Implemented RPA behaviour

### `POST /api/v1/rpa/type`

Accepts `{"text": "...", "delay": 0.03}`. Text is validated against the
configured guest layout (`--keyboard-layout us|uk|de|fr`) before any event is
sent, then typed through the shared sink exactly like `/input/type`. `delay` is
optional, bounded to 100 ms per character, and defaults to the existing
`/input/type` timing. Unsupported characters, dead keys without a base, or
oversized text return 400 and type nothing. No sink returns 503
`input-unavailable`.

### `POST /api/v1/rpa/key`

Accepts the Python node shape `{"key": "enter", "modifier": 2}` plus controller
combo forms:

```json
{"key": "enter"}
{"key": "?", "modifier": 2}
{"key": "c", "modifiers": ["ctrl"]}
{"keys": ["ctrl", "c"]}
```

Named keys mirror `node/rpa.py` (`enter`, `esc`, `f1`..`f12`, arrows, paging,
delete, etc.). A single printable character is resolved through the selected
keyboard layout, including its Shift/AltGr requirements. Unknown names,
ambiguous combos, or unsupported characters return 400 and send nothing.

### `GET|POST /api/v1/rpa/screenshot`

Returns `image/jpeg` bytes from the configured capture source, with
`Cache-Control: no-store`. `?console=Console_N` (or an index) uses the same
console broker and active-console rules as `/display/snapshot`. No source,
unknown console, single-head conflict, capture timeout, or encode failure is a
typed error (`capture.unavailable`, 404, 409, 504, or 503 as appropriate), never
a placeholder image.

### `POST /api/v1/rpa/ocr`

Captures one frame and runs `tesseract stdin stdout --psm 3 -l eng` with the
JPEG piped on stdin. Bounds:

- 16 MiB maximum JPEG
- 8192x4096 maximum pixel count
- 20 s invocation timeout
- 1 MiB maximum stdout

The response contains the exact engine text (`text` and `full_text`), the
capture geometry/source, and an empty `text_regions` array because this route
does not compute coordinates. An empty screen returns an empty string. Missing
tesseract returns 503 `rpa.ocr-unavailable`; oversized frames return 413
`rpa.ocr-frame-too-large`; timeouts return 504 `rpa.ocr-timeout`; process
failures return 502 `rpa.ocr-failed`.

## Implemented local backup behaviour

The provider is opt-in and local-only. Without `--backup-repo`, the core routes
are still mounted: `GET /backup/status` reports `configured:false` and every
mutating operation returns 503 `backup.not-configured`. Unsupported sub-surfaces
remain typed 501s.

Flags:

| Flag | Meaning |
|---|---|
| `--backup-repo PATH` | Absolute local restic repository. Remote backends (`s3:`, `sftp:`, `rest:`, …) are rejected. |
| `--backup-password-file PATH` | Absolute regular file, mode `0600`. Passed only as `RESTIC_PASSWORD_FILE`; never in argv, logs, or status. |
| `--backup-source PATH` | Repeatable complete source allow-list. No defaults; exact `/`, `/etc`, `/home`, `/var`, `/tmp`, etc. are rejected. |
| `--backup-restore-dir PATH` | Repeatable complete restore-target allow-list. Required for restore. |
| `--backup-restic PATH` | Optional restic executable override (default `restic`). |

Endpoints (all guarded):

| Endpoint | Behaviour |
|---|---|
| `GET /backup/status` | `configured`/`repo.state` (`uninitialized` or `ready`), restic availability, source/restore-root lists, last snapshot, last run/failure code. |
| `POST /backup/init` | Idempotent `restic init`; an existing repository is reported with `already:true` and no second invocation. |
| `POST /backup/run` | Bounded `{"mode","paths","tags"}` request. Paths must resolve under a configured source; tags are `[A-Za-z0-9._-]{1,64}` (max 8); paths max 16. Returns restic's JSON summary plus snapshot id. `smart` means configured sources only — no app/DB/cloud/disk-image work. |
| `GET /backup/snapshots?limit=N` | Bounded snapshot list (default 20, max 100), newest first, with only id/short_id/time/hostname/tags/paths/program_version. |
| `POST /backup/restore` | Explicit snapshot (or `latest`) and target below a restore root. Restores through `restic restore`; `..`, exact-root targets, and symlink components are rejected. |
| `DELETE /backup/snapshots/{id}` | Requires an 8–64 hex snapshot id (never `latest`), verifies it exists, then runs `restic forget <id> --prune`. Only unreferenced data is pruned; no retention rule touches other snapshots. |
| `GET /backup/stats` | Three bounded `restic stats --json` modes: snapshot count, combined restore size/file count, unique-content size/file count, and packed repository size/blob count. Only known numeric fields are copied; no raw restic document passthrough. |
| `POST /backup/verify` | `restic check --read-data-subset N% --json` with `N` validated to 1–5 (default 1). Serialized with mutations. Success requires exit 0 and `num_errors:0`; damaged packs/non-zero exits are typed failures. |
| `POST /backup/estimate` | `restic backup --dry-run --json` over the same allow-listed sources/paths as run. Returns `estimated_bytes`/`file_count` from restic's scanned summary and never reports a stored snapshot. |

Exact argv (no shell): `restic --no-cache init`; `restic --no-cache backup
--json [--tag T]... PATH...`; `restic --no-cache snapshots --json`; `restic
--no-cache restore ID --target PATH [--include PATH]`; `restic --no-cache
forget ID --prune`; `restic --no-cache stats --mode MODE --json`; `restic
--no-cache check --read-data-subset N% --json`; `restic --no-cache backup
--dry-run --json PATH...`. Each child gets a cleared environment with only
`RESTIC_REPOSITORY`, `RESTIC_PASSWORD_FILE`, `RESTIC_PROGRESS_FPS`, a minimal
`PATH`, and `LANG`/`LC_ALL=C`.

Typed errors (`ok:false`, `supported:true`, stable `code`, `error`,
`remediation`): `backup.restic-missing` (503), `backup.not-configured` (503),
`backup.repo-invalid`/`backup.password-file` (400), `backup.password-permissions`
(403), `backup.password-rejected` (502), `backup.repo-uninitialized` (409),
`backup.permission`/`backup.restore-path-denied` (403),
`backup.restore-not-configured` (503), `backup.path-not-allowed`/
`backup.snapshot-invalid`/`backup.tag-invalid`/`backup.mode-unsupported` (400 or
501), `backup.busy` (409), `backup.restic-failed` (502), and `backup.timeout`
(504).

## Opt-in Bluetooth behaviour

The Rust node exposes a bounded BlueZ surface only with `--bluetooth`. These
routes stay in `controller_compat::compat_router`, behind the same node bearer
guard as the other control surfaces; they are never part of `public_router`.

| Node route | Behaviour |
|---|---|
| `GET /bluetooth/status` | Adapter list (≤8) plus the selected adapter's `powered`, `discoverable`, `discovering`, and `pairable` flags, active scan state, and scan bounds. |
| `GET /bluetooth/devices?limit=N` | Known devices (≤64), enriched by up to 32 `info` calls within an 8 s budget. Reports `paired`/`bonded`/`trusted`/`connected`/`blocked`, optional `rssi`, and `details_complete`. |
| `POST /bluetooth/power` | Explicitly sets adapter `powered` state. |
| `POST /bluetooth/trust` | Explicitly trusts or untrusts one validated MAC address. |
| `GET /bluetooth/a2dp?address=...` | Reads A2DP profile state for one address. |
| `POST /bluetooth/a2dp` | Selects a validated A2DP profile for one address. |
| `POST /bluetooth/scan` | `{"duration_seconds": N}` (also `seconds`/`timeout`), clamped to 1–15 s (default 8). Always attempts `scan off`, including after timeout/failure. |
| `POST /bluetooth/pair` | Explicit `{"address":"AA:BB:CC:DD:EE:FF"}` → `bluetoothctl pair <addr>`. Never calls `trust`; the response has `auto_trust:false`. |
| `POST /bluetooth/connect` | Explicit address → `bluetoothctl connect <addr>`. |
| `POST /bluetooth/disconnect` | Explicit address → `bluetoothctl disconnect <addr>`. |
| `POST /bluetooth/forget` | Explicit address → `bluetoothctl remove <addr>`. |

Safety is enforced before a process starts: only a six-octet colon MAC is
accepted, the exact argv is `pair|connect|disconnect|remove <validated-address>`,
and no device-control route auto-selects a device. Adapter power, trust, and
A2DP profile changes are explicit; the node does not change
discoverability/pairability, block devices, or write `/var/lib/bluetooth`.

Typed errors use the same `{ok:false,supported:true,configured,available,code,
error,remediation}` shape: `bluetooth.not-configured` (503),
`bluetooth.unavailable` (503; missing `bluetoothctl`, no adapter, or configured
adapter absent), `bluetooth.invalid-address` (400), `bluetooth.invalid-limit`
(400), `bluetooth.busy` (409), `bluetooth.timeout` (504), and
`bluetooth.{pair,connect,disconnect,forget}-failed` / `bluetooth.command-failed`
(502).

`GET /api/v1/connection.controller_surfaces` advertises the seven
`bluetooth.*` capabilities with `supported:true` only when the service is
configured. With `--bluetooth` and a successful read-only startup probe,
`main.rs` also adds `bluetooth` to the registration `cap` string. Without the
flag, `/bluetooth/*` is advertised as `supported:false` with the opt-in reason;
the mounted routes return 503 `bluetooth.not-configured`, not a bare 404. The
connection document also carries an additive
`bluetooth:{configured,adapter,max_scan_seconds}` summary when configured.

Controller proxies:

- `GET|POST /api/v1/nodes/{node_id}/bluetooth/{status,devices,scan,pair,connect,disconnect,forget}`
- `POST /api/v1/nodes/{node_id}/bluetooth/{power,trust}` and
  `GET|POST /api/v1/nodes/{node_id}/bluetooth/a2dp`
  forward to the node route with the node bearer token.
- `_proxy_bluetooth_surface` returns success JSON verbatim and preserves
  `bluetooth.*` typed errors with their node status/code/error/remediation.
- Read routes and A2DP status require `SCOPE_READ`; mutations require
  `SCOPE_WRITE`.

Tests: `bluetooth::tests` (18; fake-runner parsing/argv/bounds/errors plus a live
hci0 status+2 s scan) and `controller_compat::tests` (advertisement and bearer
guard), plus the controller proxy tests in
`tests/unit/controller/test_node_api_token_proxy.py`.

## Opt-in serial/UART behaviour

The Rust node exposes a bounded serial console only with `--serial-device PATH`.
The path must be absolute, with no `.`/`..` components; there is no
auto-detection and no other device is probed. Line settings are fixed at startup:

| Flag | Default | Bound |
|---|---|---|
| `--serial-baud` | 115200 | 50–4,000,000 |
| `--serial-data-bits` | 8 | 5–8 |
| `--serial-parity` | `none` | `none`, `odd`, `even` |
| `--serial-stop-bits` | 1 | 1–2 |
| `--serial-timeout-ms` | 100 | 1–10,000 |
| `--serial-buffer-bytes` | 262144 | 1024–4,194,304 |

The core serial routes, legacy `/serial/state`, `/serial/send`, `/serial/buffer`, and `/serial/text` aliases, and
opt-in DTR/RTS control route stay in
`controller_compat::compat_router`, behind the same node bearer guard as the
other control surfaces:

| Node route | Behaviour |
|---|---|
| `GET /serial/status` | `configured`, `connected`, `state`, device path, line settings, read timeout, `bytes_in`/`bytes_out`, bounded-buffer facts, advertised limits, and a typed `last_error` when the device could not be opened or later failed. |
| `GET /serial/state` | Legacy projection: `connected`, `port`, `baud`, and `buffer_lines`. The tracker decodes newline-delimited bytes lossily, strips trailing whitespace, skips blank lines, and retains at most 1,000 lines of at most 16 KiB each. Overlong lines are discarded through newline and reported in `line_overflows`. |
| `POST /serial/write` | Exactly one of `{"text":"..."}` or `{"hex":"0a 0d"}`. Writes those exact bytes (no newline added) up to 64 KiB. Returns the byte count, encoding, and `bytes_out`. |
| `POST /serial/send` | Legacy alias accepting `{"text":"..."}` only. Writes exact text without appending a newline; success returns `{"ok":true}`, disconnected or write failure returns `{"ok":false}`. Enforces the configured write byte limit. Proxied by `POST /api/v1/nodes/{id}/serial/send` with controller `SCOPE_WRITE`. |
| `GET /serial/buffer?lines=N` | Recent decoded lines as `[{"ts": epoch_seconds, "text": "..."}]`, oldest first. Each timestamp is measured when its newline is received. Defaults to 200 lines and accepts 1–1,000. |
| `GET /serial/text?lines=N` | Recent decoded lines joined with `\n` as `text/plain; charset=utf-8`; same default and bounds as `/serial/buffer`. |
| `GET /serial/read?max=N&since=C` | Returns a bounded base64 slice of the fixed ring buffer. `max` is 1–65536 (default 4096). `since` is an absolute cursor; the response carries `offset`, `next`, `dropped`, `has_more`, and buffer start/end. A cursor beyond the buffer is `serial.invalid-cursor`. |
| `GET /serial/stream?since=C&idle_ms=N` | SSE `data` events of at most 8 KiB, base64-encoded with offset/next. `idle_ms` is 100–120000. A cursor before the retained buffer emits one `gap` event. Ends with `idle` or `disconnected`; dropping the client only unsubscribes that stream. |
| `POST /serial/control` | Opt-in via node `--serial-control`; accepts DTR and/or RTS booleans only. Controller requests require `SCOPE_WRITE`. Without the node flag, returns typed 403 `serial.control-disabled`. |

Received bytes are pushed into a fixed ring buffer; the reader thread uses a
4 KiB scratch buffer, and SSE consumers re-read from the ring by cursor instead
of relying on an unbounded broadcast backlog. The device is opened once, in a
background blocking reader thread; writes use a cloned handle with the same
line settings. A missing path, permission denial, and busy device are reported
as `serial.device-missing` (503), `serial.permission-denied` (403), and
`serial.device-busy` (409). Other stable codes include
`serial.not-configured` (503), `serial.not-connected` (503),
`serial.invalid-payload`/`serial.invalid-hex`/`serial.invalid-limit`/
`serial.invalid-cursor`/`serial.invalid-config` (400),
`serial.payload-too-large` (413), and `serial.write-failed`/`serial.read-failed`
(502). The status document keeps a typed `last_error` after a failure instead of
pretending the console is healthy.

Without `--serial-device`, implemented serial routes including `/serial/state`, `/serial/send`, `/serial/buffer`, and `/serial/text` return 503 `serial.not-configured`; only `/serial/setup` keeps the stable 501 `serial.unsupported` body. Their node-scoped controller proxies preserve these typed responses. `POST /serial/control` additionally requires `--serial-control`. With the serial provider configured,
`GET /api/v1/connection.controller_surfaces` adds the implemented `serial.*`
capabilities as `supported:true` alongside the residual `/serial/*` entry. The serial console’s direct fallback can still request `/serial/buffer` from the node when needed. The registration `cap` string gains `serial` only when the device opened
successfully.

Controller proxies:

- `GET /api/v1/nodes/{node_id}/serial/status`, `.../serial/read` forward with
  the node bearer token and preserve success JSON.
- `GET /api/v1/nodes/{node_id}/serial/state`, `/serial/buffer`, and `/serial/text`
  are read-scoped proxies; buffer/text forward only the allowlisted `lines`
  query parameter.
- `POST /api/v1/nodes/{node_id}/serial/write` forwards the exact text/hex body.
- `POST /api/v1/nodes/{node_id}/serial/send` forwards the exact JSON text body
  and requires write scope; malformed/non-object JSON is rejected locally.
- `POST /api/v1/nodes/{node_id}/serial/control` forwards DTR/RTS requests;
  controller `SCOPE_WRITE` and node `--serial-control` are both required.
- `GET /api/v1/nodes/{node_id}/serial/stream` streams the node SSE response
  without buffering; `since`/`idle_ms` are forwarded.
- `_proxy_serial_surface` preserves `serial.*` typed errors with their node
  status. A typed serial 403 (`serial.permission-denied`) is not confused with a
  node bearer-token rejection; a real node 401/403 still becomes the existing
  token-free controller 502 explanation.
- Status/state/read/buffer/text/stream require `SCOPE_READ`; write/send/control
  require `SCOPE_WRITE`.

Tests: `serial::tests` (config/path validation, exact text/hex bytes, ring-buffer
bounds and cursors, missing/permission/busy mapping, typed not-configured and
missing-device routes, fake-backend status/read/write bounds, and a live
`socat` PTY pair covering status/write/read/SSE plus device disconnect), plus the
controller proxy tests in `tests/unit/controller/test_node_api_token_proxy.py`.

## Host observability surfaces

`ozma-node` also serves three bounded, guarded read-only routes for the agent
storage/app-monitor/self-management gap:

| Node route | Returns | Privacy/limit |
|---|---|---|
| `GET /storage` (`/api/v1/storage`) | `device`, `mount`, `fs`, total/used/free bytes, percent | `/dev` block mounts only, at most 64, no secrets, `statvfs` read-only |
| `GET /apps?limit=N` (`/api/v1/apps`) | `pid`, `name`, `cpu_percent` (+ window), `rss_bytes`, `user`, `uid` | scan ≤16,384 proc entries, return ≤100 (`limit` 1–100, default 20); **never** `cmdline`, env, or kill |
| `GET /self` (`/api/v1/self`) | pid, process/host uptime, version, profile, virtual/RSS memory, unit, restart count | no invented restart count: only `OZMA_RESTART_COUNT`; missing facts are `null`/`unavailable` |

All three are mounted in `compat_router` (behind the node bearer guard) next to
`/hardware`, and an unreadable procfs/source is a typed `503`
(`storage.proc-unavailable`, `apps.proc-unavailable`,
`self.proc-unavailable`). Control characters in mount/process labels are
replaced, mount-table octal escapes are decoded, and per-process CPU uses a
documented `since-boot` or `since-last-sample` window.

`GET /api/v1/connection` (and `/node/status`) advertises them in
`host_surfaces` with `supported`, `path`, `available`, `guarded`, `reason`, and
`limit`. Availability is captured at startup with cheap procfs opens; building
the connection document runs no mount/process scan and exposes no pid, mount,
username, or unit.

The controller adds minimal `_proxy_node_surface` pass-throughs at
`/api/v1/nodes/{node_id}/{storage,apps,self}`; `apps` forwards `limit` and the
node clamps it. Typed `storage.*`/`apps.*`/`self.*` node errors keep their 503
status and JSON body, and the node bearer token is forwarded. The Python agent did not expose `/storage` or `/apps` over HTTP;
`node/self_management.py` served its report at `/node/status`, which the Rust
node keeps as the connection summary. That consumer mismatch
(`mesh_intelligence` reads Python self-report keys from `/node/status`) is
documented as a remaining gap in
[`docs/phase4-storage-apps-report.md`](phase4-storage-apps-report.md).

Rust tests live in `host_surfaces::tests` (parsing, filters, limits, empty
sources, CPU windows, privacy, HTTP JSON shape, typed errors, live host
collectors). Controller tests add the three proxy routes and `limit`
forwarding to `tests/unit/controller/test_node_api_token_proxy.py`.

## Typed stub behaviour

Every unsupported surface answers `HTTP 501 Not Implemented` with
`Content-Type: application/json` and a stable body:

```json
{
  "ok": false,
  "code": "rpa.unsupported",
  "surface": "/api/v1/rpa/*",
  "capability": "rpa",
  "supported": false,
  "reason": "This node has no unrestricted RPA script execution or bitmap BIOS text OCR; bounded scripts, element click targeting, and BIOS boot-order automation are supported.",
  "error": "This node has no unrestricted RPA script execution or bitmap BIOS text OCR; bounded scripts, element click targeting, and BIOS boot-order automation are supported.",
  "python_reference": "node/rpa.py (node/node.py:437-445)",
  "remediation": "Use the implemented /api/v1/rpa/{type,key,click,click_text,click_element,script,enter_bios,set_boot_usb,wait_for_text,wait_for_any_text,screen,screenshot,ocr} routes, ..."
}
```

`code`, `surface`, `capability`, `supported`, `reason`, and
`python_reference` are the stable fields. `error` mirrors `reason` for existing
controller error handling; `remediation` is operator guidance.

Stable codes:

| Surface | Code |
|---|---|
| remaining RPA sub-surfaces | `rpa.unsupported` |
| OCR absent | `rpa.ocr-unavailable` |
| remaining backup sub-surfaces | `backup.unsupported` |
| `ui_windows` | `ui.windows_unsupported` |
| remaining serial sub-surface (`setup`) | `serial.unsupported` |
| `rgb` | `rgb.unsupported` |
| `current` | `power.current_unsupported` |

Routes:

- guarded control routers (`controller_compat::rpa_router`):
  `/api/v1/rpa/type`, `/api/v1/rpa/key`, coordinate `/click`, `/click_text`,
  `/click_element`, bounded `/script`, `/enter_bios`, `/set_boot_usb`, `/wait_for_text`,
  `/wait_for_any_text`, `/screen`, `/screenshot`, `/ocr`, and pushed `/scene`;
  the controller exposes node proxies for each implemented operation, with
  `/rpa/scene` requiring write scope and limiting its JSON body to 2 MiB
- guarded implemented backup router (`backup::router`) and typed 501 fallback
  (`controller_compat::legacy_router`): `/backup/{status,init,run,snapshots,restore,stats,verify,estimate}`
  and `DELETE /backup/snapshots/{id}` are implemented; remaining `/backup/*`
  (`config`, `apps`, `apps/restore`, `onboarding`, cloud) keep the stable
  `backup.unsupported` body.
- guarded implemented serial router (`serial::router`):
  `/serial/status`, `/serial/state`, `/serial/write`, `/serial/send`,
  `/serial/buffer`, `/serial/text`, `/serial/read`, `/serial/stream`,
  `/serial/control`, `/serial/break`, and `/serial/dial`; control/break/dial
  also require `--serial-control`
- guarded bus router (`buses::router`) is reachable through the controller's
  allowlisted `/api/v1/nodes/{id}/buses/{subpath}` proxy; GET/POST scopes and
  typed `bus.*` errors are preserved
- guarded typed 501 fallback (`controller_compat::legacy_router`): remaining
  `/api/v1/rpa/*`, remaining `/serial/*` (`setup`), and unsupported RGB/current
  compatibility paths not covered by the opt-in node providers
- guarded implemented node providers: INA219 `/current` and `/current/history`,
  plus WS2812B-Mini-V6 Device IR `/rgb/state`, `/rgb/set`, and `/rgb/off`; controller
  node-scoped reads require `SCOPE_READ`, writes require `SCOPE_WRITE`
- public read-only router (`controller_compat::public_router`): `/ui/windows`,
  `/ui/hints`

Auth is unchanged from the existing node routes: control surfaces, including all
RPA routes and `/ui/scene` stay behind the node bearer guard; controller
`/ui/windows`, `/ui/hints`, and `/ui/scene` require `SCOPE_READ` for node-scoped
access. `/ui/scene` can invoke OCR on captured
screen content, so it requires the node token. The 501 stubs never inspect or
mutate hardware state.

## Discovery without probing

`GET /api/v1/connection` carries `controller_surfaces`, generated from
`controller_compat::RPA_IMPLEMENTED_SURFACES` (including scene ingestion and
the local backup core endpoints) plus `controller_compat::CONTROLLER_ONLY_SURFACES`.
The controller node proxies include `POST /api/v1/nodes/{id}/rpa/ocr` with
optional `console` and `regions`, write-scoped
`POST /api/v1/nodes/{id}/rpa/click_element`, plus write-scoped
`POST /api/v1/nodes/{id}/rpa/scene` with a 2 MiB request bound. A
configured serial service adds `controller_compat::SERIAL_IMPLEMENTED_SURFACES`,
and a configured Bluetooth service adds its seven surfaces:

```json
"controller_surfaces": [
  {
    "surface": "/api/v1/rpa/ocr",
    "capability": "rpa.ocr",
    "supported": true,
    "reason": "Runs the optional tesseract CLI on a captured frame; without tesseract the route returns 503 rpa.ocr-unavailable.",
    "python_reference": "node/rpa.py::NodeRPA.read_screen (node/node.py:382-393)"
  },
  {
    "surface": "/api/v1/rpa/*",
    "capability": "rpa",
    "supported": false,
    "reason": "This node has no unrestricted RPA script execution or bitmap BIOS text OCR; bounded scripts, element click targeting, and BIOS boot-order automation are supported.",
    "python_reference": "node/rpa.py (node/node.py:437-445)"
  }
]
```

A controller can read this document once and distinguish implemented primitives
(`supported:true`) from typed absences (`supported:false`) without probing. The
array is additive; existing connection fields are unchanged.

## Controller behaviour

`controller/api.py` keeps every route and preserves the node's typed results:

- `_proxy_node_surface` passes a typed 501 body through as JSON. It is used by
  `/current`, `/rgb/state`, `/rgb/set`, `/ui/hints`, and the RPA proxy.
- `_proxy_backup_surface` forwards real backup JSON verbatim and preserves
  `backup.*` typed errors (missing restic, bad repo/password, allow-list/restore
  escapes, restic failures) with their node status. The node bearer token is
  forwarded only in the request header; it is never copied into the response or
  error detail.
- `_proxy_node_raw` fetches `/api/v1/rpa/screenshot` as bytes and checks the
  status first. A typed error JSON body is returned as JSON, never labelled
  `image/jpeg`; a real 200 JPEG streams through unchanged.
- `_proxy_serial_surface` forwards serial status/state/read/buffer/text/write/send success JSON and
  preserves `serial.*` typed errors, including a typed 403
  (`serial.permission-denied`). `/api/v1/nodes/{id}/serial/stream` relays the
  node's SSE bytes with `StreamingResponse` and closes the upstream client when
  the downstream consumer disconnects. The bearer token is only sent upstream.
- Node 401/403 still maps to the existing token-free controller 502
  explanation when it is not a typed serial 403; non-typed node failures remain
  502, not a hang or a fake 200.
- The backup proxies do not turn a typed 501 into the generic 503
  "agent unreachable" message, and `/api/v1/backup/nodes/{id}/{status,init}`
  plus `DELETE .../snapshots/{id}` use the same token-free typed-error path.
- `/ui/hints` does not return `200 {"error": ...}` when the agent is absent; it
  forwards the typed body (or a real 502 on transport failure).

No controller proxy route was removed; the existing typed-error and JPEG
pass-through paths still handle both outcomes, and the local backup core uses a
dedicated typed-error-preserving helper.

## Tests

Rust (`cargo test -p ozma-node --lib`):

- `controller_compat::tests::rpa_type_route_dispatches_layout_aware_events_through_the_sink`
  asserts the exact HID event sequence, sink/injected fields, and the typed
  503 with no sink.
- `controller_compat::tests::rpa_key_route_supports_named_keys_characters_and_combos`
  covers named keys, `keys` combos, layout-resolved characters, the integer
  modifier bitmask, invalid keys, and the no-sink 503.
- `controller_compat::tests::rpa_screenshot_returns_real_jpeg_and_honours_console_selection`
  proves default and `?console=` JPEG bytes decode at the expected geometry and
  that a missing source stays a typed error.
- `controller_compat::tests::rpa_ocr_returns_exactly_the_engine_text` uses a fake
  CLI to prove the route returns exactly the engine's text and frame geometry.
- `controller_compat::tests::rpa_ocr_runs_installed_tesseract_over_a_real_frame`
  runs the real tesseract path and skips when the binary is absent.
- `controller_compat::tests::rpa_ocr_without_tesseract_is_a_typed_503` covers
  `rpa.ocr-unavailable`.
- `controller_compat::tests::controller_only_surfaces_are_advertised_and_return_typed_501s`
  distinguishes implemented RPA surfaces from unsupported surfaces and checks
  the remaining typed 501s.
- `controller_compat::tests::legacy_routes_are_typed_501s_with_remediation`
  covers the remaining RPA script/BIOS aliases plus RGB/current/serial and the
  unsupported backup config/app sub-surfaces.
- `controller_compat::tests::backup_core_is_typed_not_configured_without_a_repo`
  proves the core backup routes stay mounted with `configured:false` and typed
  503s instead of fabricated snapshots.
- `backup::tests::*` cover exact restic argv/environment, secret absence, init
  idempotence, path/tag/restore allow-lists, traversal/symlink rejection,
  bounded snapshots, exact-snapshot delete policy, typed missing
  binary/password/permission failures, and a live restic init → run → snapshots
  → restore (byte-identical) → delete round trip.
- `controller_compat::tests::input_codec_and_audio_routes_are_merged_behind_the_bearer_guard`
  covers the bearer guard for every implemented RPA route and the remaining
  typed stubs.
- `rpa::tests::*` cover named-key mapping, modifier ordering, exact event
  construction, unavailable OCR, and oversized-frame rejection.
- `serial::tests::*` cover absolute-path/line-setting validation, exact
  text/hex bytes and size bounds, fixed-ring eviction/cursor reads, missing/
  permission/busy error mapping, typed `serial.not-configured` and missing-device
  status, fake-backend status/read/write limits, and a live `socat` PTY pair
  (status, write→peer, peer→read, live SSE data, disconnect SSE cleanup).

Controller (`python3 -m pytest tests/unit/controller/test_node_api_token_proxy.py`):

- `test_controller_only_surface_proxies_preserve_typed_unsupported` still covers
  a node that returns a typed 501 for RPA screen/screenshot/key, current, RGB,
  backup, and UI hints, including bearer-token propagation.
- `test_backup_status_proxy_preserves_real_json_without_token_leak`,
  `test_backup_proxy_preserves_typed_errors_without_token_leak`,
  `test_backup_snapshots_proxy_preserves_node_document`,
  `test_backup_delete_proxy_uses_delete_and_preserves_policy`,
  `test_backup_init_proxy_preserves_typed_missing_binary`,
  `test_backup_stats_proxy_preserves_repository_statistics`,
  `test_backup_verify_proxy_forwards_subset_and_preserves_typed_failure`, and
  `test_backup_estimate_proxy_forwards_paths_and_preserves_typed_unsupported`
  prove real JSON and `backup.*` typed errors survive without copying the
  bearer token into a response.
- `test_rpa_screenshot_still_returns_real_jpeg_bytes` proves a real node
  screenshot is not broken by the typed-error path.
- `test_serial_proxies_forward_bounds_body_and_token_without_leak`,
- `test_serial_send_rejects_malformed_or_non_object_json`,
- `test_serial_proxy_routes_enforce_read_and_write_scopes`,
  `test_serial_proxy_preserves_typed_errors` (including typed 403),
  `test_serial_stream_proxy_forwards_sse_and_token`, and the serial entries in
  `PROXY_CASES` prove status/state/read/buffer/text/write/send/stream forwarding,
  query filtering, bounds, and
  token-free responses.

## Session recording and network health

`/api/v1/session-recording/status` and `/list` plus both network-health reads
require `SCOPE_READ`. Starting or stopping a recording requires `SCOPE_WRITE`.
These guards protect recorder state and node-health telemetry consistently with
the other controller control surfaces.

## Remaining gaps

- unrestricted RPA script execution and bitmap BIOS text OCR remain
  unsupported. `set_boot_usb` is implemented as bounded OCR/HID BIOS navigation;
  firmware-specific menu differences still limit its portability.
- OCR requires the system `tesseract` binary and the `eng` language data. A node
  without it reports `rpa.ocr-unavailable` instead of returning empty/guessed
  text.
- The Python providers remain the only implementations of app inventory,
  cloud/S3/SFTP/REST destinations, backup scheduling, RGB output, current
  sensing, and in-guest window hints. The Rust local backup provider covers
  local init/run/snapshots/restore/exact-snapshot delete plus bounded
  stats/verify/estimate, but cannot derive an app inventory from the repository.
- Serial is a one-device provider: it does not auto-detect `/dev/ttyS*`,
  `/dev/ttyUSB*`, `/dev/ttyACM*`, or `/dev/ttyGS*`. Configured flow control,
  DTR/RTS, modem-line status, and bounded same-path reconnect are documented in
  [`phase4-serial-report.md`](phase4-serial-report.md).
- `controller/serial_console.py` consumes `/serial/read` cursors for Rust nodes
  and falls back to timestamped `/serial/buffer` lines for older Python nodes.
- `controller/rgb_outputs.py` only pushes to explicitly configured node zones,
  so it does not probe a Rust node that lacks the RGB capability. Its existing
  failure path logs and does not fabricate success.
