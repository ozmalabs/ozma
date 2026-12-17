# INT-2 results

INT-2 merges C7 (the core contract operations, `controller-migration/c7-core-ops`
at `27b2024c5`) and B1.2 (the host and edge at ABI 1.4,
`controller-migration/b1-2-host` at `a37db92d3`) into one Rust core on
branch `controller-migration/int-2`. Both fork from INT-1 `7744c12b1`.
Recorded 2026-12-15 on a shared host (load varies, so latency numbers are
noisy). Contract: sdk-a47 `2586ada`; Python SDKs: sdk-b2 `3331ef0` (ABI
1.3) and sdk-b28 `05c3f6e` (ABI 1.4, B2.8).

## Merge conflicts and how they were resolved

| File | Conflict | Resolution |
|---|---|---|
| `ozma-capability/src/host.rs` | `HostConfig`: C7's `node_forward` (trait `NodeForward`, returns an `HttpOutcome`) against B1.2's `plain_http`, `session_store`, `node_forwarder` (trait `NodeForwarder`, returns a `NodeFetch`) and `egress_enforcement`; two `NodeForwardRequest` structs | One hook: B1.2's `NodeForwarder`, because the host then renders the node's answer under the route's `forward` policy (A4.5 401/403 → 502, `errors: map\|relay`, kept and added headers, `pass_typed`). C7's trait, its request struct and its edge-forward branch in the `http` path are removed (B1.2's branch ran first anyway) |
| same | the core-call path: C7's streamed core answers (`CoreService::call_streamed`, `CoreReply`) against B1.2's `WireResult = Result<Value, WireFault>` | C7's code kept; faults converted with `.into()`, so a `FaultError`'s `code` reaches the wire |
| same (not a textual conflict) | C7's `Host::call_provided` mapped the connection's `WireFault` into `FaultError::new(f, …)` | keeps the fault and its `code` |
| `ozma-controller/src/legacy.rs` | core descriptor: B1.2's ABI minor 4 against C7's core contract minor | both: `"contract": {1, 4}`, `org.ozma.controller.core` minor `CORE_MINOR` (5) |
| `ozma-controller/src/server.rs` | B1.2's `plain_http` and C1 session store against C7's `node_forward` and `ControllerCore::build` | both; `host_config.node_forwarder` is the core's `NodeAccess` |
| `ozma-controller/src/node_gateway.rs` | (follow-up of the hook) | `NodeAccess` implements `NodeForwarder` (see *Edge forward*) |
| `ozma-controller/tests/c7_conformance.rs` | `config.node_forward` | `config.node_forwarder`; a node 403 is now asserted as 502 `node_credential_rejected` (was `Fault::BackendUnavailable`) |

Everything else merged cleanly (B1.2 did not touch `core_service.rs`,
`core_nodes.rs`, `core_auth.rs`, `edge.rs`, `selection.rs`; C7 did not touch
the B1.2-only files).

## Gate results

Every gate ran in its own sandbox (bubblewrap/unshare network namespace on
loopback, ports 18380-18493 inside it; nothing bound 7380, the running
controller and the main checkout were not touched). Gate directories and
logs: `/tmp/int2-gates/*`. Release binaries built at `b96eeec4e` (the
later commits change tests only).

| Gate | Result |
|---|---|
| `cargo build`, `cargo clippy --all-targets -- -D warnings` for ozma-capability, ozma-capability-workload, ozma-grid, ozma-controller-core, ozma-controller-auth, ozma-controller-keystore, ozma-controller | clean |
| `cargo test` for the same crates | all pass: 50 test binaries, 377 tests (with `OZMA_B5_REPO=/tmp/int2-live`; B5 also passes against the main checkout's live set) |
| C7 conformance (`tests/c7_conformance.rs`) | **PASS**: 36 methods; 158 schema-valid lister answers, 1 documented fault (`input` `secrets.seal` `not_found`: no secret lease), 36 host denials, 12 core allow-list denials, 24 schema-invalid calls `invalid_request`, 32 fault cases; stubs now at their capability's own ABI minor (1.1-1.4) |
| B5 against the live set (`ozma-capability` `b5_set`, `b5_bus`, `b5_edges`) | **PASS** 11/11: 22 of 22 sets agree with the Python checker, 251 calls route with no failure, 364 of 364 A2 edges accounted for (2 not expressible, see below) |
| B5 against the real core on the live set (`ozma-controller` `b5_real_core.rs`, no snapshot) | **PASS** 11/11; 165 core calls reached the integrated core: 68 schema-valid answers passed on, 47 `denied`, 33 `not_found`, 15 `unavailable`, 2 `conflict` (faults for B5's sample arguments, as at C7) |
| Vectors r4-r7 against sdk-a47 (`vectors`, `vectors_r4`, `vectors_r5`, `vectors_r6`, `vectors_r7`, `vectors_r4_edge`) | pass (33, 20, 16, 6, 5, 1) |
| `python_interop_r6.rs` with sdk-b2 (ABI 1.3) | pass 2/2; also passes with sdk-b28 now that the worker pins `abi` 1.3 |
| `python_interop_r7.rs` with sdk-b28 (ABI 1.4, new) | pass 4/4 |
| `python_interop.rs`, `python_interop_r4.rs` | pass |
| INT-2 edge forward (`tests/int2_edge_forward.rs`, new) | pass |
| B3 gate (`gate/run_gate.sh`), auth off and auth on | **GATE PASS** both: 85 routes sampled (82 exact, 3 volatile-only); `/openapi.json` byte-identical; event WebSocket same up to the core topic name (A1), no-token WebSocket 401 vs 403 (A7, EDGE-WS-AUTH) |
| C0 replay (`gate/int1/run_replay.sh`, `OZMA_GATE_C0_REPO` = main checkout, read-only) | **GATE PASS**; `report.md` byte-identical to INT-1's (`gate/int1/REPLAY-REPORT.md` and `/tmp/ozma-int1-replay/report.md`) |
| B6 gate (`gate/run_b6_gate.sh`, with P1 inside) | P1 COMPARISON, P1 B3 Python and Rust GATE PASS, P1 ROLLBACK PASS; B6 COMPARISON, PARITY and ROLLBACK PASS (discovery), service map check PASS |
| P1 gate (`gate/run_p1_gate.sh`) | P1 COMPARISON PASS, B3 python and rust GATE PASS, ROLLBACK PASS |
| C1 gate (`ozma-controller-auth/gate/run_gate.sh`) | **GATE PASS**; `report.md` byte-identical to C7's (`/tmp/c7-gates/c1/report.md`) |
| C1 `compat.py` (`/usr/bin/python3`) | 56 checks, 0 failures |
| C4 gate (`ozma-controller-keystore/gate/run_gate.sh /usr/bin/python3 /tmp/c4-venv/bin/python`) | **PASS**: build, clippy, tests; `compat.py` 51 and 52 ok lines, `compat_mesh_ca.py` 30/30 with each interpreter, 0 failures (same as INT-1 and C7) |

B3 latency, auth off (500 rounds): sequential added p99 +3.42 ms; core
`/api/v1/nodes` p99 0.61 ms through the edge vs 1.33 ms direct; legacy
`/api/v1/status` +3.34 ms and `/health` +4.45 ms p99. In INT-1's range.

Notes on the runs:

* The first full `cargo test` run failed in rustc with `IO failure on output
  stream: Bad address` (memory pressure on the shared host); rerun with
  `-j 8`, clean.
* B5 failed at first on the live set for two reasons, both fixed in
  `f402d3a71`: (1) the live set was regenerated at 20:41 during the run
  (media now requires video-streams, identity-services lists
  `identity.public_keys`), so the not-expressible list changed; (2) on the
  real core, `extensions.register` for `edge.host_route` makes the core
  call the contributor back for its claims, which the stubs counted as a
  capability call. The stubs now record core callbacks apart and run no plan
  for them. B5 was rerun on a copy of the live set taken after the
  regeneration (`/tmp/int2-live`, SHA-256 over all files `8d10c765…`;
  `core/core.json` `452a583c…`, `docs/controller-migration/callback-graph.json`
  `7bb70d20…`) and against the main checkout; both pass.
* The first C1 gate runs were started in the background next to other
  gates and stopped without output (the gate script vanished during the
  direct and edge series; cause not found). Run alone in the foreground it
  passed; the report is identical to C7's.
* The first C4 gate run, in parallel with the C1 gate, failed
  `ozma-controller-keystore` `service::tests::ttl_close_and_limits`: a
  50 ms handle TTL expired before the first `secrets.seal` under load. The
  crate is unchanged since C7; it passed in the full test run and in the
  C4 rerun alone.

## What was implemented

### Edge forward over the core's node handles (task 1)

`ozma-controller/src/node_gateway.rs`: `NodeAccess` implements B1.2's
`NodeForwarder`. For an `ozma-node-forward: <handle>` and `ozma-node-path`
answer the host passes the capability, generation, request ID, method,
path and the client headers the edge forwards; `NodeAccess` uses the handle
only if it belongs to that capability and generation, was opened
`for_request` that request, allows the method and the path prefix and has
uses left. It fetches the node on its `api` port with the node's token,
drops hop-by-hop and credential headers, and streams the body as the
host's feed, cut (an error item, so the client's transfer aborts) when the
handle is revoked. An invalid handle or an unreachable node is
`NodeFetch::Unreachable` (502 `Node unreachable`). The host renders the
rest: a node 401 or 403 is always 502 `node_credential_rejected` (A4.5),
`errors: map` keeps a node error with `detail`, `pass_typed` passes typed
documents, node `set-cookie` and unlisted headers are dropped.

`tests/int2_edge_forward.rs` (new): an ABI 1.4 capability, the integrated
core (C1/C4 setup, registry, `NodeAccess` with its gateway on an ephemeral
loopback port) and a fake node, served through `ozma_capability::edge::Edge`
over HTTP on an ephemeral port:

* `GET /api/v1/int2/frame/frame`: 200, the node's 50 000-character body,
  the node saw `Bearer <node token>`, no `set-cookie`, no unkept header;
* node 401 and node 403: 502 `{"detail": {"code": "node_credential_rejected", …}}`,
  no `www-authenticate`;
* node 404 with `detail` under `errors: map`: 404 `{"detail": "no such frame"}`;
* a node path outside the handle's prefix: 502 `Node unreachable`, and the
  node received no request.

### Fault codes and ABI 1.2+ route fields (task 2)

* The core contract says the core originates no fault codes (K-core.5 to
  K-core.7, A46-FAULT-CODE: "The core originates no codes in this
  revision"), so C7's own faults stay without `code`. What changed: every
  fault a core path relays keeps its code (the merged core-call path,
  `Host::call_provided` for the core's extension callbacks), and a dropped
  extension contribution is logged as `<fault>:<code>`
  (`src/core_ext.rs`, `2b4a59007`).
* ABI 1.2+ route fields: B1.2's host now serves them for every capability
  route the core admits (`credential`, `forward` with `pass_typed`,
  `browser_session: optional`, `set_cookie_insecure` with `plain_http`).
  The C7 part was the edge forward above, which needs both. The C7
  conformance stubs now run at their capability's own ABI minor (1.1 to
  1.4) instead of 1.1, so every core operation is exercised over 1.2, 1.3
  and 1.4 connections too.
* The core contract copy (`capabilities/core/`) and the C7 conformance
  input were refreshed from the regenerated live set (`5104843d5`; see
  `capabilities/core/PROVENANCE.md`): the schema adds `nodeView`
  descriptions and `vnc_host` `minLength: 1` (the core already omits an
  empty one); identity-services lists `identity.public_keys`, plugins gained
  `setting` and `secret` leases (its two `denied` documented faults are
  gone), rpa-vision dropped `secrets.open`.

### `capability.state_changed` (task 3)

A small addition (`b96eeec4e`): the host reports each generation's
lifecycle change on `Host::state_changes()` (a broadcast channel of
`StateChange {capability, generation, state}`): `registered` after
`register`, `healthy` after `health`, `serving` (activation, hand-off,
readmission), `draining` (the replaced generation, unload), `unregistered`,
and `failed` when an activation fails, before its rollback. The core
(`ControllerCore::attach`) publishes each on
`org.ozma.controller.core.capability.state_changed`, which is now in the
core descriptor's topics. The legacy capability does not subscribe, so
main.py's event queue and the gates' event comparisons are unchanged. The
INT-2 test checks the sequence `registered, healthy, serving, draining,
unregistered` for a second capability as a subscriber receives it.

### Optional browser session (task 4)

identity-services' manifest now declares `browser_session: "optional"` on
`auth.authorize.public` and `auth.userinfo.public`, and B1.2 already sets
`HostConfig::session_store` to C1's store (`browser_session::CoreSessions`)
in `server.rs`. identity-services is not loaded in this binary
(`/auth/userinfo` is served by the core's own C1 handler; `/auth/authorize`
has no handler in this controller, the legacy discovery document only names
it), so no real route reaches the path yet. The INT-2 test covers it
with the controller's own `CoreSessions` over a real C1 session store: a
valid `ozma_session` cookie gives the user principal and the `sess-…`
reference (never the cookie), an invalid one `auth_failed: true`, none
nothing.

### B2.8 interop (extra input)

* `python_interop_r6.rs`: the worker constructs `Capability(doc, abi={1, 3})`,
  so the 1.3 case stays covered with a 1.4 SDK. It passes against sdk-b2 and
  sdk-b28.
* `python_interop_r7.rs` (from `/tmp/int2-inputs`, B2.8's scratch test):
  4 tests against sdk-b28 (browser session cookie to principal or
  `auth_failed`, fault codes at 1.4, downgrades, a 1.4 manifest refused by a
  1.3 core). It defaults to `../../sdk-b28/python/ozma-capability` and reads
  `OZMA_CAPABILITY_PYTHON_R7`/`_SRC_R7`, so r6 and r7 can run in one
  `cargo test` against different SDKs; without the SDK it skips.

## B5 findings on the live set

Edges A2 records that the contracts cannot express (`KNOWN_NOT_EXPRESSIBLE`):

* `cameras` → core `event_queue=state.events` (B5's, unchanged);
* core → `identity-services` `users.authenticate`
  (`controller/main.py:846`): minor 5 moved `users.authenticate` to
  remote-access and media (IDS-SESSION-OWNER); the edge in the callback
  graph is stale or identity-services still needs the method.

B1.2's media/video-streams and identity-services `identity.public_keys`
findings are fixed in the regenerated set.

## Remaining gaps

C5 (state import and export):

* Besides users, nodes, tokens and keys: the core settings store
  (`<state>/core/settings.json`), resource ownership and extension
  registrations (C7), and the settings sources still read through from
  legacy files.

C6 (legacy shims):

* `legacy.nodes.snapshot` with `CoreRegistryShim`, `legacy.events.put`,
  `legacy.audit.append` (`CoreAuditShim`), the auth shim and
  `--legacy-node-tokens`; JWT issuing and the mesh CA in the core
  (Python's `MeshCaIssuer` must stop rotating).
* Consumers still in main.py: `GET /api/v1/status` (`status.section`),
  the X25519 session monitor (`session.node_trust`; `sessions.get` still
  answers `{established: false}`, so input's `secrets.seal` has no handle),
  the sharing proxy (`sharing.peers`), the service-proxy Host hand-off (the
  edge keeps `edge.host_route` claims but does not act on them).
* `browser_session: optional` reaches no real route until identity-services
  runs in this binary; C1's `/auth/*` routes are the core's own handlers.
* `capability.state_changed` reaches capabilities only: the UI event stream
  (`/api/v1/events`) is still main.py's, which the legacy capability feeds
  only with the user, node, seat and focus topics.

C8 (core mDNS):

* Nothing here. NODE-LIVENESS eviction by registration source (C7) is in
  place for the mDNS node feed to use; `nodes.upsert` from discovery is the
  feed until then.

G-core:

* C5 and C6 above, then the synthetic session-lifecycle replay.
* Port cut-overs: the port mocks still use pre-C4-WIRE-NAMES names and the
  other differences in C7-RESULTS; each port's suite against the real core
  through an adapter.
* The A4 error profile under the legacy profile for coded faults (B1.2 gap)
  and the Rust capability end's reconnect loop are unchanged.

## Commits (on `27b2024c5`)

| Commit | Subject |
|---|---|
| `6b3eb7c89` | merge: B1.2 host at ABI 1.4 into INT-2 (C7 core ops) |
| `f402d3a71` | test(capability): run B5 on the live set against the real core |
| `5104843d5` | test(controller): refresh the core contract copy and C7 inputs to the live set |
| `2b4a59007` | feat(controller): log extension contributors' fault codes |
| `b96eeec4e` | feat(controller): publish capability.state_changed |
| `955db9f8b` | test(controller): edge forward to a fake node through the core's handles |
| `43db06009` | test(capability): Python interop at ABI 1.4 with the B2.8 SDK |
| (this file) | docs(controller): record the INT-2 results |
