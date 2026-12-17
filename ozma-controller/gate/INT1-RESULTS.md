# INT-1 results

INT-1 integrates the Rust controller core into `ozma-controller` on branch
`controller-migration/int-1`, based on B1.1 (`b3a568390`): C1 auth, C2 node
registry, C3/C3.1 focus, C4/C4.1 key store and X.509 mesh CA, served in one
binary in front of the legacy Python controller. Recorded 2026-12-15, release
build, on a shared host (load varies, so latency numbers are noisy).

## Gate results

### Before the edge lookup change (binary at `c0b60d8db`)

| gate | result |
|---|---|
| build, clippy `-D warnings`, `cargo test` for the 7 core crates | clean (42 test binaries) |
| C0 replay (`gate/int1/run_replay.sh`) | PASS: scenarios 01-16 all judged; every difference is a C1 or C2/C3 D-fix or an allowed difference |
| B6 gate with P1 (`gate/run_b6_gate.sh`, `gate/run_p1_gate.sh`) | PASS: comparison, parity, rollback, P1 B3 Python and Rust, service map check |
| B3 gate (`gate/run_gate.sh`) | PASS, auth off and auth on |
| registration compatibility | PASS |
| C1 gate (`ozma-controller-auth/gate/run_gate.sh`) and C1 `compat.py` (56 checks) | PASS |
| C4 gate with `compat_mesh_ca.py` (51/52, 30/30) | PASS, 0 failures with both interpreters |

Allowed differences through the integrated binary:

- A1: event topics carry the core names (`org.ozma.controller.core.node.registered`
  where main.py sent `node.online`).
- A7, EDGE-WS-AUTH: an event WebSocket without a token is refused with 401
  at the edge; main.py answered 403.
- INT1-D3 (B6 gate): a write-only token whose subject is no user now gets
  401, because the core checks every token's subject against the user store.

### Reruns after the edge lookup change (binary at `5b723b2fa`)

The change in `src/edge.rs` resolves the core route set once per request
(plus one GET lookup for HEAD) and passes the verdict to `prepare_routed`,
where the old code looked it up again in `prepare`. Every branch gives the
same verdict as before: `core_head` is still "HEAD, no HEAD route, a GET
route", the legacy fall-through is only reached when the method has no core
route, and `dispatch_core` only runs for core routes (for HEAD, after the
method is rewritten to GET). Kept.

| check | result |
|---|---|
| `cargo build -p ozma-controller --release` | clean |
| `cargo clippy -p ozma-controller --all-targets -- -D warnings` | clean |
| `cargo test -p ozma-controller` | all pass (23 unit, 1 + 4 + 2 + 1 integration) |
| B3 gate, auth off | PASS; 85 routes sampled (82 exact, 3 volatile-only); `/openapi.json` byte-identical (925 paths) |
| B3 gate, auth on | PASS |
| C0 replay | PASS; `report.md` identical to the run before the change (same differences, same explanations); direct reference 0 differences |
| C0 replay smoke after removing the machine paths (11, 12) | per-scenario comparisons identical to the full run |

B3 latency, auth off, 500 rounds (before the change in brackets):

| mix | edge p50 | edge p99 | added p99 |
|---|---|---|---|
| sequential (4 routes) | 3.17 ms (3.28) | 5.06 ms (11.86) | +3.10 ms (+10.47) |
| concurrent, 16 clients | 47.86 ms (48.83) | 136.96 ms (147.12) | +36.79 ms (+21.49) |
| `/openapi.json` | 29.40 ms (58.18) | 32.93 ms (81.06) | +21.38 ms (+73.08) |
| `/api/v1/nodes` (core) | 0.45 ms (0.64) | 0.69 ms (1.95) | -1.01 ms (+0.88) |
| `/api/v1/nodes/heartbeat` (core) | 0.51 ms (0.72) | 1.20 ms (3.11) | -1.25 ms (+1.57) |
| `/api/v1/status` (legacy) | 3.49 ms (5.94) | 4.82 ms (14.16) | +3.21 ms (+13.28) |
| `/health` (legacy) | 4.23 ms (6.88) | 6.12 ms (14.97) | +4.67 ms (+14.10) |

Core routes are now faster through the edge than main.py direct. The legacy
routes' added p99 is back in the +2.3 to +4.7 ms range of the B3 runs; the
larger numbers before the change are mostly host load.

### Focus switch latency (`gate/int1/run_focus_latency.sh`, 2000 switches)

Two nodes registered with the C0 node wire, then alternating
`POST /api/v1/nodes/{id}/activate` through the integrated binary (open
profile), timed at an HTTP client on loopback. After each switch,
`GET /api/v1/status` (a legacy route reading the mirrored registry).

| run | activate p50 | activate p99 | activate max | status p50 | status p99 | status showing the old focus |
|---|---|---|---|---|---|---|
| 1 | 0.410 ms | 0.630 ms | 1.739 ms | 5.281 ms | 7.622 ms | 0 / 2000 |
| 2 | 0.403 ms | 0.569 ms | 1.171 ms | 5.211 ms | 7.286 ms | 0 / 2000 |

C3.1 measured p99 8-13 µs in-process for the switch itself; the rest of the
HTTP number is the client, loopback and the edge. The core's input-routing
hook logged 2001 routes in run 1 (one per switch, plus the first
registration). Read-your-writes holds: the legacy registry mirror never
showed the previous focus.

### Workspace tests

`cargo test --workspace --exclude ozma-zigbee --no-fail-fast` at
`563832b6e`, with the main checkout's `sdk` linked in for
ozma-protocol-proto, ozma-device-ir and ozma-firmware-core (restored to the
empty gitlink directory afterwards): 4958 passed, 1 failed, 94 ignored.

| failing test | cause | predates INT-1 |
|---|---|---|
| `ozma-node` `rpa::tests::tesseract_runner_caps_stdout_and_stderr_while_draining` | `Spawn(ExecutableFileBusy)`: ETXTBSY when a test spawns a fake executable it has just written while a parallel test forks | yes. `ozma-node` is unchanged between `b3a568390` and INT-1, the test passed 3 of 3 reruns, and at base 30 runs of `cargo test -p ozma-node --lib` failed 3 times with the same ETXTBSY class (`host_surfaces::...storage_health_routes...`, `host_surfaces::...smart_endpoint...`, `serial::...dial_at_helper...`) |

`ozma-capability/tests/python_interop.rs` (known flaky, about 20% at base)
passed in this run.

## Merge conflicts

- `controller-migration/c4-keystore` at `edc0dcdb7` (C1, C4, C4.1):
  - `ozma-controller/src/edge.rs`: `ControllerEdge` keeps B6's split path and
    C1's `core_auth`; local login is checked before the split path.
  - `server.rs`: B6 plans, lease table and catalog managers kept; C1's
    core-auth setup feeds the edge; B6's `ControllerCore` falls back to the
    C1/C4 core services for `users.*`, `secrets.*` and `identity.*`; the
    host's legacy credential pass-through set is filled only without
    `--core-auth`.
  - launcher: B6 stand-ins and registry bridge kept next to C1's
    `CoreIdentityShim` and per-class tunnels; both option sets parsed.
  - `lib.rs`, `Cargo.toml`, `README.md`, `Cargo.lock`: both sides.
  - Adapted to the B1.1 host (A4.4/A4.5): `Authenticated` carries
    `auth_method`, `CoreCall` carries `timeout_ms`, `Lease` carries `overlap`;
    with `--core-auth` the legacy manifest is ABI 1.1, node-credential routes
    list principals `[user, node]`, and the launcher's control paths are
    core-only `auth: none` routes.
- `controller-migration/c3-focus` at `b9da3ed91` (C2, C3, C3.1, N3):
  workspace member list (both kept) and `Cargo.lock` (regenerated, no
  version changes).

## Commits (on `b3a568390`)

| commit | subject |
|---|---|
| `edc0dcdb7` | merge: C1 auth, C4 key store and C4.1 X.509 mesh CA into INT-1 |
| `b9da3ed91` | merge: C2 node registry, C3 focus, C3.1 and N3 into INT-1 |
| `6be6c1a39` | fix(controller-auth): send auth-disabled and WireGuard callers as user principals |
| `73a779760` | feat(controller-core): seal node tokens at rest and mirror the Python layout |
| `a45c1c474` | feat(controller): serve core auth, nodes, tokens and focus in one binary |
| `703654f33` | feat(controller): make main.py's node registry a client of the core |
| `4f2c7545e` | fix(controller): answer legacy HEAD requests under the ABI 1.1+ SDK |
| `7f6465611` | feat(controller): apply implicit HEAD and CORS to core routes at the edge |
| `46d08df30` | test(controller): classify core-owned routes and D3 in the B6 gate |
| `18e1086c7` | test(controller): accept the core topic names and EDGE-WS-AUTH in the B3 gate |
| `93eeb3e71` | test(controller-auth): leave the core key store's own files out of the C1 export |
| `c0b60d8db` | docs(controller): describe the integrated core (INT-1) |
| `5b723b2fa` | perf(controller): look up the core route once per request at the edge |
| `563832b6e` | test(controller): add the INT-1 C0 replay and focus latency gate |
| (this file) | docs(controller): record the INT-1 gate results |

## C6: what the legacy shim still does

- Auth shim: the JWT marker, the WireGuard mapping, node principal tokens
  read from the Python store, the IdP session taken from the core, re-reading
  `users.json`, and replaying `user.*` events.
- `CoreRegistryShim`:
  - an `AppState.nodes` mirror, refreshed per request and per event;
  - add, remove and `set_active` call the core; the token setters are no-ops;
  - `NodeTokenStore` is read-only with `--legacy-node-tokens`;
  - `ScenarioManager` goes through core focus;
  - the routing graph is built from mirror diffs;
  - main.py's HID follows the mirror, while the core's input-routing hook
    only logs;
  - the GraphQL, onboarding and notifications consumers no longer get the
    legacy `node.online`, `node.offline` and `node.switched` events.
- Transitional core methods `legacy.nodes.snapshot` and `focus.set_scenario`.
- B6 stand-ins and `legacy.events.put`.
- Dropping `content-length` on legacy HEAD answers.
- The SDK hello-race workaround.
- Python's `MeshCaIssuer` must stop rotating once its CA is imported into
  the core.

## Remaining G-core blockers

- C5: full state import into the core and the reverse export.
- C6: remove the shims above, turn off `--legacy-node-tokens`, move JWT
  issuing and the mesh CA to the core, and C1's open items (the 4
  credential-forward routes, audit appends, `api_origin`).
- C7: the core contract operations the 25 manifests require, and the C4.1
  field-name mismatch.
