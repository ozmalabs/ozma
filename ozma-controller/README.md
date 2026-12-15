# ozma-controller

Rust controller core, plan node B3 (`docs/controller-capability-migration-plan.md`).
It serves the controller API and forwards every route, HTTP and WebSocket, to
the unchanged Python controller, which runs as one capability with ID
`legacy` over the capability contract (`ozma-capability`, A4.3).

Status: development scaffolding. Without `--core-auth` the Python
controller still owns every route and authenticates every request. With
`--core-auth` (C1, experimental) the core authenticates and serves the
token and user routes; see "Core authentication" below.

## Run

```bash
cargo build -p ozma-controller --release
target/release/ozma-controller \
    --listen 0.0.0.0:7380 \
    --state-dir /var/lib/ozma/controller-core \
    --python /usr/bin/python3 \
    --controller-dir /opt/ozma/controller \
    --capability-sdk /opt/ozma-sdk/python/ozma-capability/src \
    -- --virtual-only
```

| Flag | Env | Default | Meaning |
|---|---|---|---|
| `--listen` | `OZMA_CONTROLLER_LISTEN` | `0.0.0.0:7380` | API address. Passed to main.py as `OZMA_API_HOST`/`OZMA_API_PORT`, so mDNS and WireGuard peering announce it. |
| `--state-dir` | `OZMA_CONTROLLER_STATE_DIR` | `/var/lib/ozma/controller-core` | Core state (mode 0700): `keys/`, `legacy/` (launcher, signed manifest), `run/capability.sock`, `workloads/` (supervisor journal, `logs/legacy.log`). Not the Python controller's state. |
| `--python` | `OZMA_CONTROLLER_PYTHON` | `python3` (from `PATH`) | Interpreter with the controller requirements, a uvicorn WebSocket library and `jsonschema`. |
| `--controller-dir` | `OZMA_CONTROLLER_DIR` | `controller` | Directory holding `main.py`; the worker's working directory. |
| `--capability-sdk` | `OZMA_CAPABILITY_PYTHON_SRC` | unset | Prepended to `PYTHONPATH` when `ozma_capability` is not installed. |
| `--core-auth` | `OZMA_CONTROLLER_CORE_AUTH` | off | EXPERIMENTAL (C1): the core authenticates (below). Without it the transitional pass-through applies; the `legacy_passthrough` setting is gone. |
| `--connect-timeout-secs` | `OZMA_CONTROLLER_CONNECT_TIMEOUT_SECS` | 180 | Time for main.py to import and start its services before it connects. |
| `--stop-timeout-secs` | `OZMA_CONTROLLER_STOP_TIMEOUT_SECS` | 30 | SIGTERM to SIGKILL for the worker. |
| `-- ARGS` | | | Passed to main.py unchanged. `--host`/`--port` are refused (use `--listen`). |

Never run it on 7380 next to a running Python controller. For a trial on the
same machine use another port, separate state, and ideally the sandbox the
gate uses (`gate/run_gate.sh`): main.py also binds fixed ports (below).

## How it works

* **Legacy worker.** `legacy/ozma_legacy_capability.py`, embedded in the
  binary and written to `<state>/legacy/` at start, takes the launch secret
  out of the environment, then imports `controller/main.py` and calls its
  `main()`. The only substitution is `main.uvicorn`: `Server.serve()`
  connects to the core and serves the app main.py built, wrapped in the
  middleware uvicorn adds (`Config.load()`), through the `ozma_capability`
  ASGI adapter. Configuration, managers, background services, signal
  handling and the shutdown sequence are main.py's own. When the core closes
  the connection, the worker SIGTERMs itself so main.py shuts down.
* **Manifest.** `legacy.read` (`/{rest:path}`: GET, HEAD, OPTIONS),
  `legacy.write` (`/{rest:path}`: POST, PUT, PATCH, DELETE) and `legacy.ws`
  (WebSocket, `/_ozma/legacy/ws`), all `auth: none`, 300 s deadlines;
  `artifact_sha256` is the launcher's SHA-256. The A4 grammar has no
  template for `/`, a trailing slash or an empty segment, and one route per
  method cannot be both HTTP and WebSocket, so the edge sends such paths and
  every WebSocket upgrade on a static tunnel path with the raw path in
  `x-ozma-legacy-raw-path`; the launcher restores it.
* **Signing.** DEVELOPMENT ONLY: the manifest is signed at start with an
  ML-DSA-65 key whose seed is generated on first run at
  `<state>/keys/dev-manifest-signing.seed` (0600; a looser mode is refused),
  and the host trusts only that key. Anyone who can write the state directory
  can sign. Production manifests are signed in the release step with a
  publisher key that the core trusts from local policy.
* **Workload.** `ozma-capability-workload` (B4): `NativeProcessBackend`
  with the launcher registered under its digest, run by `Supervisor`
  (journal, start barrier, fencing before restart, restart budget). The
  worker gets the core's whole environment, because main.py reads its
  configuration from it; `OZMA_CAPABILITY_*` are set only by the backend.
  Worker output goes to `<state>/workloads/logs/legacy.log`, not to the
  core's stderr. If the supervisor gives up (budget spent, or lost), the
  core exits non-zero.
* **Core table.** ABI 1.0, no topics, no reserved routes: the 56 routes
  `capabilities/core/core.json` reserves are forwarded too, since the core
  serves none of them before C1.
* **Faults.** Through `ozma_capability::edge` (`http_status`). While the
  worker restarts, routes answer 503 `unavailable`.

## Transitional credential pass-through (without `--core-auth`)

The pass-through is core-local behaviour that applies only to the
capability `legacy`, on exactly when `--core-auth` is off (the
`legacy_passthrough` setting was removed at C1). It is not a manifest field
or a contract change. With it on:

* legacy routes are `auth: none` at the edge, admitted by the local route
  policy `{"unauthenticated": {"legacy": {"write_routes": ["legacy.write", "legacy.ws"]}}}`,
  and the edge requires no principal;
* `authorization`, `cookie` and `proxy-authorization`, which the host strips
  by contract, travel as `x-ozma-legacy-credential-<name>`, and the TCP peer
  and local address as `x-ozma-legacy-client-{host,port}` and
  `x-ozma-legacy-server-{host,port}`. The launcher turns them back into the
  original headers, `scope["client"]` and `scope["server"]`. The client
  address matters: main.py's auth middleware trusts WireGuard sources and
  falls back to `127.0.0.1` when the client is unknown;
* the edge removes every client-sent `x-ozma-legacy-*` header and refuses
  `/_ozma/legacy/*`, so only the core sets them;
* the core logs a startup warning.

## Core authentication (`--core-auth`, C1, experimental)

`ozma-controller-auth` does the work; `src/core_auth.rs` builds its state
from the configuration main.py reads (`OZMA_AUTH`,
`OZMA_AUTH_PASSWORD[_HASH]`, `<controller>/users.json`,
`<controller>/state/controller-jwt.key` under the master key (through the
C4 key store, which also serves `secrets.*` and `identity.*`),
`mesh_network.json`, `OZMA_NODE_TOKEN_STORE`/`node_tokens.json`,
`OZMA_NODE_API_TOKEN`, `OZMA_IDP` with `idp_config.json`) before the worker
starts, and gives the worker `OZMA_AUTH_PASSWORD_HASH`, so both agree on
the admin password and the core does main.py's first-run admin migration.
Existing JWTs stay valid: the key is the same file.

* **Core routes.** `POST /api/v1/auth/token`, `GET|POST /api/v1/users`,
  `GET /api/v1/users/me`, `GET|PUT|DELETE /api/v1/users/{user_id}` are
  reserved core routes served by the core (D3, D6). With the IdP enabled the
  core also serves `POST /auth/login`, `POST /auth/logout`,
  `GET /auth/userinfo` and `GET /auth/jwks` (local login moved out of
  `idp.py`); the login page and social login stay in the Python IdP. The
  core publishes `user.created`/`user.deleted`; the legacy manifest
  subscribes and the launcher puts them on `AppState.events`.
* **Legacy routes.** The manifest's route table comes from
  `ozma_controller_auth::legacy_policy`: `auth: none` where the Python
  middleware exempted a path, `scope` (read, write, admin from
  `_required_scope`) for the rest, so the host enforces scopes from manifest
  data. Core-local policy marks node-credential routes (TURN credentials,
  mesh-CA revocations, clipboard sync; the core `node_credentials` policy)
  and capability-credential routes (mesh-CA enrollment, share verification,
  node-component pulls and status, app-host publication), whose handlers
  check a token of their own; there, and only there, `authorization` is
  carried to the capability. Requests that must use a tunnel path (raw
  paths, WebSocket upgrades, service-proxy requests with a grant token)
  take one tunnel per class.
* **Edge.** `ozma_controller_auth::edge::CoreEdge` authenticates for the
  class, answers 401/403 with the Python middleware's bodies, removes the
  WebSocket `token` parameter (EDGE-WS-AUTH), and forwards principal and
  scopes; the host strips `authorization`, `cookie` and
  `proxy-authorization`. The TCP addresses are still carried.
* **Launcher shim.** With `--core-auth` the launcher maps the forwarded
  identity onto `controller/auth.py` without editing `controller/`:
  `auth.verify_jwt` accepts only a per-request marker for the forwarded
  user (claims from the core, scopes expanded), `auth.is_wireguard_source`
  follows the core's WireGuard principal, a node principal gets its token
  from the controller's own store, the IdP's session check returns the
  core's session user, and `UserManager` re-reads `users.json` when the
  core replaced it. Python never sees or verifies a client credential on
  user routes.
* **Gates.** `ozma-controller-auth/gate/RESULTS.md`.

## Listeners main.py opens that the core does not proxy

They work as before; only the HTTP API moved to the core.

Seen with `--virtual-only` and default configuration (`ss` in the gate
sandbox):

| Socket | Owner |
|---|---|
| UDP 5353 (4 sockets, `0.0.0.0` and loopback) | mDNS: node discovery, controller advertisement (`_ozma-ctrl._tcp`, carries the core's port), peer-controller browser |
| TCP 1716 | KDE Connect bridge (discovery broadcasts are outbound UDP 1716) |
| TCP 127.0.0.1:7381 | MCP SSE server (`start_mcp_server`, fixed port) |
| TCP 127.0.0.1:7391 | Screen WebSocket server (`screen_server.py`) |
| TCP 47996 | Moonlight RTSP (`gaming/moonlight_protocol.py`) |

Started only when configured or when hardware is present: Moonlight
pairing 47984, VBAN UDP, doorbell UDP, OSC surfaces from `controls.yaml`,
SSH bastion (2222), Vaultwarden (8222), DNS filter, Wi-Fi AP and router
mode, the local proxy, the IPC Unix socket when `app.state.ipc_path` is set,
evdev HID capture with UDP output to nodes (outbound to 7331), and the
`ozma-drivers` child process.

## Known gaps

* WebSocket messages over 32 KiB close the socket with 1009 (contract
  limit: one message per inline frame). The event socket's first message,
  `state.snapshot()`, is 713 bytes with two nodes but grows with every node.
* Concurrent throughput through the edge is about half of uvicorn's on the
  same routes (gate: 368 vs 727 req/s with 16 clients). The Python SDK
  checks every frame against JSON Schema and base64-encodes bodies.
* Bodies over 32 KiB are streamed in 32 KiB frames with acknowledgements
  (`/openapi.json`, 731 KB: +20 ms p99).
* Header values that are not visible ASCII are dropped by the edge;
  uvicorn passes them as Latin-1.
* A WebSocket upgrade on a path with no WebSocket route reaches the app as
  an HTTP request, not the 403 uvicorn sends.
* A client `idempotency-key` header becomes the request ID, so a retry with
  the same key replays the stored result (contract receipts). Python keeps
  receipts for write routes for the receipt TTL (600 s).
* uvicorn's own response headers (`server`, `date`) are not added.
* The legacy worker cannot reconnect: after a core restart it is replaced,
  not adopted.
* Python SDK workarounds in the launcher, to be fixed in B2: (1) a race in
  `Session._read_loop` that closes the connection when `register` arrives
  right behind the hello reply; the launcher yields after each frame;
  (2) the adapter buffers streamed responses until 32 KiB, which holds back
  server-sent events; `LegacyAdapter` streams from the first chunk.

## Tests

`cargo test -p ozma-controller`: unit tests, `tests/core_auth.rs`
(`--core-auth` with a Python worker: core routes, principal forwarding
without credentials, D3/D6, node and capability credentials, WebSocket
`?token=`), and `tests/edge.rs`, which
starts the core with a real Python worker (`--legacy-asgi-app`, a FastAPI
fixture) through the sdk-b2 venv: credentials and client address, tunnel
paths, bodies inline and streamed, a slow stream, WebSockets, private files,
and a crashed worker restarted by the supervisor. They skip when the Python
SDK is absent.

`gate/run_gate.sh` is the B3 gate against the full controller; see
`gate/RESULTS.md`.
