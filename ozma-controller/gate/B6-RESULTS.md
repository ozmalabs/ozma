# B6 gate results: generic capability selection, proven on grid and discovery

Recorded 2026-12-15 on branch `controller-migration/b6-generic-selection`
(on P1 `733d4ab04`), release build, with `gate/run_b6_gate.sh` (which runs
P1's `run_p1_gate.sh` unchanged first). Inputs: grid contract copy as P1;
discovery contract copy `capabilities/discovery/` (SHA-256s in
`PROVENANCE.md`); A4.4 contract at sdk-a44 `3a38e61` (revision 4, ABI 1.1),
whose normative HEAD, CORS, error profile, lease delivery, fencing and
hand-off rules this branch follows where they overlap; Python SDK sdk-b2
`da4ed41`; controller and worker interpreter `/usr/bin/python3` 3.12.3
(FastAPI 0.135.3, Starlette 1.0.0); rustc 1.100.1.

**Result: GATE PASS.**

| Gate item | Result |
|---|---|
| `cargo build`, `cargo clippy --all-targets -- -D warnings`, `cargo test` for the touched crates | pass: `ozma-capability` (59 tests), `ozma-controller` (27), and the dependents `ozma-capability-workload` (22), `ozma-grid` (9) |
| P1's gate, unchanged, through the generic mechanism | P1 COMPARISON PASS, B3 GATE PASS (python, rust), ROLLBACK PASS |
| Discovery split (Python worker, S-x) and rollback to legacy, one owner throughout | COMPARISON PASS, ROLLBACK PASS |
| HEAD and CORS vs main.py served directly, sample of routes | PARITY PASS: legacy tail identical (36 of 36); catalog routes 8 identical, 28 differ exactly as A4.4 requires, 0 unclassified |
| Legacy exclusion table vs candidates derived from main.py | `gen_service_map.py --check` PASS |

## What changed (how it works now)

### Selection and the switch procedure (`src/selection.rs`, `src/catalog.rs`)

Core-local `capabilities.<id>.implementation = legacy | python |
rust-process | rust-inproc` for every capability of the A3 map (25 IDs;
unlisted ones are `legacy`). A non-legacy value is accepted only where
`src/catalog.rs` has that implementation: grid (all three), discovery
(`python`). SIGHUP re-reads the file and switches every capability whose
implementation changed, one after another, each behind its own gate.
P1's `grid` section and `legacy_error_bodies` are still read as aliases, so
P1's gate runs unchanged; `rust_mode` is gone (`rust-process` and
`rust-inproc` are two implementations, switchable at run time).

`CapabilityManager::switch(to)` is the one procedure, for every capability
and every pair of implementations: close the gate (503 `unavailable` at the
edge) → drain (bounded) → fence the old owner (legacy stand-ins released
over the core-only control path, or supervisor drain/unregister/terminate
with confirmed exit, or in-process unload) → hand the leases off in the
host lease table (exclusive: one step, new epoch; shared: moved) and write
the storage marker and A4.4 epoch record → start the new owner and wait for
serving → open the gate. A failed start hands the leases back and restarts
the previous owner; a failed release leaves the gate closed. Each step is
journalled to `<state>/<id>/owners.jsonl` with the observed owners (stand-in
state from the launcher, supervisor status, workload records, in-process
generation, and now the capability's lease table entries). `grid.rs` keeps
only `GRID_ID`; its special cases are gone.

This is the A4.4 hand-off for `overlap: forbid` leases with one deviation:
A4.4 lets N+1 say `hello` (without leases) before N stops; the supervisor
starts a generation through `register` in one call, so B6 starts N+1 only
after N is fenced. The unavailable window is therefore N's drain plus N+1's
start (grid: 1.3 to 1.6 s as in P1; discovery: 0.06 to 0.44 s).

### Leases and their delivery (`src/delivery.rs`, `ozma-capability::leases`)

`delivery::plan` turns a manifest's lease requests and core-local policy
into planned leases: the host resource each takes (`ResourceKey`; storage by
directory, ports by the first word of the manifest name, so grid's
`udp:5353` and discovery's `udp:5353 (mDNS multicast, ...)` are one shared
resource) and the grant record in A4.4's `leaseGrant` shape.
`delivery::register_leases` produces the ABI 1.1 `register` `leases` (with
`epoch` on exclusive leases). The host negotiates ABI 1.0, so delivery stays
core-local, in this one module: `OZMA_LEASES` (P1's format, which
`ozma-grid` and both Python workers parse), the epoch through the storage
marker. When the host negotiates 1.1 the environment variable is replaced by
`register_leases`; nothing else changes.

Fencing: the core writes `.ozma-lease-epoch` (A4.4, decimal) and then P1's
`.ozma-lease.json` (`{capability, resource, holder, epoch}`) before starting
each owner; epochs continue from what is on disk and only increase. Owners
check the marker before every write (grid's `_save` in all three
implementations, the legacy stand-ins' `fence` method, discovery's
`AutoConfigureManager._save`). The check is cooperative, as A4.4 allows on a
conventional host; `Fenced::fault()` is `conflict`.

### Legacy exclusion, generic (`legacy/`)

`legacy/split_services.json` lists, per capability, the main.py services to
replace (`switchable`) or keep (`retained`, with the reason). The core passes
it to the launcher (`--split-services`); the launcher replaces each class in
main.py with a stand-in (`switchable()` in `ozma_legacy_capability.py`) that
records main.py's constructor arguments, holds no state, answers the 503
message `build_app` answers when the service is `None`, and builds, fences
and starts the real service only when the core grants the capability's
leases on `/_ozma/legacy/capability`. The core grants only while the
capability is `legacy`, and asks the launcher for the stand-ins' state at
every journal step. P1's `SwitchableGrid` is this, for `GridService`.

The table is derived, then reviewed: `legacy/gen_service_map.py` walks
main.py's AST (`var = Class(...)` for classes imported `from module import
Class`), maps each module to its owner with A3's `MODULE_TABLE`
(`tools/controller_migration/capability_map.py`), finds the `build_app`
keyword and the api.py guard `if <kw> is None: raise HTTPException(503,
"...")`, notes `data_dir=` (the storage keyword a stand-in substitutes) and
the `overrides.json` notes naming the module. Output for all 22 capabilities
that own main.py services: `legacy/service_map.generated.json`. `--check`
fails when a reviewed entry disagrees with main.py or a candidate of a
listed capability is neither switchable nor retained.

| Capability | Switchable | Retained |
|---|---|---|
| grid | `GridService` (`grid_svc`, storage `state` → `data_dir`, fence `_save`) | |
| discovery | `AutoConfigureManager` (`auto_configure_mgr`, storage `state` → `data_dir`, fence `_save`), `NodeReconciler` (`reconciler`) | `DiscoveryService`: feeds the core registry from mDNS and main.py wires its announcement and peer browser into WireGuard peering; needs the core's own registry, `identity.public_keys` and mesh-connect subscribing to `discovery.peer.*` first |

### Host lease table, route owner, async authenticator (`ozma-capability`)

See "Changes to `ozma-capability` to upstream" below.

### Edge (`src/edge.rs`, `src/cors.rs`)

For routes of catalog capabilities, whoever serves them (legacy included),
the edge now follows A4.4:

* **HEAD**: a route that lists only GET serves HEAD; the edge forwards GET
  without the idempotency key and drops the body, keeping status and
  headers (content-length kept). This replaces B3's 404 + `response stream
  overflow`. Note: B3/P1 recorded "FastAPI direct answers 405"; that holds
  for a bare FastAPI app, but main.py served directly answers **404**,
  because its router hands HEAD to the `StaticFiles` mount at `/` (measured
  here). The legacy tail keeps main.py's own answer (404).
* **CORS**: core-local `cors` policy, default the legacy `CORSMiddleware`
  configuration of `api.py:537` (`allow_origins=["*"]`,
  `allow_headers=["*"]`, no credentials, `max_age` 600). Preflights are
  answered at the edge and never forwarded (204 with the methods the
  matching routes serve, implicit HEAD included; 403 without CORS headers
  for a disallowed origin, method or header). On every other answer the
  capability's `access-control-*` headers are removed and the policy's
  added with `vary: origin`. P1's "edge gap" (no CORS on split routes) is
  closed: P1's `cors-get` probe now carries `access-control-allow-origin: *`
  in all four runs (its remaining difference is the unscrubbed `last_seen`
  in the body; P1's driver still labels it with the old classification).
* **error_profile** `legacy` (default) or `a4`, core-local, replacing
  `legacy_error_bodies`: the edge's own 401/403 (legacy bodies and exact
  scope rule, or A4 faults and the hierarchy). Capabilities always see A4.
* Before dispatching a split route the edge asks the host who owns it
  (`Host::route_owner`) and answers `unavailable` unless it is the selected
  capability, so a split route never falls through to the legacy tail
  without its credentials (for example after a worker's restart budget is
  spent).

The legacy tail keeps forwarding HEAD, OPTIONS and preflights to main.py
(B3 behaviour). A4.4 says preflights are never forwarded; applying that to
the ~900 legacy routes changes what every browser client of the legacy
controller sees (main.py answers preflights after its auth middleware, 401
without credentials) and is left for C1, with the legacy manifest at ABI 1.1.

### Core methods (`src/core_service.rs`)

`settings.get` per capability (values from `capabilities.<id>.settings`),
and `nodes.list`, `nodes.get`, and for `discovery` only (the contract's
allow-list) `nodes.upsert`, `nodes.remove`, checked against
`nodeRegistration`/`nodeId` and bridged to main.py's `AppState` on the
core-only path `/_ozma/legacy/core` (the launcher keeps the `AppState`
main.py builds). Topics a split capability publishes that the legacy event
bus carried (`Descriptor::legacy_events`: discovery's `device_discovered`)
are forwarded to `state.events` so the event WebSocket keeps them. Both are
transitional, like the credential pass-through, until the core owns the
registry (C lane).

## Gate run

### 1. P1's gate, unchanged

`run_p1_gate.sh` with its own configuration (P1's `grid` section, SIGHUP
rewriting `grid.implementation`), now executed by `CapabilityManager`:

| | Result |
|---|---|
| `http.json`, 42 steps | identical across legacy-1, python, rust, legacy-2 and equal to the fixture after N1/N2 |
| denied, events, unavailable-state | as P1 (legacy bodies at the edge for python/rust; 0 grid events; owner kill → 503 `unavailable`, recovery by the supervisor) |
| probes, 33 | 26 same, 7 classified as in P1. `head-state` now 200 in every run (A4.4 implicit HEAD; P1: 404 in every run); `cors-preflight` 204 in every run (edge preflight); `cors-get` headers identical in every run |
| B3 registration compatibility | GATE PASS for python and rust: OpenAPI identical (925 paths), 85 sampled routes 82 exact + 3 volatile-only |
| rollback rust → python → legacy | 4591 requests, 0 unexpected answers, 1199 committed claims, 0 lost, 0 phantom; every request audited once; 270 process samples with 0 moments of two grid workers; 15 journal entries, at most 1 live owner; windows 1.60 s and 1.30 s |

### 2. Discovery: split and compare

Fixture `capabilities/discovery/fixtures/http.json` captured by `b6_gate.py
series` against **main.py served directly** (uvicorn on 127.0.0.1:18381 in
the sandbox, auth on), with ten preloaded auto-configure devices. Then the
same series through the edge with discovery served by legacy (legacy-1),
by its Python worker with grid on the Rust worker (python), and by legacy
again (legacy-2). 24 steps: list/get/ignore/unignore/register/scan
auto-configure devices, the node the registration creates (read through
the legacy route), two nodes registered for the reconciler, reconciled list
before and after `bind`, `peers/discover`; plus 4 denied cases.

| | Result |
|---|---|
| 24 steps | equal to the fixture in all three runs (status, body, content-type); `node-after-register` in the Python run equal up to nested key order (D3) |
| 4 denied cases | equal: legacy 403 `insufficient_scope` (including the exact-scope rule for a write-only token on a read route) and 401 |
| 11 HEAD/CORS probes | identical across the three edge runs |
| audit | every discovery request audited once; in the Python run every capability answer came from `python` |

Normalisation: D2, `last_seen` and the random `node_enrollment_token` by
type; D3, key order inside `camera_streams` of the node that auto-configure
registers through `nodes.upsert`: the Rust host parses frames into
serde_json maps, which sort (the workspace has no `preserve_order`), the
residual P1 found for the Rust grid, here on the core path. D1 (a reset
from uvicorn) did not occur once the driver used one connection per case:
uvicorn closes the connection after the 500 of an unhandled exception.

Kept legacy defects, reproduced by the worker: `POST
/auto-configure/devices/{ip}/register` with a body that is not JSON and
`POST /reconciled_nodes/bind` without both keys answer 500;
`GET /peers/discover` answers 500 whenever a controller record is seen,
because `discover_controllers` registers a handler that zeroconf 0.154
calls with keyword arguments it does not accept
(`TypeError: _on_change() got an unexpected keyword argument 'zeroconf'`,
`discovery.py:432`).

### 3. Rollback rehearsal: discovery legacy → python → legacy

`b6_gate.py rollback`: controller started with discovery `legacy`; 4
writers toggling `ignore`/`unignore` on their own device, 4 readers listing
devices; config rewritten and SIGHUP sent twice; a sampler read `/proc` and
the workload records every 50 ms.

| | Result |
|---|---|
| requests | 4774: read 200 2201, read 503 184, write 200 2201, write 503 188 |
| answers other than 200 or 503 `{"detail": "unavailable"}` | 0 |
| devices whose final state is not their last committed write | 0 of 8 (2201 committed writes) |
| answered by | legacy 1892, python 2510, edge gate 372; every request ID in exactly one audit line |
| process samples with more than one discovery worker | 0 of 227 |
| journal entries with more than one live owner, or with the legacy stand-ins active while a worker lives | 0 of 15 |

| Switch | In flight at gate close → after drain | Unavailable | Storage epoch |
|---|---|---|---|
| legacy → python | 1 → 0 | 0.44 s (323 answers 503) | 1 → 2 |
| python → legacy | 0 → 0 | 0.06 s (49 answers 503) | 2 → 3 |

Journal (both switches): `switch-begin` (one live owner) → `gate-closed`
(gate none) → `drained` → `released` (no live owner) → `lease-granted` (new
epoch, no live owner) → `serving` (one live owner, gate open).

### 4. HEAD and CORS parity with main.py served directly

`b6_gate.py parity-collect` against main.py directly and against the edge
(grid `rust-process`, discovery `python`), 9 cases on each of 8 paths: 4
catalog routes (grid `/state`, `/desks`; discovery `/auto-configure/devices`,
`/reconciled_nodes`) and 4 legacy routes (`/api/v1/nodes`, `/status`,
`/scenarios`, `/health`); compared on status, the CORS headers, `vary`,
`allow`, `content-type`, and error bodies.

| | Count |
|---|---|
| legacy-tail answers identical | 36 of 36 |
| catalog-route answers identical | 8 (GET without Origin; HEAD without credentials: 401 legacy body) |
| catalog-route answers that differ as A4.4 requires | 28: HEAD 200 with the GET headers (main.py 404); preflight 204 with the routes' methods or 403 (main.py 401 without credentials, 200 with all seven methods after its auth); `vary: origin` added and CORS on the edge's own 401 (main.py's auth middleware sits outside CORSMiddleware) |
| unclassified | 0 |

## Changes to `ozma-capability` to upstream to the B1 branch

Commit `db4faf331`, additive except one public field type:

1. `leases` (new module): `LeaseTable` (`grant`, `hand_off`, `release`,
   `release_all`, `holders`, `epoch`, `seed_epoch`, `snapshot`),
   `ResourceKey`, `Holder`, `Grant`, `LeaseError`; `StorageMarker`
   (`read`, `write` also writing `.ozma-lease-epoch`, `read_epoch`,
   `for_grant`, `check` → `Box<Fenced>`), `Fenced::fault()` = `conflict`.
2. `host`: `Host::route_owner(method, path) -> RouteLookup` (`Core`,
   `Capability(RouteOwner { capability, generation, route, connected })`,
   `MethodNotAllowed`, `NotFound`); `http()` now uses the same private
   resolution, behaviour unchanged.
3. `edge`: `AsyncAuthenticator` (async-trait), `Blocking` adapter,
   `Edge::with_async_auth`; **`Edge::auth` is now
   `Arc<dyn AsyncAuthenticator>`** (the only breaking change; `Edge::new`
   still takes a synchronous `Authenticator`, so existing callers compile).

## What a further capability needs

Per capability, in order (also in `README.md`, "Splitting a further
capability"):

1. the contract copy with `PROVENANCE.md`;
2. an implementation: a Python worker (handlers copied from `api.py`
   without `_require_scope`; main.py objects replaced with contract calls)
   and/or a Rust crate;
3. one `Descriptor` in `src/catalog.rs` (manifest, worker, legacy storage
   location per storage resource, legacy event types);
4. its entry in `legacy/split_services.json`, every `gen_service_map.py`
   candidate either switchable (with `storage` and `fence`) or retained
   with a reason, `--check` passing;
5. the core methods it requires: today only `settings.get` and the bridged
   `nodes.*` exist. Every one of the other 22 generated manifests (media has
   none yet) requires core methods that do not exist (`focus.*`,
   `secrets.*`, `nodes.http`, `nodes.credential.*`, `identity.*`, `users.*`,
   `extensions.register`, `settings.set`; 20 of them) or another
   capability's contract (broadcast, voice, and 12 of the 20 too), which is
   the real gate for broad migration;
6. a gate like `b6_gate.py`: fixtures from main.py served directly, a series
   per implementation, a rollback rehearsal.

## Remaining gaps

* ABI 1.1 is not negotiated by the host or the SDK, so lease records,
  `ping`, `readmit` and the other 1.1 wire features are not on the wire;
  `delivery::register_leases` is ready but unused. A4.4's egress records
  list resolved `{protocol, host, port}`: a local egress profile with a CIDR
  wider than one address or a wildcard port (`192.0.2.0/24:7380`,
  `0.0.0.0/0:*`, P1's default) has no record form (reported by
  `register_leases`); to raise with A4.4.
* Hand-off starts N+1 after N is fenced (see above), so switches are not
  zero-downtime.
* Legacy tail: HEAD, OPTIONS and preflights still go to main.py.
* Nested key order through the Rust core (D3) needs `preserve_order` or a
  raw-value pass-through in the host.
* The discovery worker polls `nodes.list` every second (one audit line per
  call); a `node.*` subscription would replace it once the core publishes
  registry events.
* `DiscoveryService` stays in legacy (see the table); the worker's
  `peers/discover` skips this controller's announcement by local address and
  API port rather than by the record it registered.
* `NodeReconciler`'s explicit bindings are memory only (legacy too) and do
  not survive a switch.
* Changing a capability's storage, egress or port policy still needs a
  restart (the launch specs carry the grant).

## Reproduce

```bash
cargo build --release -p ozma-controller -p ozma-grid
ozma-controller/gate/run_b6_gate.sh /tmp/ozma-b6-gate    # about 9 minutes
cargo test -p ozma-capability -p ozma-controller          # OZMA_CAPABILITY_PYTHON=/usr/bin/python3
cargo clippy -p ozma-capability -p ozma-controller --all-targets -- -D warnings
```

Reports: `/tmp/ozma-b6-gate/p1/` (P1: `report-p1.md`, `report-b3-*.md`,
`rollback.md`), `/tmp/ozma-b6-gate/b6/` (`report-discovery.md`,
`report-parity.md`, `rollback.md`, `rollback-owners.jsonl`,
`service-map.txt`, per-run logs).
