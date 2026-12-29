# Native Display transport

Desktop and VIDAA builds with `network` run one transport worker per display.

## Controller screen socket

`--display URL DEVICE_ID` calls `transport::run_display(url, device_id, actions, events)`.
Use a stable unique ID (1–128 ASCII letters, digits or `_.:-`). Example:

```sh
OZMA_SCREEN_TOKEN_FILE=/run/secrets/ozma-screen cargo run -- --display wss://screens.example.org/ws living-room
```

Use the full WebSocket endpoint of the controller's screen server, including
any reverse proxy path. The default `controller/screen_server.py` listener is
plain WebSocket on loopback port 7391. For remote use, put a TLS reverse proxy
in front of it, enable WebSocket upgrades and configure `OZMA_SCREEN_TOKEN`
on the controller. The receiver requires WSS and a token off loopback.
URLs cannot contain credentials, query strings or fragments.

Set either `OZMA_SCREEN_TOKEN` or `OZMA_SCREEN_TOKEN_FILE` on the receiver.
The file must be regular and private (Unix mode 0400 or 0600). Use one ASCII
token, up to 4096 bytes including whitespace. Outer whitespace is stripped.
Restart after rotation. For a local fixture, unset both variables and use
`ws://127.0.0.1:7391/`; `localhost` and `[::1]` are also supported.

The first text frame is `register` JSON with `device_id`, name, logical
1280×720 dimensions, capabilities, `protocol` and `wire_format` both set to
`protobuf`, and the optional `token`. Keep registration frames out of logs.
The `display` field advertises Ozma `DisplayCapabilities`. The controller
matches a device method by content type, requested schema and interactions;
the client checks the selection using the shared `MethodRegistry`. An explicit
unsatisfied request closes before content delivery. Advertisement supplies no
grant. A legacy controller can send a binary DisplayDefinition before its `registered`
JSON acknowledgement. Text receipts never alter the display. Binary frames
use the Display tag byte followed by protobuf. A policy close (1008) or
authentication failure (4001) ends the worker with an error.

## Queen pairing compatibility

`--connect https://HOST[:PORT]` calls `transport::run(origin, actions, events)`.
Use an exact HTTPS origin without a trailing slash. The worker POSTs `/pair`,
keeps the cookie in memory and emits `Pair(code)`. Grant **remote** using
`controller.appliance_timer_access`. The worker checks `/role` every second
while pending, then opens `/ws` with the cookie and the legacy `remote` /
`browser-definition` registration. An incorrect role is fatal. HTTP 401 on
`/role` or a policy close clears the session and starts pairing again.

## Shared behavior and verification

TLS uses bundled WebPKI roots and hostname validation. Set the device clock
correctly. There is no redirect following or insecure TLS switch. WebSocket
messages are capped at 1 MiB. The receiver pings every 15 seconds and retries
if the next interval passes without a pong. A static display needs no updates.
Reconnects use 1–8 seconds of backoff and a fresh Display session.

Render `Event::Display(snapshot)` and clear controls on `Status`, `Pair` or
worker exit. Send `Action::Invoke { id, generation, params }` using the current
snapshot generation. The adapter sends a tagged InteractionEvent with a nested
ActionInvoke. Disconnected inputs are discarded. `Quit` or dropping the input
sender stops the worker; DNS and connection attempts can delay shutdown.

### Scene mode

Set `display_requirement={'content_type': screen_server.SCENE_TYPE}` on a
dedicated `ScreenWebSocketServer`. Its owner calls `push_scene(device_id, msg)`
with a `SceneSnapshot` or `SceneCommit` and `push_scene_png(device_id, id, png)`
with an immutable resource. The latter uses Ozma ImageResource framing;
positive IDs below 2^56 reserve a zero first byte on this multiplexed socket.
The snapshot and commit use the existing protobuf tags 8 and 4. Resource
payloads include their eight-byte ID in the 1 MiB WebSocket limit. The cache
allows 16 MiB per connection. A pending scene is withheld until its assets
arrive. Disconnect discards the graph and cache. Re-send a complete snapshot.

Use the flat `ozma-display-protocol::scene_convert` profile: root video node
zero, image children, integer placement and dimensions, unit scale and opacity.
Text, widgets, nested transforms, clipping and rotation are outside this
scene profile. Use a widget definition for text and interactive cards. The
screen socket has a black background; live video belongs to KVMA's separate
negotiated media channel. `--capabilities` reports screen-socket support only.

Run `cargo test --offline --locked transport` from this crate. The loopback
test checks registration and rejection without a running controller. For an
end-to-end fixture, accept the registration, send a tagged DisplayDefinition,
then `registered` and a DataUpdate. Check that a selected control produces
one InteractionEvent and that a stale generation produces none. Leave the
layout idle for 30 seconds with WebSocket pong enabled to check liveness.
