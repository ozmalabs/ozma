# C1 gate results

Recorded 2026-12-15 on branch `controller-migration/c1-auth` (on B3
`c4b9b5466`), release build, `/usr/bin/python3` 3.12.3 with the C0 baseline
versions (FastAPI 0.135.3, Starlette 1.0.0, Pydantic 2.12.5, PyNaCl 1.5.0),
`ozma_capability` from sdk-b2 at `da4ed41`. Sandboxes as in B3's gate
(bubblewrap: own network and PID namespace, loopback only, minimal `/dev`,
tmpfs `/run` and `/var/lib`), controller copied from `HEAD`, never port 7380,
never the running controller or its state.

## Build, lint, tests

| Command | Result |
|---|---|
| `cargo build -p ozma-controller-auth -p ozma-controller` | ok |
| `cargo clippy -p ozma-controller-auth -p ozma-controller --all-targets -- -D warnings` | ok, no warnings |
| `cargo test -p ozma-controller-auth` | 45 passed |
| `cargo test -p ozma-controller` | 9 unit, `tests/core_auth.rs` 1, `tests/edge.rs` 4: all passed (real Python workers) |
| `cargo test -p ozma-capability -p ozma-capability-workload -p ozma-controller-auth` | all passed (checks the `serde_json/float_roundtrip` feature unification) |

## C0 scenarios 09, 10, 14 through `--core-auth` (`run_gate.sh`)

The legacy capability is the C0 harness's own core boot
(`gate/replay_app.py`, the same `api.build_app` the baselines were recorded
from) served through `ozma-controller --core-auth --legacy-asgi-app`. A
second run serves the same app directly with uvicorn, as the Python
reference over HTTP. The harness (`tools/controller_migration/core_replay.py`,
read-only) compares statuses, error codes, bodies, WebSocket acceptance and
snapshots, event sequences, and state files (`gate/export_state.py` gives the
controller directory in the C0 layout; `users.json` there is written by the
Rust core).

| Run | Differences |
|---|---|
| direct (Python over HTTP) | 0 |
| edge (`--core-auth`) | 7, every one listed in `expected-differences.json` |

| Scenario | Step | Kind | Baseline → core | Class |
|---|---|---|---|---|
| 09 | member updates own profile | status | 403 → 200 (`display_name` "Milo M") | D6 |
| 09 | owner changes member role | body, state | `display_name` milo → Milo M, nothing else | D6 consequence |
| 09 | member JWT keeps write after role change | status | 200 → 403 `insufficient_scope` | D3 |
| 09 | delete guest | state | `display_name` milo → Milo M, nothing else | D6 consequence |
| 09 | deleted user's JWT still reads nodes | status | 200 → 401 | D3 |
| 09 | deleted user's me | status | 404 → 401 | D3 consequence |

Scenarios 10 (auth disabled) and 14 (status and events) match the baselines
exactly, including `user.created`/`user.deleted` and `node.*` event
sequences on `/api/v1/events` and the `users.json` the core writes.
`check.py`: GATE PASS.

D11 is not in these scenarios (scenario 15; the owner route is C2's). Its
check, `permissions::authorize_owner_change`, is covered by
`permissions::tests::owner_change_rules`.

## B3's gate with the full controller through `--core-auth` (`run_b3_core_auth.sh`)

`main.py --virtual-only` behind `--core-auth`, compared with main.py served
directly, using B3's `gate.py` unchanged.

| Check | Auth off | Auth on (bearer from the core's `/api/v1/auth/token`) |
|---|---|---|
| `/openapi.json` | identical (925 paths, 731 653 bytes) | identical |
| 85 sampled routes, 23 capabilities | 82 exact, 3 volatile-only | 82 exact, 3 volatile-only |
| node register / heartbeat (ozma-node wire) | volatile-only / exact | volatile-only / exact |
| `/api/v1/turn/credentials` | exact (503) | exact (401 `mesh_node_token_required`) |
| no credentials, bad bearer, bearer | | exact (401, 401, 200), byte-identical bodies |
| event WebSocket with token | same (`node.online` received) | same |
| event WebSocket without token | | edge 401, direct 403 |

The one difference is the one EDGE-WS-AUTH specifies: the core refuses an
unauthenticated upgrade with 401 (403 for a missing scope), where uvicorn
turns the handler's close-before-accept into 403. C0 allows it (A7: only
acceptance is compared); B3's `gate.py` compares the status, so its report
says FAIL for this line only.

## Compatibility (`compat.py`, 56 checks, 0 failures)

Against the controller's own modules (`auth.py`, `key_at_rest.py`,
`audit_log.py`, `idp.py`, `api_origin.py` from the live tree), repeated six
times with fresh keys and timestamps:

* JWTs Python issued (legacy `sub: admin` and user) verify in Rust with equal
  claims; Rust-issued JWTs verify in `auth.verify_jwt` with equal claims and
  Python's header and claim order; tampered tokens fail in both; the JWKS
  (`kid`, `x`) is equal; a JWT key Rust generated loads in
  `load_jwt_keypair`.
* Password records: Rust's verify in Python and the reverse; a t=2 record
  fails in both.
* Audit: Rust's verdict (every field of `verify_chain`) equals Python's for
  Python-written unkeyed, keyed and v1 chains, after a Rust append, after
  Rust then Python appends, and for same-length tampering, length-changing
  tampering, truncation, tail removal, missing head state and a wrong key.
* API origins: equal results on 18 inputs.

Also in the unit tests: Python fixtures (`tests/fixtures/python`) for the JWT
key envelope, tokens, a PyNaCl password record, `users.json` (rewritten
byte-identically) and unkeyed, keyed and v1 audit chains.

Found and fixed on the way: serde_json's default float parser read about one
Python timestamp in a few hundred one ulp off, and Rust's `{:e}` broke exact
ties differently from `repr`; either made an audit entry fail to verify. The
crate now enables `float_roundtrip` and formats with Ryu (matches CPython on
300 000 sampled floats).
