# Controller

FastAPI daemon that manages the node inventory, routes HID input to the active node, and exposes a REST + WebSocket API.

## Running

Use the [repository setup](../README.md#run-the-controller-locally) from the
repository root. It prepares the pinned SDK and UI and starts the controller
on loopback with test input. Open `/ui/`. A network listener requires a separate
deployment and access-control decision.

## API

Base URL: `http://<controller>:7380`

### Nodes

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/v1/nodes` | List all registered nodes |
| `POST` | `/api/v1/nodes/register` | Node self-registration |
| `POST` | `/api/v1/switch/{node_id}` | Set the active node |
| `GET` | `/api/v1/nodes/{node_id}/usb` | USB gadget state for a node |

### Remote control RPC v1

`POST /api/v1/remote-control` is the target-side entry point for a future
Connect service adapter. It accepts a strict JSON body containing only an
operation and, for `nodes.get_status`, a logical `node_id`:

| Operation | Request fields | Result |
|-----------|----------------|--------|
| `controller.summary` | `operation` | Visible node counts, active visible node, and controller uptime |
| `nodes.list` | `operation` | Read-only summaries of nodes the JWT user may use |
| `nodes.get_status` | `operation`, `node_id` | One read-only node summary, or `404` if absent or not permitted |

The endpoint requires an enabled controller, a controller JWT with `read`
scope, and `use` permission for each node. It fails closed when controller
authentication is disabled, because that mode grants all scopes. The response
omits node host/IPs, ports, and bearer tokens. Arbitrary HTTP paths, GraphQL,
terminal/input WebSockets, and media are not part of this RPC surface. The
Connect service grant will authorize transport only; it does not replace this
controller JWT. Nodes with no assigned owner are not visible through this
route unless the JWT user owns their parent machine or has an explicit
`use`-level share. Parent-machine ownership also grants access to its child
nodes. Legacy JWTs without a user identity are rejected by this route.

### Supervisor multi-VM view (read-only)

Set `OZMA_SUPERVISOR_STATUS_URL` to a supervisor's status document, for example
`http://127.0.0.1:9555/status`. The controller fetches that document and returns
it unchanged; it does not append routes, parse supervisor internals, poll the
per-VM children, or expose any control action.

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/v1/supervisor/status` | Proxied supervisor `/status`: `{ok, configured, status}` |

`OZMA_SUPERVISOR_STATUS_TOKEN` optionally adds `Authorization: Bearer ...` to
the upstream request; the token is never returned to the browser or logged.
With no URL configured the route returns `503`; an unreachable or invalid
supervisor returns `502` with a clear `detail`. The dashboard's "Virtual
Machines" panel (Advanced/Amazing modes) renders the proxied VM names, ports,
supervisor state, child HLS/WebRTC/audio/power/input summary, and honest
`last_seen`/`stale`/error fields. There are no per-VM reset/restart controls yet.

### HID input

HID packets are sent directly to the active node's UDP port (7331). The controller proxies keyboard/mouse events from the web UI → active node.

### WebSocket events

Connect to `ws://<controller>:7380/api/v1/events` for real-time events:

| Event | Meaning |
|-------|---------|
| `node.online` | Node registered |
| `node.offline` | Node stopped responding |
| `node.switched` | Active node changed |
| `scenario.activated` | Scenario activated |

## Discovery

The controller listens for mDNS announcements on `_ozma._udp.local.`. Nodes that can't use mDNS (e.g., QEMU SLIRP) POST to `/api/v1/nodes/register` directly with the same payload.

## Files

```
controller/
├── main.py         FastAPI app factory and startup
├── api.py          REST + WebSocket route handlers
├── discovery.py    mDNS discovery (zeroconf)
├── hid.py          HID keyboard/mouse forwarding
├── state.py        Node inventory and active-node state
├── stream.py       HLS video stream management
├── rgb.py          RGB peripheral control
├── scenarios.py    Scenario execution
├── keycodes.py     HID keycode mappings
├── config.py       Configuration management
├── scenarios.json  Scenario definitions
├── requirements.txt
└── tests/
    ├── inject_input.py   Send test HID packets to a node
    └── virtual_node.py   Minimal node stub for controller testing
```
