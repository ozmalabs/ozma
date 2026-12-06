# Browser scene fixture

This directory contains the deterministic browser scene fixture, its JSONL
replay bridge, and the live WebSocket bridge to a node.

## Fixture

Serve this directory on localhost:

```sh
cd ozma-protocol/examples/browser-scene
python3 -m http.server 8080
```

Open `http://127.0.0.1:8080/`, press **Start producer**, scroll the stage, and
optionally download `ozma-scene.jsonl`. The still image is uploaded once and
only its placement changes as the page scrolls. The video canvas advances
independently and emits metadata-only `video_frame` records.

## JSONL replay

The existing fixture path is unchanged:

```sh
node bridge.mjs < ozma-scene.jsonl
cargo run -p ozma-node -- --scene-replay ozma-scene.jsonl
```

`bridge.mjs` validates the resource cache and placement revisions and prints
`presented`, `video_frame`, and `error` records. A node started with
`--scene-replay` replays that trusted file to scene-capable sessions.

## Live node bridge

Start a development node **without** `--scene-replay` so the live browser hub is
its scene producer, then forward the fixture records:

```sh
node live.mjs --node ws://127.0.0.1:7382 --file ozma-scene.jsonl
# or
node live.mjs --node ws://127.0.0.1:7382 < ozma-scene.jsonl
```

The node endpoint is `GET /api/v1/browser/scene/ws`. It is covered by the node's
optional bearer-token guard; pass `--token "$OZMA_API_TOKEN"` to `live.mjs`
when the node was started with `--api-token`.

The fixture can also connect directly when the node has no API token. Open:

```text
http://127.0.0.1:8080/?scene-ws=ws://127.0.0.1:7382/api/v1/browser/scene/ws
```

Token-protected nodes need the `live.mjs` bridge or a local proxy because the
browser WebSocket API cannot set an `Authorization` header.

### WebSocket messages

Send JSON text frames. The node replies with `ack` or `error` records:

```json
{"type":"resource","id":7,"payload_base64":"<base64 of u64be id || PNG>"}
{"type":"scene_commit","commit":{"revision":1,"images":[{"node_id":1,"resource_id":7,"x":0,"y":0,"width":320,"height":180}]}}
{"type":"video_frame","surface_id":1,"frame":3}
```

```json
{"type":"ack","kind":"resource","id":7}
{"type":"ack","kind":"scene_commit","revision":1,"images":1}
{"type":"ack","kind":"video_frame","surface_id":1,"frame":3}
{"type":"error","code":"stale_revision","message":"scene revision 1 is not newer than 1"}
```

An invalid single message returns `error` and leaves the socket open. Binary
frames, messages over 4 MiB, or 32 consecutive malformed messages close the
socket. The hub also enforces:

- a 4 MiB default PNG cache budget and the node's bounded commit/video history;
- conflicting resource ids and non-PNG framed payloads;
- monotonically increasing commit revisions and valid, unique placements;
- resources that arrive after a commit are delivered before the waiting revision.

Video records are accepted as bounded metadata only. This adapter does not
ingest WebCodecs frames or forward browser video into the native video channel.
The node's normal capture pipeline remains the video source.

## App host publication

`publish_app.py` runs the existing browser producer and publishes its observed
scroll position, scene placement/revision, and advancing video frame counter as
read-only app widgets. It listens for the page's `ozma-scene` events; the host
process holds the controller credential. Each launch opens a separate browser
context and registers its own instance. Normal shutdown retires that instance.

Create a `browser-scene` definition in the controller's existing apps API,
then configure a publisher before starting the controller. Generate a unique
token with `python3 -c 'import secrets; print(secrets.token_urlsafe(32))'` and
use it in place of `<token>`:

```sh
export OZMA_APP_HOST_PUBLISHERS='[{"host":{"scope":"lab","resource_id":"browser-host"},"app_id":"browser-scene","token":"<token>"}]'
```

On the host, install `playwright` and its Chromium browser (`python3 -m
playwright install chromium`), serve this directory as above, and run:

```sh
export OZMA_APP_HOST_TOKEN='<token>'
python3 publish_app.py --controller http://127.0.0.1:7380 --page http://127.0.0.1:8080/
```

Use HTTPS for a remote controller. Scroll the browser window manually, or use
`--headless` for automation. The publisher prints the controller's `AppInstanceRef`
on stdout, including the registry-issued `instance_id`. Use that reference with
the [existing frame and binding APIs](../../../docs/apps-architecture.md#experimental-app-instance-and-presentation-identity-c3).
The publication path carries observations only; it does not ingest video pixels
or associate a node capture or session with the instance.

## Live window continuity (C4)

`verify_window.py` joins the three existing paths in a dedicated, view-only
Linux fixture. Use one fresh 640×480 Xvfb display with a window manager that
honors Chromium's fullscreen request, and one headed publisher:
`publish_app.py --kiosk` on a `?desktop-capture&scene-ws=…` page. The capture
layout aligns stage-relative scene coordinates with X11 capture coordinates.
The node uses its existing Browser Scene WebSocket for resources/placements
and its X11 capture for real picture pixels. The verifier opens a native QUIC
`scene_rgba --scene` receiver and a WebTransport/WebCodecs canvas admitted via
the normal Setup HTTP plan/accept/consent/start endpoints. It binds each
receiver to the same published `main` window in Remote Display IR.

`run_window_fixture.sh` starts the controller, node, publisher and
bearer-authenticating scene relay with disposable credentials inside a
network namespace. It needs Xvfb, Openbox, FFmpeg, libXtst, `ip`, `curl`,
`xdpyinfo`, Playwright with Chromium installed, and the controller's Python
dependencies plus `httpx`, Pillow and `websockets`. Choose an unused X display
number. Set `PYTHON` to your virtual environment's Python if needed.

```sh
cargo build --locked -p ozma-node --bin ozma-node -p ozma-client --example scene_rgba
bash web/build.sh
DISPLAY=:198 unshare -Urn ozma-protocol/examples/browser-scene/run_window_fixture.sh \
  "$(mktemp -d)"
```

The verifier applies one local X11 wheel event, observes scroll and scene
revision in the registry, and checks decoded pixels before retiring the old
binding. The launcher opts into `--max-setup-sessions 2`: the verifier
checks the replacement canvas and fresh native output while both sessions
are active. The publisher and logical window remain alive throughout. The
verifier's JSON output maps both session IDs to their
bindings and emits rendered-pixel observations alongside saved PNGs. That join
belongs to the fixture: the node scene hub is shared and its wire records and
capture sessions do not carry `WindowRef`. The native compositor overlays a
scene PNG on full-display video that still contains the underlying window; the
fixture does not demonstrate layer extraction or a general placement transform.

### Target-observed control follow-up

Build the opt-in Linux test alongside the browser client:

```sh
cargo test --locked -p ozma-node --test scene_reconnect --no-run
bash web/build.sh
# Use the absolute scene_reconnect test executable printed by Cargo.
DISPLAY=:198 C4_LIVE_CONTROL_TEST=/absolute/path/to/scene_reconnect-test \
  unshare -Urn ozma-protocol/examples/browser-scene/run_window_fixture.sh \
  "$(mktemp -d)"
```

Set `C4_CHROMIUM` to the absolute path of a Chromium build that offers
`X25519MLKEM768` in QUIC if the default Playwright browser does not. The
fixture grants local-network access only to its loopback viewer origin.

For latency measurements, record the filesystem backing the output directory
and `TMPDIR`. The native observer keeps decoding but writes a 1.2 MB RGBA
snapshot only when the verifier requests one. To measure with memory-backed
fixture I/O on Linux, create an output directory with
`mktemp -d /dev/shm/ozma-c4.XXXXXXXX`
and set `TMPDIR` to a subdirectory of that output before launching. Label
disk-backed and tmpfs-backed results separately.

This mode runs the native backend in-process, uses the actual target-local
consent route, and invokes the existing Rust focus operation directly. It
starts two consented legacy native sessions, uses the real WebTransport
listener for the replacement, and uses a test-only KeyA XTEST sink on the
dedicated Xvfb. Chromium publishes observed key transitions and renders a
marker that the real capture and browser canvas must reproduce. The verifier
checks viewability before cutover, denies browser input before cutover,
checks source release and stale rejection, then observes replacement keydown
and keyup on the target and on the browser canvas. It then hands control back
to a fresh native scene session and checks the equivalent release and rejection
on the return path. The JSON records accepted start to first usable composite
for the initial native session and to the first observed usable picture for
the browser and native return. Reverse input is timed in the native receiver
from send to the first matching composited frame; file writes and verifier
polling happen after that timing sample. No measurement includes physical
display scanout.
