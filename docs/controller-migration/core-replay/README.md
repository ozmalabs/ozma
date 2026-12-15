# Core replay (C0): Python baseline for G-core

G-core (`docs/controller-capability-migration-plan.md`, Lane C) requires that a
synthetic session lifecycle (register, heartbeat, focus switch, token rotation,
restart) gives the same state and errors on the Python-only controller and on
the Rust core plus legacy. C0 records the Python side now, so the Rust side has
a fixed target.

- Harness: `tools/controller_migration/core_replay.py`
- Scenarios: `scenarios/*.json`; the node registration bodies they use are in
  `scenarios/_node_wire.json`.
- Baselines: `baseline/<scenario>.json`, plus `baseline/provenance.json`
  (inventory hashes, harness and scenario hashes, library versions, route
  coverage).

## Running

```
python3 tools/controller_migration/core_replay.py                # run all, report determinism and failed expectations
python3 tools/controller_migration/core_replay.py --repeat 2     # run twice in one process, fail if output differs
python3 tools/controller_migration/core_replay.py --check        # replay and fail on any difference from baseline/
python3 tools/controller_migration/core_replay.py --record --repeat 2   # re-record (refuses if the two runs differ)
python3 tools/controller_migration/core_replay.py --coverage     # core route coverage
python3 tools/controller_migration/core_replay.py 06-node-token-auth --out /tmp/rec   # one scenario, write records
```

It needs the controller's unit-test dependencies (FastAPI, Starlette's
`TestClient`/httpx, PyNaCl). `websockets` is needed only for HTTP targets.

### Isolation of the Python target

The default target builds the controller in-process with `api.build_app`, as
`scripts/gen-controller-openapi.py` and the unit tests do:

- Every scenario gets a new `tempfile.mkdtemp()` state directory, and the
  process `cwd` is moved there (`AppState` writes `nodes_meta.json` relative to
  `cwd`). The directory is removed afterwards.
- All `OZMA_*` environment variables are removed before the controller modules
  are imported, so the token store, users file, JWT key and master key never
  resolve to the real controller state. Paths are passed explicitly:
  `node_tokens.json`, `users.json`, `scenarios.json`, `controller-jwt.key`,
  `controller-master.key` and `mesh_network.json` (`mesh_network.CONFIG_PATH`
  is redirected) all live in the temporary directory.
- No socket is bound. Requests go through Starlette's `TestClient`; no HTTP
  server, no port 7380, no contact with a running controller.
- The app lifespan is not started, so the event pump does not run. Every event
  stays in `AppState.events` and is drained after each step. This records
  every event the core publishes, in order, without timing races.
- umask is fixed to `022` because file modes are recorded.

### Boot and restart

A boot follows the core part of `controller/main.py`: `AppState` with the
token store path and `node_api_token`, `load_jwt_keypair` (persisted, so JWTs
survive a restart), `AuthConfig(enabled, password_hash)`, `UserManager` with
the first-run migration of the admin password to an `admin` owner user,
`ScenarioManager.start()` (file load and default scenario; the file watcher is
cancelled), then `build_app`. A restart (`"do": "restart"`) drops the client,
app, `AppState`, `UserManager` and `ScenarioManager` and boots again on the
same directory. Capability managers (streams, audio, discovery, mesh CA, TURN)
are not constructed; their extension points are therefore absent in the
baseline (no `turn_credentials` or mesh CA fields).

## Profiles

A scenario names one profile. A candidate must be started with the same
configuration.

| Profile | Auth | Admin password (`OZMA_AUTH_PASSWORD`) | `OZMA_NODE_API_TOKEN` |
|---|---|---|---|
| `open` | disabled | none | none |
| `auth` | enabled | `replay-admin-password-0` | none |
| `auth-fallback` | enabled | `replay-admin-password-0` | `replay-global-node-token-0` |

## Scenario format

```json
{"name": "...", "profile": "auth", "description": "...", "steps": [ ... ]}
```

| `do` | Fields | Effect |
|---|---|---|
| `http` (default) | `method`, `path`, `query`, `headers`, `json` or `raw`, `auth` (variable holding a JWT), `body_ref` + `body_patch` | One HTTP request. `body_ref` copies a body from `_node_wire.json`; `body_patch` overrides keys, `null` removes a key. |
| `login` | `username` (optional), `password`, `as` | `POST /api/v1/auth/token`; the JWT is captured into `as`. |
| `ws` | `path`, `auth`, `query` | Opens the WebSocket, reads the first frame (the snapshot) and closes. |
| `restart` | | Controller restart on the same state. |
| `internal` | `op: nodes_remove`, `node_id`, `forget_token` | `AppState.remove_node`. No HTTP route removes a node; in the core this is the discovery-only `nodes_remove` operation. |

`capture: {"var": "body.path"}` stores a response value; `${var}` is
substituted anywhere in later steps. `expect` lists dotted paths and the value
Python returns; `expect_ok` is recorded. `defect` and `note` annotate steps
whose Python behaviour is suspect (see Defects).

### Node wire

The registration bodies are the ones `ozma-node` sends:
`registration.rs` `registration_payload_with_csr` and `register_full`
(`api_token` added from the stored node token or `--api-token`), with the TXT
map from `main.rs` `build_txt_with_mesh` (`proto`, `proto_major`,
`proto_minor`, `role`, `hw`, `fw`, `cap`, `mesh_transports` as an array,
`api_port`, `quic_port`, `machine_class`, `capture_device` always present,
`display_outputs`, `pci_devices`, `stream_*` when `cap` has `video`,
`audio_*` when it has `audio`) and `RegistrationExtras::apply_to_txt`
(`seat_id`, `vnc_*`, `vm_ip` and `vm_guest_ip`). Every TXT value is a string.
The heartbeat body is `{"node_id": <id>}` (`heartbeat_loop`). The HID wire in
`controller_compat.rs` is not involved in these flows. On re-registration a
node sends the token it stored from the first registration as `api_token`; the
restart and removal scenarios use that.

## Record format and normalisation

A record holds `boot` (events and state files after the first boot) and one
entry per step: `request`, `response` (`status`, `content_type`, `body` or
`text`), `events` drained after the step, and `state`: every file in the state
directory with its mode and parsed JSON, or `"unchanged"`. Key files are
recorded as present with mode only; `mesh_network.json` (mesh-connect state with
a random ULA prefix) is recorded as present only; `*.lock` files as present.
Output is JSON with sorted keys and two-space indent.

Normalisation rules, applied in this order (`Normaliser` in the harness):

| Rule | Applies to | Becomes |
|---|---|---|
| N1 | a value captured by `capture`, also inside longer strings (`Bearer …`, `?token=…`) | `<var:NAME>` |
| N2 | JWTs | `<jwt:N>` |
| N3 | Argon2id PHC strings | `<argon2id:N>` |
| N4 | other non-empty strings under `token`, `node_enrollment_token`, `api_token`, `password_hash`, `credential`, `access_token`, `refresh_token` | `<secret:N>` |
| N5 | UUIDs (user IDs) anywhere in a string | `<uuid:N>` |
| N6 | non-zero numbers under `last_seen`, `updated_at`, `created_at`, `timestamp`, `iat`, `exp`, `expires_at`, `started_at` | `<time:KEY:N>` |
| N7 | lists under `capabilities` | sorted |
| N8 | Pydantic documentation URLs in validation errors | `<pydantic-doc-url>` |

`N` counts distinct raw values in order of first appearance while walking the
record (steps in order, keys sorted). Equality is kept: the same enrollment
token in a response and in `node_tokens.json` gets the same label, and a
heartbeat that moves `last_seen` gives a new `<time:last_seen:N>`. Time labels
are numbered per key, because two clock reads in one call
(`users.created_at`, `users.last_seen`) are equal on some runs and not on
others. Scenario constants (node IDs, supplied tokens, passwords) stay literal.
N7 exists because `AppState.add_node` merges capabilities with a set union,
whose order depends on the string hash seed.

## `--check`

`--check` replays every scenario and fails when:

- a record is not byte-identical to `baseline/<name>.json` (a unified diff is
  printed);
- two runs differ when combined with `--repeat`;
- any provenance value changed: the A3 inventory hash in
  `capabilities/core/core.json`, the live controller inventory hash (computed
  with `capability_map.inventory()`: SHA-256 over every `controller/**/*.py`
  outside `tests/`), the harness hash, or a scenario file hash. The
  `core.json` hash is recorded for information only: it feeds the coverage
  report, not the replay, and A4 regenerates it independently.

A changed controller inventory means the Python reference moved: re-record and
review the baseline diff, then re-run the A1-A3 generators if routes changed.

## Comparing a candidate (Rust core plus legacy)

The same scenarios run against an HTTP base URL:

```
python3 tools/controller_migration/core_replay.py --target-config target.json --out /tmp/candidate
```

`target.json`:

```json
{
  "profiles": {
    "auth": {
      "base_url": "http://127.0.0.1:17380",
      "reset_cmd": "scripts/… start a fresh controller for $OZMA_REPLAY_PROFILE",
      "restart_cmd": "… restart it on the same state",
      "internal_cmd": "… read {\"op\":\"nodes_remove\",\"node_id\":…,\"forget_token\":…} on stdin, print the JSON result",
      "state_export_cmd": "… print {filename: entry} in the Python layout (C5 reverse export)",
      "state_dir": "/path/to/python-layout/state (alternative to state_export_cmd)",
      "events_token": "a read-scope JWT for the event subscriber (auth profiles)",
      "event_settle_seconds": 0.3
    },
    "open": {"base_url": "http://127.0.0.1:17381", "reset_cmd": "…", "restart_cmd": "…"}
  }
}
```

`reset_cmd` runs before each scenario and must give an empty state configured
for the profile. Without `restart_cmd` or `internal_cmd`, scenarios with those
steps fail with a target error. Events come from a background subscriber on
`/api/v1/events`; without one (auth profile and no `events_token`) events are
recorded as `null` and reported as a warning. Do not point a target at port
7380 or a production state directory.

The candidate's records are normalised the same way and written to `--out`.
`comparison.json` lists differences per step; the command fails on any
difference with severity `error`.

### Allowed differences

| Id | Difference | Why |
|---|---|---|
| A1 | Event types renamed to core topics (`node.online` → `org.ozma.controller.core.node.registered`, `node.offline` → `…node.removed`, `node.switched` → `…focus.changed`, `node.seat_config` → `…node.updated`, `user.*`, `seat.*`), and extra core-only events `node.heartbeat`, `node.token_changed`, `node.registered` on re-registration, `focus.changed` when removal clears focus, `node.updated` | `capabilities/core/contract.md` topics table; the harness fails the comparison if a topic name it maps to is missing from `core.json` `topics`. The legacy-named event sequence must still appear in order. Event payloads are not compared. |
| A2 | Error message text when status and `detail.code` match | Wording is not part of the contract. |
| A3 | State not compared when the candidate gives no Python-layout export | The Rust store layout is C5's concern; C5 provides the reverse export. |
| A4 | Key order | Records are key-sorted. |
| A5 | — | Extra or missing response fields are not allowed. |
| A6 | 422 bodies: status only | FastAPI and Pydantic validation shapes are framework output. |
| A7 | WebSocket rejection: only `accepted` is compared | TestClient reports close code 4001; a real server may reject the upgrade with HTTP 403. |
| A8 | Differences on a step tagged `defect` | Reported with severity `known-defect`, not as errors. A candidate that fixes a defect must say so in its gate report; nothing else on that step may differ. |

## Defects found in current Python behaviour

These are recorded as Python behaves today; the baselines do not endorse them.
Each is tagged on the affected steps.

| Id | Defect | Where |
|---|---|---|
| D1 | With auth enabled, an unauthenticated re-registration after `DELETE /nodes/{id}/token` mints a new enrollment token and clears the revocation tombstone (`register_node`: `if not state.node_tokens.get(node.id)` → `set_node_token(source="enrollment")`). Revocation does not hold, and anyone who knows a node ID with no active token can obtain a valid node bearer token. | 06 |
| D2 | Registration stores a caller-chosen `api_token` for any node ID without an active token (new node, or after `forget_token`), with no authentication. That token then passes node-token routes (`/api/v1/turn/credentials`, `/api/v1/mesh/ca/revocations`). A node's own re-registration also undoes `forget_token`. Registration can also move an existing node to another host. | 02, 06, 13 |
| D3 | JWTs are not tied to the user record: a deleted user's JWT still reads `/api/v1/nodes` (only `/users/me` returns 404), and a role change keeps the old scopes until expiry (24 h). There is no revocation. | 09 |
| D4 | The node registry, focus and active scenario are not persisted. After a restart the registry is empty, a heartbeat from a known node returns 404, and `ozma-node`'s `heartbeat_loop` only logs the rejection and never re-registers, so a direct-registered node stays absent until it restarts. Token store, users, JWT key, scenarios and `vm_guest_ip` survive. | 11 |
| D5 | Activating a scenario whose bound node is offline returns 200 and becomes `active_scenario_id` while focus stays on the previous node. `active_scenario_id` also does not change on direct `POST /nodes/{id}/activate`. | 05 |
| D6 | `PUT /api/v1/users/{id}` allows self-update in the handler, but the auth middleware maps every `/api/v1/users/*` path except `/me` to admin, so a member cannot update their own profile. | 09 |
| D7 | Unvalidated input returns 500: registration with a non-JSON `display_outputs` (also `camera_streams`, `pci_devices`: unguarded `json.loads`), heartbeat with a non-string `node_id`. | 01, 03 |
| D8 | Token routes (`GET/PUT/DELETE /nodes/{id}/token`) return 404 for a node that has a stored token but is not registered (for example after a restart), so a leaked token cannot be revoked until the node registers again. | 11 |
| D9 | Removing the active node clears focus but publishes only `node.offline`; the contract expects `focus.changed`. | 12 |
| D10 | Capability lists merged on re-registration come out in hash-seed order (set union). Normalised by N7. | 02 |
| D11 | `PUT /nodes/{id}/owner` needs only write scope, does not check that the user exists, and has no per-node permission check (sharing does). | 15 |

## Route coverage

`--coverage` matches every executed request (path template and method)
against `reserved_routes` in `capabilities/core/core.json`, with per-method
scopes joined from `routes` (`scope`, or `auth: none` for public routes). All
26 reserved core routes in the nodes, tokens, focus, users/auth and status
groups are exercised on every method; `baseline/provenance.json` records the
status codes seen per method. Limits:

- The native session and Setup plan routes (`/nodes/{id}/sessions…`,
  `/setup-plans…`, `/session-availability`) proxy to the node's HTTP API, so
  only their controller-side rejections (unknown node 404, node without an API
  port 503) are replayed. Their success paths need a fake node and belong to a
  later replay.
- `/api/v1/seats` is replayed only with no nodes registered: with nodes it
  fetches each node's seat report over HTTP.
- Extension point contributions (TURN credentials and mesh CA fields on
  registration) are absent because mesh-connect is not constructed.
- Core routes outside these groups (audit, components, guests, keys, shares,
  UI, GraphiQL) are not part of C0.
