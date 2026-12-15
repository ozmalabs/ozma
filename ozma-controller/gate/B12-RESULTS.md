# B1.2 results

B1.2 brings the Rust host (`ozma-capability`) and the controller edge
(`ozma-controller`) from ABI 1.1 to ABI 1.4: contract revisions 5, 6 and 7
(A4.5, A4.6, A4.7). Branch `controller-migration/b1-2-host`, based on INT-1
(`7744c12b1`). The contract is sdk-a47 at `2586ada` (read-only); the
Python SDK used for interop is sdk-b2 at `3331ef0` (ABI 1.3). Recorded
2026-12-15. The host was shared with other agents, so latency numbers are
noisy.

## Gate results

| gate | result |
|---|---|
| `cargo build` for `ozma-capability`, `ozma-capability-workload`, `ozma-controller` (and `ozma-controller-auth`, `ozma-controller-keystore`, `ozma-controller-core`, `ozma-grid`) | clean |
| `cargo clippy --all-targets -- -D warnings`, same crates | clean |
| `cargo test -p ozma-capability` | all pass: 14 unit tests and 15 integration binaries (new: `vectors_r5` 16, `vectors_r6` 6, `vectors_r7` 5, `host_r5` 5, `python_interop_r6` 2) |
| `cargo test -p ozma-capability-workload` | all pass |
| `cargo test -p ozma-controller` and `-p ozma-controller-auth` | all pass (ozma-controller 25 unit + 1 + 4 + 2 + 1 integration; ozma-controller-auth 39) |
| Workspace tests, `cargo test --workspace --exclude ozma-zigbee --no-fail-fast` | 4994 passed, 1 failed, 94 ignored (see [Workspace tests](#workspace-tests)) |
| Revision 5, 6 and 7 vectors | pass (see [Vectors](#vectors)) |
| B5 suites against the live set | pass (see [B5 against the live set](#b5-against-the-live-set)) |
| Python interop at 1.3 and downgrades | pass (see [Interop](#interop)) |
| B3 gate (`gate/run_gate.sh`), auth off and on | GATE PASS both. 85 routes sampled (82 exact, 3 volatile-only); `/openapi.json` byte-identical (925 paths). Reports equal to INT-1's except one volatile direct-run byte count. The legacy worker negotiated ABI 1.3 |
| C0 replay (`gate/int1/run_replay.sh`, `OZMA_GATE_C0_REPO` = main checkout) | GATE PASS: scenarios 01-16 all judged; `report.md` byte-identical to INT-1's (`/tmp/ozma-int1-replay/report.md`); direct reference 0 differences |
| B6 gate with P1 (`gate/run_b6_gate.sh`) | P1 COMPARISON PASS, P1 B3 Python and Rust GATE PASS (registration compatibility), P1 ROLLBACK PASS; B6 COMPARISON, PARITY and ROLLBACK PASS; service map check PASS |
| C1 gate (`ozma-controller-auth/gate/run_gate.sh`) | GATE PASS; `report.md` identical to INT-1's |
| C1 `compat.py` (`/usr/bin/python3`) | 56 checks, 0 failures |
| C4 gate (`ozma-controller-keystore/gate/run_gate.sh /usr/bin/python3 <venv python>`) | build, clippy and tests clean (247 tests); `compat.py` 51 ok, 0 failures and `compat_mesh_ca.py` 30 ok, 0 failures with `/usr/bin/python3`; `compat_mesh_ca.py` 30 ok with the main checkout's venv. `compat.py` does not run with that venv (no `argon2-cffi`); it fails the same way at INT-1's head, so it is the environment |

B3 latency, auth off (sequential added p99 +3.30 ms; core `/api/v1/nodes`
p99 0.60 ms through the edge vs 0.82 ms direct; legacy routes +3.4 to +4.5
ms p99), in INT-1's range.

The first B6 run failed at P1's Python grid worker: with the core at 1.4 its
SDK negotiated 1.3, the controller delivered egress ranges in `register`, and
the worker (a 1.0 manifest) reads only host destinations. Fixed in
`25ddd4b57`: ranges go only to a capability whose manifest declares 1.2; the
others keep P1's environment delivery for the rules a host record cannot
express. The rerun passed.

## What changed

### ABI 1.2 (A4.5, revision 5)

* Digest v2 was already in B1.1; the A4.5 collision vector now runs through
  the receipt table (v2 answers `conflict` where v1 replayed the wrong
  result; a restored v1 row answers `uncertain` for an inexact payload).
  The 1024-character number limit holds on receive (close) and send
  (`invalid_request`); a handler result over it is `backend_unavailable`.
* Hello: a refused hello leaves the connection unbound; the core answers up
  to four and closes after the fourth, with the hello deadline counted from
  the connection (`HelloRefusal::Retry { attempts: 4 }` is the default).
  Every 1.2 hello result carries `core_receipts` (`kept` for a generation
  this process launched, the configured value for one readmitted after a
  restart). The Rust capability end offers 1.4 and walks down on the same
  connection; against a core that closes after a refusal it reconnects
  lower. It checks the result at the negotiated minor (`HelloResult::check_at`).
* Register: `check_lease_grants_at` (leases required at 1.1+ when the
  manifest has resources; `enforcement` on every 1.2 network grant; no
  range or enforcement below 1.2). The host fills `enforcement`
  (`HostConfig::egress_enforcement`, default `cooperative`), resolves a
  profile from local policy `egress_profiles` when the provider gave no
  destinations, and strips 1.2 fields below 1.2. `EgressDestination` has
  the range form; `egress_allows` checks a connection.
* Stream IDs: an `http` or `rpc` request naming an open stream is `conflict`
  at the core (`CoreConnection::stream_id_open`) and at the capability end.
* rpc body limit: `Capability::rpc_body_limit`; past it the runtime answers
  `resource_exhausted` at once, cancels the receipt, and the feed acks and
  drops the rest. Rust providers now take streamed rpc bodies
  (`RpcRequest::body`), which they refused with `unsupported` before.
* Deadlines: `Cx::call` and `call_timeout_ms` bound a call made while
  handling a request; the core caps forwarded calls (not only core calls)
  by the `on_behalf_of` request's deadline.
* Edge: `edge_rules::edge_credential` takes the first present declared
  source into `context.credential` and removes every source from the
  forwarded headers and query; `Credential`'s `Debug` and `log_view` redact
  the value. Local policy `credential_routes`, `browser_session_optional`,
  `set_cookie_insecure` and `egress_profiles` are parsed and checked.
  Connection-listed headers are hop-by-hop both ways. A forwarded HEAD's
  result has no body (`Sent::HttpHead`); the Rust capability end drops a
  handler's HEAD body and sends its length. A body still being sent when
  its request is answered ends with `close` 1000 (1009 after a 413), on the
  http hop and both rpc hops. `set-cookie`: plain-http routes under
  `set_cookie_insecure` (`HostConfig::plain_http`), and deletions pass
  whatever their flags.
* Edge forward: `edge_rules::edge_forward` renders a node answer (node 401
  and 403 always 502 `node_credential_rejected`, `errors: map|relay`, keep
  then add headers, no node `set-cookie`). The host acts on
  `ozma-node-forward` and `ozma-node-path` through a `NodeForwarder`
  (`HostConfig::node_forwarder`); without one the answer is 502 `Node
  unreachable`.
* Streamed rpc calls from the Rust client: `CoreClient::call_stream` with a
  request body and/or `response_stream` (`RpcReply::Streamed`).

### ABI 1.3 (A4.6, revision 6)

* Fault codes: `WireFault { fault, code }` is the error side of
  `WireResult` (serde's externally tagged `Result` cannot carry `code`).
  Parsing accepts `{"Err", "code"}`; below 1.3 such a result closes the
  connection (`ResponseEnvelope::check_minor`); a code that breaks
  `[a-z0-9_.]{1,64}` makes the response invalid. The writer removes codes
  on a connection below 1.3, which covers relays and receipt replays;
  receipts keep the code. `FaultError::with_code` lets a Rust handler send
  one; `HttpOutcome::Coded` carries it to the edge, which renders
  `{"detail": ..., "code": ...}` (`edge::edge_fault` under either profile).
* `pass_typed`: the schema subset and rules (statuses, ranges, no 401/403,
  predicate keywords, literal-prefix patterns, typed `const`/`enum`), and
  evaluation with JSON Schema number semantics (`1` equals `1.0`, `1.0` is
  an integer) over at most 64 KiB of strict JSON, identity encoding only;
  passed documents keep the node's bytes.

### ABI 1.4 (A4.7, revision 7)

* `browser_session: optional`: schema and rule checks, local policy
  listing (and the 1.4 stray-listing rule), `HttpContext::auth_failed`,
  `edge_rules::edge_optional_session` (all `cookie` fields, equal values
  only, a user with scopes), and the host's and capability's
  `check_context` mirror (only a browser-session user principal or
  `auth_failed` there). The controller reads C1's session store
  (`browser_session::CoreSessions`); the session reference is `sess-` and
  a SHA-256 prefix of the cookie, never the cookie.

### Controller

* The core table is at 1.4 and the legacy manifest at 1.2. C1's
  capability-credential routes (`mesh_enrollment`, `share_grant`,
  `app_publisher`, `component_update`, and the credential tunnel) declare
  route `credential` with the whole `authorization` value as the source,
  and local policy lists them. The C1 edge no longer copies `authorization`
  into `x-ozma-legacy-credential-authorization`; the launcher restores the
  header from `context.credential`.
* The edge serves plain http; egress ranges go to 1.2 capabilities as
  register records.

## Workspace tests

`cargo test --workspace --exclude ozma-zigbee --no-fail-fast` at
`25ddd4b57`, with the main checkout's `sdk` linked in for
ozma-protocol-proto, ozma-device-ir and ozma-firmware-core (restored to the
empty gitlink directory afterwards), as INT-1 did: 4994 passed, 1 failed,
94 ignored (INT-1: 4958 passed, 1 failed).

| failing test | cause | related to B1.2 |
|---|---|---|
| `ozma-softnode` `manager::tests::failed_child_restarts_after_backoff` (`restart waits for backoff`, 2 != 1) | timing under a parallel workspace run | no: `ozma-softnode` does not depend on `ozma-capability` and is unchanged since INT-1; the test passed 3 of 3 reruns |

INT-1's flaky `ozma-node` `tesseract_runner_caps_stdout_and_stderr_while_draining`
passed in this run.

## Vectors

All through the crate, against sdk-a47 `conformance/golden` (the default
vector directory is now `../../sdk-a47`):

| revision | sections run |
|---|---|
| 5 wire | `digest` (pairs, digests v1/v2, exact canonical, receipt steps with restore), `numbers`, `hello` (retry, downgrade, limit, results), `fences` (steps, connection loss), `leases` (cases, enforcement, egress), `head`, `hop_by_hop`, `rpc_body_limit`, `answered_body_close`, `stream_ids`, `backoff`, `credential_edge` (cases, log), `cookies` (with `unlisted`), `forward`, `calls`, `messages`, `frames` |
| 5 manifest | `manifest_cases`, `set_cases`, `authorization` (capability end and core recheck, receipt class) |
| 6 wire | `forward` (with `pad`, and revision 5's cases unchanged), `predicates`, `fault_codes` (frames, send, relay, edge), `hello` |
| 6 manifest | `manifest_cases`, `set_cases` |
| 7 wire | `edge` (cases, the forwarded userinfo `request`), `hello`; `sessions` as the store |
| 7 manifest | `manifest_cases`, `set_cases`, `authorization` |

The revision 4 suites (`vectors`, `vectors_r4`, and the controller's
`vectors_r4_edge`) still pass against sdk-a47.

Not run: `revision_5.messages` is a capability's own split (only the count
is checked); `backoff` checks the delay function, since the Rust capability
end does not reconnect on its own (the workload supervisor restarts it).

## B5 against the live set

`/applications/data/projects/ozma/capabilities` (25 manifests, core contract
minor 4) is admitted at 1.4; the suites no longer skip.

| suite | result |
|---|---|
| `b5_set` | Rust and Python (sdk-a47 checker) agree on 22 of 22 sets with the same load order; all 25 admitted and activated one by one |
| `b5_bus` | 249 calls route with schema-valid arguments and results; 149 topics, 187 deliveries, none missing or duplicated; 717 undeclared calls and publishes denied; `on_behalf_of`, fencing and load suites pass |
| `b5_edges` | 363 of 363 A2 edges accounted for |

Test changes needed for the live set (data, not host behaviour):

* `core.json` gained `local_policy` (the core's own route policy):
  `CoreDescriptor` treats it as documentation.
* The argument sampler learnt 32-hex IDs, `^(a|b)$` literals, years and the
  empty string, which the live schemas now use.
* `auth-none-write-route-not-listed` drops one route from the live
  listing instead of naming `auth.logout.public`, which moved to the core.
* `KNOWN_NOT_EXPRESSIBLE` gained six findings about the live set (below).

## Interop

`tests/python_interop_r6.rs` (sdk-b2 `3331ef0`, real Unix socket):

* a 1.3 Python worker on the 1.4 host negotiates 1.3; its credential route
  gets the token only as `context.credential` (not in headers, redacted in
  `repr`); its `Fault('conflict', code=...)` reaches the edge as
  `HttpOutcome::Coded` and a Rust caller at 1.4 with the code; a Rust
  caller at 1.2 gets the fault without it;
* against cores serving 1.1 and 1.2 the 1.3 SDK negotiates down on one
  connection and sends no code.

The ABI 1.0/1.1 suites (`python_interop`, `python_interop_r4`) still pass.

## Files touched

`ozma-capability`:

* `src/canonical.rs`, `src/capability.rs`, `src/client.rs`, `src/context.rs`,
  `src/edge.rs`, `src/edge_rules.rs` (new), `src/fault.rs`, `src/host.rs`,
  `src/lib.rs`, `src/manifest.rs`, `src/protocol.rs`, `src/receipts.rs`,
  `src/session.rs`, `src/set.rs`, `src/wire.rs`;
* `tests/b5_edges.rs`, `tests/b5_set.rs`, `tests/b5_support/mod.rs`,
  `tests/common/mod.rs`, `tests/common/r5.rs` (new), `tests/host_r5.rs`
  (new), `tests/python_interop_r6.rs` (new), `tests/runtime.rs`,
  `tests/vectors.rs`, `tests/vectors_r4.rs`, `tests/vectors_r5.rs`,
  `tests/vectors_r6.rs`, `tests/vectors_r7.rs` (new).

`ozma-controller`: `src/browser_session.rs` (new), `src/delivery.rs`,
`src/legacy.rs`, `src/lib.rs`, `src/server.rs`,
`legacy/ozma_legacy_capability.py`, `tests/vectors_r4_edge.rs` (vector
path), `gate/B12-RESULTS.md` (this file).

Outside the two crates, kept minimal:

* `ozma-controller-auth/src/edge.rs`: the carrier copy removed (C1's edge
  step), its unit test updated;
* `ozma-grid/src/leases.rs`: maps range grants onto its allow rules
  (`EgressDestination` gained the range form, so its `host`/`port` became
  optional).

Not touched: `ozma-controller-core`, `ozma-controller/src/core_service.rs`,
`core_nodes.rs`, `core_auth.rs`, `edge.rs`, `selection.rs` (C7's area). API
changes C7 merges against: `WireResult` is `Result<Value, WireFault>`
(`Fault` converts with `.into()`), `FaultError` has a `code` field (use
`FaultError::new`), `HttpOutcome::Coded`, `RpcRequest::body`,
`Sent::HttpHead`, `LeaseGrant::enforcement`, `EgressDestination` fields
optional, `HostConfig::{plain_http, session_store, node_forwarder,
egress_enforcement}`, `CoreDescriptor` ignores `local_policy`.

## Remaining gaps

* Edge-forward fetches: the host renders `ozma-node-forward` answers through
  `NodeForwarder`, but the controller wires none, so they are 502 `Node
  unreachable`. The fetch needs the core's `nodes.credential.open` handle
  table (C7); INT-2 should implement `NodeForwarder` over it.
* `browser_session: optional` reads C1's session store; the edge's own
  `auth.browser_session` routes and identity-services are not running in
  this binary yet, so the path is exercised by the host tests, not a gate.
* The error profile of `ozma_capability::edge::Edge` is A4: under the
  legacy profile a coded fault's body is `{"detail": "<fault>", "code"}`,
  not the legacy 404/405 body plus code. Only the controller's own 401/403
  answers use the legacy profile, as at INT-1.
* Live-set findings (B5 edges): media imports four video-streams symbols
  (`controller/jellyfin_compat.py:1512`, `media_hls.py:21-23`) without
  requiring video-streams, and identity-services calls core
  `identity.public_keys` and `users.authenticate`
  (`controller/main.py:846`) without listing them in its requires methods;
  the host would deny those calls.
* The Rust capability end has no reconnect loop of its own (revision 5
  backoff is a function only); the workload supervisor restarts workers.
* Persisted receipts with digest versions: the host keeps receipts in
  memory, so there is nothing to migrate; `Receipts::restore` exists for a
  future persistent store.
* B2.8 (Python SDK at 1.4) is not done, so 1.4 interop with Python is not
  tested; Python workers at 1.3 cannot declare `browser_session`.
