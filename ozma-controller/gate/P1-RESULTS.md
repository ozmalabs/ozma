# P1 gate results: grid through one edge, three implementations

Recorded 2026-12-15 on branch `controller-migration/p1-grid` at `4859c9dbf`
(on B3 `c4b9b5466`), release build, with `gate/run_p1_gate.sh`. Inputs: grid
contract copy `capabilities/grid/` (SHA-256s in `PROVENANCE.md`), A4.3
contract at sdk-a4 `87ddfe8`, Python SDK sdk-b2 at `da4ed41` (head, with the
SSE streaming fix). Controller and Python grid interpreter `/usr/bin/python3`
3.12.3 (FastAPI 0.135.3, Starlette 1.0.0, zeroconf 0.154.0, uvicorn 0.42.0);
rustc 1.100.1. Host load average 16 to 22 on 24 cores.

**Result: GATE PASS.** Comparison PASS, denied access PASS, registration
compatibility PASS for both split implementations, rollback rehearsal PASS,
`cargo build`, `cargo clippy --all-targets -- -D warnings` and `cargo test`
pass for `ozma-grid` and `ozma-controller`.

## What ran

| Run | `grid.implementation` | Grid served by |
|---|---|---|
| (a) `legacy-1`, `legacy-2` | `legacy` | the Python controller (legacy capability), `GridService` inside main.py |
| (b) `python` | `python` | `capabilities/grid-python/ozma_grid_capability.py`: `controller/grid.py` unchanged, grid handlers from `api.py`, B2 SDK, own worker process |
| (c) `rust` | `rust` (`rust_mode: process`) | `ozma-grid-capability` (crate `ozma-grid`), own worker process |

All four runs are the same `ozma-controller` binary and edge, with the full
`controller/main.py --virtual-only` as the legacy capability, auth enabled
(`OZMA_AUTH=1`). Each run: B3's `gate.py collect` (OpenAPI, 85 sampled
routes, edge cases, node registration, heartbeat, TURN, event WebSocket),
then `p1_gate.py series`: the 42 steps of `fixtures/http.json` in order, the
11 cases of `fixtures/denied.json`, `fixtures/events.json`, 33 probes outside
the fixtures. Two legacy runs bracket the split runs so B3's comparison can
tell volatile values from differences.

### Sandbox

As B3's gate, plus controlled Desks: `unshare` (user, network, PID
namespace) puts the fixture Desk addresses 192.0.2.10 and 192.0.2.11, a third
Desk 192.0.2.12 outside the egress profile, and 10.200.0.5 (a WireGuard
bypass source) on loopback, and nftables redirects their port 7380 to Desk
stubs on 18391 to 18393 (`gate/desk_stub.py`). Nothing binds 7380; the API
listens on 127.0.0.1:18380 inside the namespace. Then bubblewrap drops to the
invoking user with a minimal `/dev` and tmpfs `/run` and `/var/lib`. Each run
has its own `controller/` copy from `HEAD`, core state, HOME and grid storage
under `/tmp/ozma-p1-gate`. The running controller and real state were not
touched.

The fixtures were captured without the health loop. Through the deployed
controller the loop runs every 5 s in all three implementations, so the
stubs make it deterministic: both Desks answer, and Desk B stops answering
just before step `desk-update-any-attribute` sets it offline, so it stays
offline as the fixture expects.

### Principals and authentication

As the fixtures: `read` is a legacy `guest` user (scopes `[read]`), `write` a
`member` (`[read, write]`), `admin` the password token (`[read, write,
admin]`; the fixture's `admin` holds `[admin]`, equivalent under both scope
rules). All tokens are issued by the legacy controller through
`/api/v1/auth/token`. The legacy JWT key is an operator-provisioned raw seed
(`OZMA_JWT_KEY_FILE`).

(a): the legacy capability authenticates, as in B3 (credential pass-through).
(b), (c): the edge authenticates with **the legacy JWT validation through a
core-local shim** (`src/auth.rs`, not a test authenticator): Ed25519 `EdDSA`
over `header.payload` with the public half of the same seed, `exp`, `sub`
and `scopes` required, scopes reduced to `read`/`write`/`admin`; auth-off
and WireGuard-bypass rules as `auth_middleware`. The principal
(`user`, `legacy:<sub>`) and scopes are forwarded in the A4 context; the
host strips `authorization` before the worker. With `legacy_error_bodies`
(default until C1) the edge applies the legacy scope rule (admin implies
everything, otherwise exact; `write` does not imply `read`) and answers with
the legacy 401 and 403 bodies.

## Routing decision

The edge routes by precedence; the legacy manifest is unchanged. The grid
manifest's templates are static from `/api/...`, the legacy routes are the
tail `/{rest:path}`, so the grid route wins at the first segment, and the
A4.3 conflict rule (same shape and a shared method) never fires between
them: `verify_set([legacy, grid])` passes for all three grid manifests
(`grid::tests::manifests_keep_the_contract_and_pass_the_set_rules`).
Excluding the grid templates from the legacy manifest is not possible in the
A4 grammar (no negation; enumerating the other ~900 legacy paths would tie
the manifest to every controller revision). Methods and paths the grid
manifest does not list (HEAD, OPTIONS, PATCH, a trailing slash) keep
resolving to the legacy tail, as in (a).

The legacy capability stops serving grid state with it: the launcher
replaces `main.GridService` with a switch that holds no state and answers
503 `Grid service not available` (what `build_app(grid=None)` answers) until
the core grants it the storage lease on a core-only control path. The core
does that only for `grid.implementation = legacy`.

## Comparison (a) vs (b) vs (c)

`gate/p1_gate.py compare` over `legacy-1`, `python`, `rust`, `legacy-2`:

| | Count | Result |
|---|---|---|
| `http.json` steps | 42 | 42 identical across the four runs (status, `content-type`, body bytes after N1, key order included); 42 match the fixture after N1 and N2 |
| faults per step | 42 | identical: `none` for every step (the 500s, 400s and 404s are handler answers, as in the fixture) |
| `denied.json` cases | 10 + `unavailable-state` | 9 write routes with the `read` principal: 403 `{"detail": {"code": "insufficient_scope", "message": "Scope 'write' required"}}`, fault `denied`; unauthenticated POST: 401 `{"error": "Authentication required", "auth_enabled": true}`; identical in all runs and equal to `legacy_response`; state unchanged by the denied requests in every run |
| `unavailable-state` | 4 runs | owner process SIGKILLed (main.py in (a), the grid worker in (b), (c)): 503 `{"detail": "unavailable"}`, fault `unavailable` (`edge_expected`); the request already on the dead connection got 504 `uncertain`; recovered by the supervisor in 5.8 / 6.3 s (a), 1.8 s (b), 0.27 s (c); state after recovery equal to state before |
| events | 42 steps | 0 events from any step in any run (event WebSocket: only the initial `snapshot`; grid events on the core bus: 0), as `events.json` expects |
| audit | 96 to 120 grid requests per run | every request ID audited once, by one implementation |

Who answered the denied requests differs, the answers do not: the legacy
capability in (a), the edge (`edge-auth`) in (b) and (c).

### Normalisation

- N1: values the fixture lists as volatile (`last_seen`, `claimed_at`,
  `time.monotonic()`) are compared by type.
- N2: `/grid_name` is `Ozma Grid` in every deployed run: main.py cannot set
  the grid name (legacy defect 8); the fixtures used `Fixture Grid`. Runs are
  compared with each other unchanged, with the fixture after substitution.
- N3: denied and unauthenticated requests are compared with the fixture's
  `legacy_response`, which is what the edge answers with
  `legacy_error_bodies`. The A4 bodies of `edge_expected` (`{"detail":
  "denied"}`, `{"detail": "unauthenticated"}`) are checked with the option
  off by `cargo test -p ozma-controller --test grid`
  (`a4_error_bodies_without_legacy_compatibility`).
- N4: `unavailable-state`: `legacy_response` (`Grid service not available`)
  is the no-grid build; under the core, "not serving" is the owner gone, and
  the answer is `edge_expected`.

### Differences and their classification

The nine legacy defects are all kept by the Python and Rust workers; no
fixture marks a fix as intended, and every defect visible in the fixtures
(1 to 5, 6 via N1) replays identically. Defects 7 to 9 are kept by
construction (health poll without credentials, announced port 7381, no
`feed_offline` event). One further legacy defect was found while porting
and is kept: `_do_failover` saves only when it transferred a claim, so claims
it dropped come back after a restart.

Probes outside the fixtures, 33 in each run: 26 identical, 7 differ.

| Probe | (a) legacy | (b) Python | (c) Rust | Classification |
|---|---|---|---|---|
| `cors-get` (GET with `Origin`) | `access-control-allow-origin: *` | none | none | **edge gap**: CORS comes from the legacy app's `CORSMiddleware`; split-out routes get none and the edge adds none |
| `egress-outside-profile` (Desk at 192.0.2.12, outside `grid-desks`) | polled, online | not contacted, offline | not contacted, offline | **intended (lease enforcement)**: the `desk-health` network lease; not a defect fix, the legacy controller has no egress policy |
| `unicode-get` (Desk with `marks: {"z": 1, "a": 2}`) | `{"z": 1, "a": 2}` | same as (a) | `{"a": 2, "z": 1}` | **residual (Rust)**: request values are serde_json values with sorted maps (workspace has no `preserve_order`); record and top-level keys keep Python's order |
| `bigint-get` (`priority: 2**70`) | `1180591620717411303424` | same as (a) | `1.1805916207174113e+21` | **residual (Rust)**: integers beyond 64 bits become f64 |
| `nan-register` (`priority: NaN`) | 200, stored | 200, stored | 500, nothing stored | **residual (Rust)**: Python `json.loads` accepts NaN |
| `nan-list` | lists `desk-nan` with `priority: null` | same as (a) | no `desk-nan` | follows from `nan-register` |
| `after-method-attribute` (any write after `PUT {"to_dict": 1}`) | 500 | 500 | 200 | **residual (Rust)**: Python sets the method on the DeskInfo object, every later save fails until restart; Rust refuses the PUT (500) without changing anything |

Identical in all runs, among others: HEAD (404, through the legacy tail in
every run), PATCH 405, trailing slash 404, `%2F` in a parameter re-routing as
FastAPI does (`desk-b%2Ffailover-candidates` → the failover route),
`%20` decoding, a `[write]`-only token on a read route (403, legacy rule),
an expired token (401), the WireGuard bypass from 10.200.0.5 without
credentials (200), `PUT {"desk_id": ...}` (500, `**kwargs` collision), a
UTF-8 BOM body (accepted), repeated query keys (last wins), a
`content-type` with `charset` on the claim release (body ignored, defect 4),
integer Desk IDs (stored, `GET /desks/7` 404, `DELETE /desks/7` leaves it),
string priorities in the failover sort.

Approximations in the Rust grid not probed (listed in `ozma-grid/README.md`
and the code): the sort raises when any two priorities are not comparable
(Python's timsort may compare fewer pairs); dunder keys in `PUT` are refused
as a whole; a 3xx health answer counts as alive without following the
redirect; urllib's `http_proxy` handling is not reproduced; libmdns
announces on all non-loopback interfaces unless `_local_ip()` finds one.

## Node registration compatibility with grid split out

B3's `gate.py compare` with (b) and (c) as "edge" and the two legacy runs as
the baseline (`report-b3-python.md`, `report-b3-rust.md`): **GATE PASS** for
both. `/openapi.json` identical (925 paths, 731653 bytes); 85 sampled routes
across 23 capabilities: 82 exact, 3 volatile-only (`/api/v1/components`,
`/api/v1/apps`, `/api/v1/compliance/soa`, as in B3); the four grid GETs
(`/api/v1/grid/{claims,desks,feeds,state}`), served by the split
implementation, are exact; all 8 edge cases exact; node register
volatile-only, heartbeat exact, TURN credentials exact (401); registered
node listed; auth probes exact; event WebSocket `snapshot` then
`node.online` for the probe node, 403 without token, same as the baseline.

## Rollback rehearsal

`p1_gate.py rollback` (`rollback.md`, `rollback-owners.jsonl`): controller
started with `grid.implementation = rust`; 4 writers (unique claims) and 4
readers (`GET /state`) ran continuously; the core config was rewritten and
SIGHUP sent for rust → python, then python → legacy; a sampler read
`/proc` and the workload records every 50 ms.

| | Result |
|---|---|
| requests | 4813: read 200 1350, read 503 1101, write 200 1288, write 503 1074 |
| answers other than 200, 503 `{"detail": "unavailable"}` (gate) or 504 `uncertain` | 0 |
| committed claims (200) missing from the final state | 0 of 1288 |
| claims in the final state no committed request made | 0 |
| answered by | rust 968, python 1109, legacy 561, edge gate 2175; every request ID in exactly one audit line, with one implementation |
| process samples with more than one grid worker alive | 0 of 273 |
| journal entries with more than one live owner | 0 of 15 |

| Switch | In flight at gate close → after drain | Unavailable window |
|---|---|---|
| rust → python | 7 → 0 | 1.65 s (1218 answers 503) |
| python → legacy | 4 → 0 | 1.29 s (957 answers 503) |

Owner journal for python → legacy (`<state>/grid/owners.jsonl`, abridged;
`live` is observed at each step: the launcher's switch state, supervisor
status, live workload records):

| Step | Live | Gate | Supervisor (grid) | Legacy switch |
|---|---|---|---|---|
| switch-begin | python (generation 3, pid 7467) | python | running / 3 | inactive |
| gate-closed | python (generation 3, pid 7467) | closed | running / 3 | inactive |
| drained (0 left) | python (generation 3, pid 7467) | closed | running / 3 | inactive |
| released | none | closed | stopped / 3 | inactive |
| lease-granted (epoch 3, holder legacy) | none | closed | stopped / 3 | inactive |
| serving | legacy | legacy | stopped / 3 | active |

rust → python has the same shape (rust generation 2, pid 7421 → stopped,
epoch 2 to python, python generation 3, pid 7467). The storage lease marker
moved epoch 1 (rust) → 2 (python) → 3 (legacy); the same `grid_state.json`
was read by each owner in turn.

In-flight work: all 11 requests in flight at the two gate closes completed
(committed) before the old owner stopped; none was cut off, so no `uncertain`
arose during the switches. The `uncertain` path is shown by the owner kills
above (504 for the request on the dead connection) and by the host's
fencing tests in `ozma-capability`.

## Cargo

| Crate | `cargo build` | `cargo clippy --all-targets -- -D warnings` | `cargo test` |
|---|---|---|---|
| `ozma-grid` (new) | pass | pass | 9 passed (7 unit; 2 fixture: all 42 `http.json` steps against the handlers in isolation, reading Python-written state) |
| `ozma-controller` (changed) | pass | pass | 20 passed (14 unit, 4 `tests/edge.rs`, 2 `tests/grid.rs`: Rust in process and Python worker behind the edge, JWT shim, legacy and A4 error bodies, rust → python → rust under a writer with no lost claim and one owner per journal entry) |

`ozma-capability` and `ozma-capability-workload` are unchanged.

## Found along the way (not P1 defects)

- HEAD on any GET-only route through the B3 edge answers 404 with an empty
  body and logs `response stream overflow` (seen in every run, baseline
  included); FastAPI direct answers 405. B3 edge issue, not changed here.
- The Python worker logs a traceback for each 500 although the response is
  correct (Starlette re-raises after `ServerErrorMiddleware`; the SDK logs
  it as a handler failure).
- The Python grid worker exits with 143 on stop (SIGTERM arrives before its
  loop ends after `unregister`); the supervisor records a confirmed stop.

## What this shows is missing for broad migration

Contract (A4):

- **Lease delivery.** Leases are declared but there is no record that grants
  one to a worker: P1 hands the storage directory, settings name, mDNS grant
  and resolved egress profile over in a core-local `OZMA_LEASES` variable.
- **Fencing for exclusive storage.** No epoch or fencing token in the
  contract; P1 adds a marker file that owners check before each write.
- **Hot swap vs exclusive leases.** `activate`'s atomic swap starts the new
  generation (which loads state) before the old one drains; with an
  exclusive storage lease that is two owners. P1 uses stop-then-start behind
  a gate (1.3 to 1.7 s unavailable). A lease hand-off in the lifecycle is
  needed for zero-downtime switching.
- **Scopes and error bodies.** A4's scope hierarchy (`write` ⊇ `read`) and
  fault bodies differ from the legacy controller's; P1 keeps legacy rules and
  bodies at the edge until C1. Deciding the client-visible bodies is open.
- **Implicit HEAD and CORS.** Manifests list GET only; Starlette adds HEAD and
  the legacy app adds CORS. Both belong to the edge and are not specified.
- Principal IDs stay unqualified text (`legacy:<sub>`), as A4 records.

SDK (B2 Python):

- No API for granted leases; the worker reads the environment itself. Egress
  is "the host's" per the SDK, but the native backend cannot enforce it, so
  each worker checks destinations itself.
- S-x for other capabilities means extracting handlers from `build_app`'s
  closures (grid's 15 were copied verbatim); every capability needs that.
- Handler 500s after Starlette's own response are logged as failures.

Crates (`ozma-capability`):

- No lease table or grant API in the host; the controller keeps grid's.
- The edge needs the route owner before dispatch (to choose credential
  handling); P1 re-resolves with the matcher in the controller instead of a
  host query.
- `Authenticator` is synchronous: fine for JWT, not for revocation checks
  or remote token introspection.
- Rust capabilities cannot reproduce Python's key order for nested client
  objects without an order-preserving value type.

Edge (`ozma-controller`):

- The JWT shim, the legacy scope rule and legacy bodies are transitional
  copies of `auth_middleware`; C1 core authentication replaces them.
- The legacy app has to be stopped from owning each split-out service: P1
  patches `main.GridService` in the launcher. Each capability needs its own
  switch, or main.py has to build services conditionally.
- CORS, the Host-header service proxy and other legacy middlewares do not
  apply to split-out routes.
- Selection, leases and switching are grid-specific (`GridManager`); for
  more capabilities they need to become per-capability core configuration,
  and `rust_mode` changes still need a restart.
- HEAD through the edge (above).

## Reproduce

```bash
cargo build --release -p ozma-controller -p ozma-grid
ozma-controller/gate/run_p1_gate.sh /tmp/ozma-p1-gate   # about 5 minutes
cargo test -p ozma-grid -p ozma-controller
cargo clippy -p ozma-grid -p ozma-controller --all-targets -- -D warnings
```

Reports: `/tmp/ozma-p1-gate/report-p1.md`, `report-b3-python.md`,
`report-b3-rust.md`, `rollback.md`, `rollback-owners.jsonl`; per-run data in
`<label>.json` and `<label>/` (controller and worker logs, core state).
