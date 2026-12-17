# ozma-controller

Rust controller core, plan nodes B3, P1, B6 and INT-1
(`docs/controller-capability-migration-plan.md`). It serves the controller
API: the core authenticates every request (C1) and serves auth, users, the
node registry, node tokens and focus itself (C2, C3, N3), with every key in
its key store (C4, C4.1); every other route, HTTP and WebSocket, goes to the
unchanged Python controller, which runs as one capability with ID `legacy`
over the capability contract (`ozma-capability`, A4.4). Capabilities
split out of it (grid, discovery so far) can instead be served by their own
Python or Rust implementations, selected per capability by core-local
configuration and switched at run time (B6).

Status: development scaffolding. See "Core authentication" and "Core node
registry and focus" below; `gate/INT1-RESULTS.md` has the INT-1 gates.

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
| `--core-auth` | `OZMA_CONTROLLER_CORE_AUTH` | on | The core authenticates (C1, below). Accepted for existing command lines; `false` is refused since INT-1 removed the B3 credential pass-through. |
| `--legacy-node-tokens` | `OZMA_CONTROLLER_LEGACY_NODE_TOKENS` | on | Also write the plain Python-layout `node_tokens.json` (and `nodes_meta.json`) after every registry change, beside the core's sealed store, while main.py still reads them (C6 turns it off). |
| `--connect-timeout-secs` | `OZMA_CONTROLLER_CONNECT_TIMEOUT_SECS` | 180 | Time for main.py to import and start its services before it connects. |
| `--stop-timeout-secs` | `OZMA_CONTROLLER_STOP_TIMEOUT_SECS` | 30 | SIGTERM to SIGKILL for the worker. |
| `--core-config` | `OZMA_CONTROLLER_CORE_CONFIG` | unset | Core-local JSON configuration (implementation per capability, leases, the legacy auth shim, CORS, error profile; below). Re-read on SIGHUP. |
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
* **Manifest.** ABI 1.1. The route table of C1's legacy policy (below,
  "Legacy routes") without the paths the core serves, plus the launcher's
  core-only control paths; 300 s deadlines; `artifact_sha256` is the
  launcher's SHA-256. It requires the core methods the launcher's registry
  shim calls and subscribes to the core's user, node, seat and focus
  topics. The A4 grammar has no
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
* **Core table.** ABI 1.1; the topics the core publishes (users, nodes,
  seats, focus); reserved routes: the auth-token and user routes (C1) and
  the 18 `/api/v1/nodes` routes of `capabilities/core/core.json` (copy in
  `capabilities/core/`, `PROVENANCE.md`). The other reserved routes of
  `core.json` (status, events, seats, audit, components, guests, keys,
  shares, UI) still reach the legacy capability.
* **Faults.** Through `ozma_capability::edge` (`http_status`). While the
  worker restarts, routes answer 503 `unavailable`.

## Credential pass-through (removed at INT-1)

B3's transitional pass-through (legacy routes `auth: none` at the edge,
credentials carried to main.py in `x-ozma-legacy-credential-*` headers) is
gone: the core authenticates every request. The edge still carries the TCP
peer and local address (`x-ozma-legacy-client-{host,port}`,
`x-ozma-legacy-server-{host,port}`), removes every client-sent
`x-ozma-legacy-*` header and refuses `/_ozma/legacy/*`. The host still
forwards the legacy capability's `set-cookie` headers (the Python IdP's
social login sets session cookies).

## Capability selection (P1, generalised in B6)

`--core-config` selects, per capability, who serves its routes
(`src/selection.rs`; what can be started is `src/catalog.rs`):

```json
{
  "capabilities": {
    "grid": {
      "implementation": "legacy | python | rust-process | rust-inproc",
      "rust_worker": "/usr/lib/ozma/ozma-grid-capability",
      "python": "/usr/bin/python3",
      "storage": {"state": "/var/lib/ozma/grid"},
      "settings": {"grid.name": "Show", "grid.port": 7381},
      "egress": {"grid-desks": ["10.0.0.0/24:7380"]},
      "ports": {"mdns": true},
      "drain_timeout_ms": 30000
    },
    "discovery": {"implementation": "python"}
  },
  "auth": {"legacy_jwt": {"enabled": true, "seed_file": "/var/lib/ozma/controller-jwt.key", "bypass_subnets": ["10.200.0.0/16"]}},
  "error_profile": "legacy | a4",
  "cors": {"allow_origins": ["*"], "allow_headers": ["*"], "allow_credentials": false, "expose_headers": [], "max_age": 600}
}
```

* Every capability of the A3 map may be listed; unlisted ones are `legacy`.
  `python`, `rust-process` and `rust-inproc` are accepted only where the
  catalog has that implementation: grid (all three), discovery (`python`).
  P1's `grid` section (`implementation: rust` + `rust_mode`) and
  `legacy_error_bodies` are still read as aliases.
* `storage` maps storage resource IDs to directories; the default is the
  legacy controller's directory for it (grid `controller/grid_data`,
  discovery `controller/auto_configure_data`), so every implementation
  shares the existing state. `ports.<id> = false` withholds a port lease.
* Switching: edit the file and send SIGHUP. For each capability whose
  implementation changed: gate closed (its routes answer 503
  `unavailable`), drain, fence the old owner, hand its leases to the new
  holder with a new epoch (host lease table, storage marker
  `.ozma-lease.json` and A4.4 record `.ozma-lease-epoch`), start the new
  owner, gate open. Each step goes to `<state>/<id>/owners.jsonl` with what
  is live. Other capabilities keep serving.
* Legacy exclusion: the launcher replaces the main.py services listed in
  `legacy/split_services.json` with stand-ins that hold no state and answer
  the legacy 503 until the core grants them the capability's leases
  (control path `/_ozma/legacy/capability`, core only), which it does only
  while the capability is `legacy`.
* Routing is by precedence: a catalog capability's static templates outrank
  the legacy tail; the A4.3 set rules accept all the manifests together.
* Edge, for catalog capabilities' routes (A4.4): implicit HEAD (forwarded as
  GET, body dropped), CORS from `cors` (preflights answered at the edge,
  never forwarded; capability `access-control-*` headers replaced),
  `error_profile` for the edge's own 401/403 (legacy bodies and scope rule,
  or A4 faults). The legacy tail keeps main.py's own HEAD and CORS answers.
* Authentication for split-out routes: the core's (C1), with the legacy
  scope rule under `error_profile: legacy`. B6's `auth.legacy_jwt` shim is
  still parsed (a broken entry fails the start) and otherwise ignored.
* Leases reach process workers as `OZMA_LEASES` (P1 format,
  `src/delivery.rs`) until the host negotiates ABI 1.1, where
  `delivery::register_leases` gives the `register` records.

### Splitting a further capability

1. Contract: copy `capabilities/<id>/{manifest,contract.schema,overrides}.json`
   into `capabilities/<id>/` with a `PROVENANCE.md`.
2. Implementation: a Python worker in `capabilities/<id>-python/` (copy the
   handlers of `controller/api.py`, drop `_require_scope`, replace main.py
   objects with contract calls) and/or a Rust crate (worker binary, in-process
   factory).
3. Catalog: one `Descriptor` in `src/catalog.rs` (manifest, worker,
   `legacy_storage` for each storage resource, `legacy_events` for topics the
   legacy event bus carried).
4. Legacy exclusion: run `legacy/gen_service_map.py` (main.py constructors ×
   A3 `MODULE_TABLE` × api.py guards → `legacy/service_map.generated.json`),
   then list every candidate of the capability in `legacy/split_services.json`
   as `switchable` (stand-in; `storage` maps a resource to the constructor
   keyword, `fence` names the save method) or `retained` (with the reason);
   `gen_service_map.py --check` must pass.
5. Core methods: whatever the capability `requires` from the core that is
   not implemented (`src/core_service.rs`; today `settings.get` and bridged
   `nodes.*`) has to exist first, or the service stays `retained`.
6. Gate: fixtures captured from main.py served directly, a series per
   implementation, and a rollback rehearsal, as `gate/b6_gate.py` does for
   discovery.

`gate/run_p1_gate.sh` is the P1 gate (`gate/P1-RESULTS.md`);
`gate/run_b6_gate.sh` runs it and the B6 gate (`gate/B6-RESULTS.md`).
## Core authentication (C1; the default since INT-1)

`ozma-controller-auth` does the work; `src/core_auth.rs` builds its state
from the configuration main.py reads (`OZMA_AUTH`,
`OZMA_AUTH_PASSWORD[_HASH]`, the default `users.json` imported into
`<state>/core/users.json` on first start (the worker reads that file via
`OZMA_CORE_USERS_FILE`),
the default JWT signing key/ring/revocation list copied into
`<state>/core/state` on first start (explicit `OZMA_JWT_KEY_FILE` remains
operator-controlled; the master key remains at its configured legacy path),
through the C4 key store which also serves `secrets.*` and `identity.*`,
`mesh_network.json`, the core's node registry for node tokens (below),
`OZMA_NODE_API_TOKEN`, `OZMA_IDP` with `idp_config.json`) before the worker
starts, and passes the worker the active users, JWT, registry and ZK paths so
both processes read the same files. Authentication remains core-authoritative;
the core also performs main.py's first-run admin migration.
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
  WebSocket `token` parameter (EDGE-WS-AUTH), and forwards principal,
  scopes and `auth_method`; the host strips `authorization`, `cookie` and
  `proxy-authorization`. The TCP addresses are still carried. Auth-disabled
  and WireGuard callers are `user` principals with `auth_method` `none` /
  `wireguard`, never `service` (A4.4 refuses service principals on http
  routes).
* **Launcher shim.** The launcher maps the forwarded
  identity onto `controller/auth.py` without editing `controller/`:
  `auth.verify_jwt` accepts only a per-request marker for the forwarded
  user (claims from the core, scopes expanded), `auth.is_wireguard_source`
  is true for a user principal with `auth_method: wireguard`, a node principal gets its token
  from the controller's own store, the IdP's session check returns the
  core's session user, and `UserManager` re-reads `users.json` when the
  core replaced it. Python never sees or verifies a client credential on
  user routes.
* **Gates.** `ozma-controller-auth/gate/RESULTS.md`.

## Core node registry and focus (INT-1)

`src/core_nodes.rs` runs `ozma-controller-core` in the binary:

* **Registry.** C2's `NodeRegistry` is authoritative, persisted in
  `<state>/core/nodes.json` (0600) with node tokens sealed by the key
  store's node-token key (`{sealed, lookup}` per entry, bound to the node
  ID). On the first start it imports the Python token store
  (`OZMA_NODE_TOKEN_STORE` or `<controller>/node_tokens.json`) and
  `nodes_meta.json`. With `--legacy-node-tokens` it also writes the plain
  Python-layout `node_tokens.json` and `nodes_meta.json` after every change.
* **Routes.** The node, token and focus routes of `core.json` (the
  `nodes`, `tokens` and `focus` groups: registration with the D-fixes,
  heartbeat with N3's token verdicts, token rotation and revocation, owner,
  seats, sharing, native sessions and setup plans, activation), authorized
  by C1's rules (`CoreAuthNodes`).
* **Contract methods.** See *Core contract operations (C7)*; `legacy` uses the
  public node and focus methods to mirror registry metadata.
* **Events.** `node.*`, `seat.*` and `focus.changed` (and C1's `user.*`) on
  the host bus, fanned out to every subscriber. The input-routing hook logs
  every route it gets (`input route`, target `ozma_controller::audit`);
  main.py's HID path follows focus through the launcher.
* **Launcher registry shim** (`CoreRegistryShim`): main.py's
  `AppState.nodes`/`active_node_id` mirror the core before every forwarded
  request and after every core event; `add_node`, `remove_node` and
  `set_active_node` call the core; the token setters do nothing;
  `NodeTokenStore` is read-only; `ScenarioManager` activation calls
  `focus.activate` (409 `scenario_node_offline` for an offline bound node,
  D5) and reads the active scenario from the core. Core events reach
  `AppState.events` under their core topic names.

## Core contract operations (C7)

`src/core_service.rs` (`ControllerCore`) serves every operation of
`org.ozma.controller.core` 1.6 the 25 capability manifests require, and the
rest of the contract (`audit.append`, `capabilities.*`,
`resources.get_owner`, `extensions.unregister`). Each call is checked
against the contract's caller rule (`src/contract.rs`: the A4-GRANT
allow-lists, `admin` on behalf of a request for `keys.backup_blob.*`) and
against `rpc.<method>.request` of the embedded contract schema, then served
within the call's deadline, and logged on target `ozma_controller::audit`.

| Operations | Where |
|---|---|
| `settings.get`/`set`, `settings.changed` | `src/core_settings.rs`: `<state>/core/settings.json` (0600), `<lease name>.<name>` keys under the caller's `setting` leases, object form, compare-and-set, `write`/`admin` needed on behalf of a request; legacy env/config sources and core-local plan values read through at revision 0 |
| `secrets.*`, `identity.*` (with `jwt` / `oidc-id-token-v1`), `keys.backup_blob.*` | the key store (`ozma-controller-keystore`) |
| `users.*` (with `email`), `sessions.create` | C1 (`ozma-controller-auth`) |
| `nodes.*` registry methods, `focus.*` | `src/core_nodes.rs` over C2/C3 (`nodeView` at minor 6; NODE-LIVENESS eviction every 5 s, off with `OZMA_CORE_NODE_EVICTION=0`) |
| `nodes.http`, `nodes.credential.*`, node gateway, edge forward | `src/node_gateway.rs` (loopback gateway, egress profile `core-node-gateway`; inline and ABI 1.1 streamed bodies) |
| `extensions.*`, `resources.*` | `src/core_ext.rs` (`node.registration.response` wired into registration; `status.section`, `session.node_trust`, `sharing.peers`, `edge.host_route` callable) |
| `controller.info`, `capabilities.*`, `sessions.get`, `audit.append` | `src/core_service.rs` (the core is the audit log's single writer; main.py's `AuditLogger` writes through `legacy.audit.append`) |

`tests/c7_conformance.rs` calls every required operation through the host
as each lister, and checks answers, denials and faults; see
`gate/C7-RESULTS.md`.

## Core mDNS (C8, `--core-mdns`)

With `--core-mdns` (`OZMA_CONTROLLER_CORE_MDNS=1`; off by default until the
discovery cut) the core runs the host's mDNS (`ozma-controller-mdns`,
decision DISC-MDNS-CORE, `src/core_mdns.rs`): the `_ozma._udp` node feed
into the registry (`registration_source: mdns`, stale nodes evicted by
NODE-LIVENESS), the `_ozma-ctrl._tcp` announcement under legacy's controller
ID, signed with the controller identity by the key store (scoped domain
`ozma-controller-identity-v1/core/mdns-controller-ad`), and `mdns.browse` /
`mdns.service_changed` for capabilities (a proposed additive delta,
`capabilities/core/mdns-delta.schema.json`). The legacy worker is started
with `--core-mdns` too: main.py's `DiscoveryService` opens no zeroconf
socket, and its peer browser and `GET /api/v1/peers/discover` use the
core's browse. Environment: `OZMA_CORE_MDNS_INTERFACES`, `OZMA_CORE_MDNS_IPV6`,
`OZMA_CORE_MDNS_ADDRESS`, `OZMA_API_PUBLIC_ORIGIN`, `OZMA_NODE_PORT`,
`OZMA_MDNS_REQUERY_INTERVAL` (see `src/core_mdns.rs`). Gate:
`gate/run_c8_gate.sh`, results in `gate/C8-RESULTS.md`.
## State import and export (C5)

`src/state_migration/` copies the Python controller's core-owned state into
the core's own directory and back, for the G-core cutover and its rollback:

```bash
# Python controller and core stopped. Backup, validate, build, swap.
ozma-controller state import --from /opt/ozma/controller --state /var/lib/ozma/controller-core \
    [--node-token-store FILE] [--mesh-ca-dir DIR] [--force]
# A controller directory main.py loads unchanged.
ozma-controller state export --state /var/lib/ozma/controller-core --to /tmp/rollback
```

* **Layout.** `<state>/core` (0700, files 0600) is laid out as a
  controller directory: `users.json`, `mesh_registry.json`, `key_data/`,
  `state/controller-{master,jwt}.key` byte for byte; `nodes.json` (the
  registry, tokens sealed) from `node_tokens.json` and `nodes_meta.json`;
  `state/mesh-ca-x509/` from the legacy `mesh_ca/` through C4.1's import;
  `settings.json`; `import.json` (source and state digests). The master key
  comes from the same place the core reads it (`state/controller-master.key`
  or `OZMA_CONTROLLER_MASTER_KEY_FILE`/`_KEY_PASSPHRASE_FILE`).
* **Import.** Every file is read once and validated in memory first:
  unknown fields, entries the Python loaders would skip, inconsistent
  stores, a corrupt key file, an interrupted re-wrap or rotation are errors
  that name the file and field (never a value) and write nothing. Then a
  backup of those bytes (`<state>/backups/import-<ts>/`), a staged state
  opened with the core's own stores and compared with the source, and one
  `rename` (`RENAME_EXCHANGE` with `--force`; the replaced state moves to
  the backup). A kill leaves the old or the new state; the next run moves
  a leftover staging directory into `backups/`. Re-importing the same source
  into an unchanged state does nothing; any other non-empty state needs
  `--force`. The JSON report has counts only.
* **Export.** `users.json`, the key files and `key_data/` byte for byte,
  `node_tokens.json` and `nodes_meta.json` as `NodeTokenStore` and
  `AppState` write them, `mesh_ca/` through C4.1's export, and
  `ozma-core-export.json` with what Python does not keep (node records,
  focus, settings; Python ignores it). Importing an export restores the
  core state.
* **Not imported** (owned elsewhere, left in place): `scenarios.json`
  (automation), `mesh_network.json` (mesh-connect), `idp_config.json`
  (identity-services; the settings read-through still reads it in place),
  `audit_logs/`. Sessions, resource owners and extension registrations are
  not persisted state.
* The running binary still reads users and keys from `--controller-dir`;
  G-core points it at `<state>/core` (see `gate/C5-RESULTS.md`).

`tests/c5_state.rs` and `gate/c5/run_gate.sh` (Python writers and loaders,
every C0 scenario's state) are the gate; results in `gate/C5-RESULTS.md`.

## Listeners main.py opens that the core does not proxy

They work as before; only the HTTP API moved to the core.

Seen with `--virtual-only` and default configuration (`ss` in the gate
sandbox):

| Socket | Owner |
|---|---|
| UDP 5353 (4 sockets, `0.0.0.0` and loopback) | mDNS: node discovery, controller advertisement (`_ozma-ctrl._tcp`, carries the core's port), peer-controller browser; none of them with `--core-mdns` (the core's endpoint instead), except grid's own `_ozma-grid._tcp` announcement while grid runs in main.py |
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
(core auth with a Python worker: core routes, principal forwarding
without credentials, D3/D6, node and capability credentials, WebSocket
`?token=`), and `tests/edge.rs`, which
starts the core with a real Python worker (`--legacy-asgi-app`, a FastAPI
fixture) through the sdk-b2 venv: client address, no credential reaching the app, tunnel
paths, bodies inline and streamed, a slow stream, WebSockets, private files,
and a crashed worker restarted by the supervisor. They skip when the Python
SDK is absent.

`tests/grid.rs`: the Rust grid in process and the Python grid worker behind
the edge with the legacy FastAPI fixture: core auth of split routes, legacy and A4 error
profiles, implicit HEAD and CORS, and switching rust-inproc → python → rust
while a writer runs (no committed claim lost, one live owner in every
journal entry, epoch record equal to the marker), with both the B6 and the
P1 configuration forms.

`tests/c7_conformance.rs`: the C7 contract conformance suite (one stub
capability per caller, the real core). `tests/b5_real_core.rs`: B5's
suites from `ozma-capability` against the real core (set `OZMA_B5_REPO` to
the A4.4 snapshot; they skip on the live set at ABI 1.1).

`gate/run_gate.sh` is the B3 gate against the full controller; see
`gate/RESULTS.md`. `gate/run_p1_gate.sh` is the P1 gate; see
`gate/P1-RESULTS.md`. `gate/int1/run_replay.sh` replays C0 scenarios 01-16
and C2/C3's candidate-only scenarios through the integrated binary and
judges every difference; `gate/INT1-RESULTS.md` has every INT-1 gate.
