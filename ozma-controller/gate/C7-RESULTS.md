# C7 results: the core contract operations in the integrated core

C7 implements, in the integrated Rust core, every operation of
`org.ozma.controller.core` 1.5 that the 25 capability manifests require
(`requires[].methods` on core: 36 methods), plus the rest of the contract
(`audit.append`, `capabilities.list`/`get`, `resources.get_owner`,
`extensions.unregister`). Branch `controller-migration/c7-core-ops` on INT-1
(`7744c12b1`). Recorded 2026-12-15 on a shared host.

Inputs (read-only): `/applications/data/projects/ozma/capabilities/core/`
at core minor 5 (`core.json` `41cb69db…`, `contract.schema.json`
`fd42010f…`, `contract.md` `4d773b2c…`), copied into
`ozma-controller/capabilities/core/` (`PROVENANCE.md`); the 25
`capabilities/*/manifest.json`, whose core requirements and leases are in
`ozma-controller/tests/fixtures/c7/manifest-requires.json` with each source
digest; the port mock cores under `ozma-wt/ozma-r-*/*/tests/support/`.

## Gate results

| Gate | Result |
|---|---|
| `cargo build`, `cargo clippy --all-targets -- -D warnings` for ozma-capability, ozma-capability-workload, ozma-grid, ozma-controller-core, ozma-controller-auth, ozma-controller-keystore, ozma-controller | clean |
| `cargo test` for the same crates | all pass (308 tests in the five core crates' 31 test binaries; workload and grid unchanged and passing) |
| C7 conformance suite (`ozma-controller/tests/c7_conformance.rs`) | **PASS**: 156 lister calls schema-valid, 3 documented faults from the lister's own manifest, 36 host denials, 12 core allow-list denials, 24 schema-invalid calls `invalid_request`, 32 fault cases, 0 failures |
| B5 suites against the real core (`ozma-controller/tests/b5_real_core.rs`, A4.4 snapshot `29636873b`) | **PASS** 11 of 11; 132 core calls reached the real core (see below) |
| C0 replay (`gate/int1/run_replay.sh`) | **PASS**: `report.md` byte-identical to INT-1's `REPLAY-REPORT.md` (scenarios 01-16 judged, same differences and explanations) |
| B3 gate (`gate/run_gate.sh`), auth off and auth on | **PASS** both; 85 routes sampled (82 exact, 3 volatile-only); `/openapi.json` byte-identical; event WebSocket same up to the core topic name (A1, EDGE-WS-AUTH) |
| B6 gate (`gate/run_b6_gate.sh`) | **PASS**: comparison, parity, rollback, service map check |
| P1 gate (`gate/run_p1_gate.sh`), with B3 registration compatibility for the Python and Rust grid | **PASS**: P1 comparison, B3 python, B3 rust, rollback |
| C1 gate (`ozma-controller-auth/gate/run_gate.sh`) and `compat.py` | **PASS**; compat 56 checks, 0 failures |
| C4 gate (`ozma-controller-keystore/gate/run_gate.sh` with `/usr/bin/python3` and `/tmp/c4-venv/bin/python`) | **PASS**: `compat.py` 51/52 and 52/52 ok lines (the one non-`ok` line is the same as at INT-1), `compat_mesh_ca.py` 30/30 with each interpreter, 0 failures |

Every gate ran in its own sandbox (own network namespace on loopback ports
18380-18490); nothing bound 7380 and the running controller was not
touched. Gate directories: `/tmp/c7-gates/*` (logs in `/tmp/c7-gates/*.log`).

The first C4 run failed on a clippy `duplicate_mod` lint in the new
`b5_real_core.rs` (it includes B5's support module through each suite);
the test allows it now and the rerun passed. The first B6 and P1 runs
stopped at their `build first: … -p ozma-grid` precondition; they passed
after `cargo build --release -p ozma-grid`.

## Operations implemented

The core service is `ozma-controller/src/core_service.rs`
(`ControllerCore`, the host's `CoreService`). For every call it takes the
operation from `src/contract.rs` (`METHODS`, with each operation's minor and
caller rule), applies the caller rule (the contract's A4-GRANT allow-lists;
`admin` on behalf of a request for `keys.backup_blob.*`), checks the
arguments against `rpc.<method>.request` of the embedded schema
(`invalid_request` otherwise), serves it within the call's deadline (the
host bounds it by the caller's `timeout_ms` and an `on_behalf_of` request's
deadline, A4.5), and logs it on `ozma_controller::audit`. The host already
denies a method outside the caller's `requires[].methods`.

| Operation | Implementation | Caller rule |
|---|---|---|
| `settings.get`, `settings.set`, topic `settings.changed` | `src/core_settings.rs`: `<state>/core/settings.json` (0600, atomic). Keys `<lease name>.<name>` under the caller's `setting` leases (SETTINGS-KEY-NAMESPACE): `get` needs a covering lease, `set` a `read-write` one, else `denied`. Object form: a value replaces the whole object, one revision, one `settings.changed {key, revision}` (never the value), fanned out to every subscriber. `expected_revision` is compare-and-set (`0` = unset), `conflict` on mismatch. On behalf of a request, `set` needs `write` or `admin`. Read-through, revision 0, while the store holds no value: core-local `capabilities.<id>.settings` and the legacy sources the contracts document (`legacy_values`: `grid.*`, `audio.enabled`, `discovery.node_port`, `observability.supervisor.status_url`, `cameras.frigate_url`, `voice.*`, `video-streams.*`, `remote-access.ssh_bastion`, `mesh-connect.turn`/`.mesh_ca`, `identity-services.idp` from `OZMA_IDP`/`OZMA_AUTH`/`idp_config.json`, `identity-services.vaultwarden`); secret members are never read through in plain | any (by lease) |
| `secrets.open/derive/seal/unseal/mac/close` | C4 key store (C4-WIRE-NAMES shapes), routed for every lister; key form now also `jwt` | any; key form by key allow-list |
| `identity.public_keys`, `identity.sign`, `identity.rotate_mesh_ca`, `identity.set_mesh_ca_overlap` | C4/C4.1 key store; new domain `oidc-id-token-v1` (OIDC-ID-TOKEN-DOMAIN): `jwt` handle, compact JWS with the core's header (`EdDSA`, `typ: JWT`, `kid`), `iss` = configured issuer (`idp_config.json` `issuer_url`), `sub`/`aud`/`iat`/`exp` required, lifetime ≤ 3600 s, no `scopes` | sign: msp-it, mesh-connect, identity-services (key per domain); rotation: mesh-connect |
| `keys.backup_blob.export`, `.import` | key store (`ZkStore::backup_blob`/`restore_blob`): `key_store.py`'s backup (re-save for the current MAC) and restore checks (size, JSON object, this controller's ID, structure and Argon2 policy, not `none`, MAC unless `allow_unauthenticated`); faults `conflict` (method none), `not_found` (no blob), `invalid_request` (rejected blob) | mesh-connect, on behalf of `admin` |
| `users.get`, `users.find` (with `email`), `users.authenticate` | C1 (`ozma-controller-auth/src/rpc.rs`) | authenticate: remote-access, media (minor 5 dropped identity-services) |
| `sessions.create` | C1 `SessionStore::create_with`: an `ozma_session` for an existing user with the caller's `auth_method` (`password` refused), store caps and TTL, `expires_ms` only shortens | identity-services |
| `sessions.get` | answers `{established: false}` for a known node, `not_found` otherwise (see *Not implemented*) | any |
| `nodes.get`, `nodes.list` | registry; `nodeView` at minor 5: always `seat_count`, `seat_config`, `share_permissions`, `parent_node_id`, `api_port`, plus `last_seen_age_ms` and `registration_source` | any |
| `nodes.upsert`, `nodes.remove` | registry; `nodes.remove` answers `{removed}` (was `{was_present}`) | discovery (and legacy) |
| `nodes.update_display_outputs` | registry; `node.updated` with `fields: ["display_outputs"]` when changed; ≤ 64 objects, ≤ 64 KiB | nodes-proxy |
| `nodes.update_audio_ports` | registry; `null` clears, absent keeps; `node.updated` with the changed fields | audio |
| `nodes.http` | `src/node_gateway.rs`: URL from the registered host and the selected port (`api` or `stream`, `unavailable` if undeclared), current per-node token or the controller-wide token added by the core, credential headers refused, inline bodies ≤ 32 KiB (`resource_exhausted` over), ABI 1.1 streamed request bodies and `response_stream` results (NODES-HTTP-STREAMED, via the host's new `CoreService::call_streamed`); a node silent past the deadline is `uncertain`, an unreachable one `backend_unavailable` | any |
| `nodes.credential.open`, `.revoke`, the node gateway, the edge forward | handles bound to capability and generation, methods, path prefix, TTL 1-300 s, `max_uses`, `for_request` (checked with `Host::request_in_flight`), ≤ 256 per capability. Gateway: loopback listener, egress profile `core-node-gateway` resolved to it in lease plans, `gateway_url` = `http://127.0.0.1:<port>/n/<handle>`, both bodies streamed, token injected, transfers cut on revocation. Edge forward: `ozma-node-forward`/`ozma-node-path` answers are fetched by the core (`HostConfig::node_forward`) and streamed to the client; node 401/403 never relayed (502). Revoked at expiry, by `revoke`, when the node leaves and when the generation stops serving (1 s sweep and on every use). `revoke` of a foreign handle answers `{revoked: false}` | any |
| `focus.activate`, `focus.active` | C3 focus owner (`session` accepted) | any |
| `focus.set_scenario` | C3; now any capability (was legacy only); answers `{active_node_id, scenario_id, previous_scenario_id}` as the schema requires | any |
| `focus.route_current` | the input-routing hook's last delivery `{epoch, target}` (`target` with `vnc` as `{host, port}`) | input |
| `controller.info` | controller ID = `kid` of the controller identity key, version, start time, `auth_enabled`, `api_port`, `public_origin` (`OZMA_PUBLIC_ORIGIN`, else the OIDC issuer) | any |
| `capabilities.list`, `capabilities.get` | `Host::registry`: ID, version, generation, lifecycle state, implementation, provided contracts, route paths. The registry read the core's aggregators (status, health, GraphQL, MCP) use | any |
| `extensions.register`, `.unregister` | `src/core_ext.rs`: a registration names a point and a method of the caller's own provided contract, belongs to its generation (dropped when it stops serving), one per capability and point; single-contributor points (`session.node_trust`, `sharing.peers`, `edge.host_route`) refuse a second capability (`conflict`); `auth.browser_session` refused (`invalid_request`, removed at minor 5). The core calls back with the new `Host::call_provided`, bounded by the registration's `timeout_ms` | any |
| extension point `node.registration.response` | `ExtensionContributor`, wired into `POST /api/v1/nodes/register`; the route keeps only the allowed keys (now with minor 4's `mesh_ca_expires_at`, `previous_ca_not_after`) | contributor: mesh-connect |
| extension points `status.section`, `session.node_trust`, `sharing.peers`, `edge.host_route` | `Extensions::status_sections` (parallel, `{"available": false}` on failure), `node_trust` (none = not trusted), `peers` (5 s cache), `host_claims`/`claim_for` (asked at registration, kept only within local policy `host_routes` and never a controller name, listener must be one of the contributor's `port` leases) | any / single contributor |
| `resources.set_owner`, `.clear_owner`, `.get_owner` (RES-10) | `src/core_ext.rs`: the caller becomes the provider; another provider is `conflict`; entries go when the provider unloads; `resource.owner_changed` on each change | any |
| `audit.append` | the core is the audit log's single writer (`CoreAudit`, C1's v2 hash chain in `<controller>/audit_logs`, keyed with `OZMA_AUDIT_HMAC_KEY_FILE`); the core fills capability, generation and the `on_behalf_of` principal | any |
| topics `node.*`, `user.*`, `settings.changed`, `resource.owner_changed` | published on the host bus, fanned out to every subscriber; the core descriptor now lists core contract minor 5 and the two new topics | — |

NODE-LIVENESS: the core evicts stale nodes every 5 s by registration
source (`mdns`/`auto_configure` after 2 requery intervals, `direct`/`phone`
after 6; `OZMA_MDNS_REQUERY_INTERVAL`, default 15 s), publishing
`node.removed` with `reason: evicted`; `OZMA_CORE_NODE_EVICTION=0` turns it
off.

Host changes (`ozma-capability/src/host.rs`, needed by the operations
above): `Host::call_provided`, `Host::registry`, `Host::request_in_flight`,
`CoreService::call_streamed` with `CoreReply` (the host relays a core's
streamed result like a provider's), and `HostConfig::node_forward`.

### Not implemented, and why

* `sessions.get` returns no transport session: the core initiates no X25519
  sessions yet (main.py's `SessionManager` does until C6), so every node
  answers `{established: false}`. The `session.node_trust` contributor is
  callable for when the core initiates them.
* `status.section`, `session.node_trust`, `sharing.peers` and
  `edge.host_route` are registered and callable, but their consumers stay in
  main.py: `GET /api/v1/status` (it embeds main.py's `meeting_detect`),
  the session monitor, the sharing proxy and the service-proxy Host
  hand-off. Moving those routes is C6/G-core work. The edge does not yet
  redirect or forward claimed hosts.
* Fault `code` (A4.6) and ABI 1.2–1.4 route fields: the host is at ABI 1.1
  (B1.2); the contract also says the core originates no codes.
* The capability-state topic `capability.state_changed` is not published.
* Streamed `nodes.http` is tested at the service level (`call_streamed`);
  the Rust SDK client has no streamed-call API, so it is not exercised over
  the wire.

## Transitional bridges

Replaced: none of B6's `nodes.*` bridges remained (INT-1 replaced them).
`focus.set_scenario` is no longer legacy-only.

Kept, for C6:

* `legacy.nodes.snapshot`: main.py's `NodeInfo` mirror needs the
  registered `host` (the `nodeView` shows `vm_guest_ip` as `host`) and
  `last_seen` on the core's monotonic clock, so `nodes.list` cannot replace
  it without changing where HID packets go.
* `legacy.events.put` (B6 stand-ins' events onto `state.events`) through
  `ControllerCore::bridge`.
* New: `legacy.audit.append`, the shim that makes main.py's `AuditLogger` a
  client of the core (`CoreAuditShim` in the launcher: `start` opens no
  file, `log_event` queues the entry for the core). Nothing in main.py
  constructs an `AuditLogger` today (`audit=None`), so this changes no
  current output; `GET /api/v1/audit` (legacy) reads the files the core
  writes.

## Conformance suite

`ozma-controller/tests/c7_conformance.rs` builds the integrated core over a
temporary controller directory (key store with controller identity, Ed25519
and X.509 mesh CA, an export-method backup store, a user with email, a node
pointing at a fake node), a real host with the core descriptor at minor 5,
and one in-process stub per capability (26: the 25 plus an intruder that
requires every core method), each with its manifest's core requirement and
`setting`/`secret` leases at ABI 1.1. The runtime side of every stub
requires every method, so each denial is the host's or the core's. Result
matrix: `target/tmp/c7/conformance.json`.

* Every lister of each of the 36 methods: 156 schema-valid answers. Three
  documented faults come from the lister's own manifest: `plugins`
  `settings.get` and `secrets.open` are `denied` (its manifest declares no
  `setting` or `secret` lease), `input` `secrets.seal` is `not_found` (no
  secret lease, so no handle; input seals HID with a `sessions.get` handle,
  which the core does not issue yet).
* A capability that does not list the method: `denied` by the host (36).
  The intruder: `denied` by the core for the 12 allow-listed methods; for
  the others it is admitted and its schema-invalid arguments are
  `invalid_request`.
* 32 fault cases: `not_found` (unknown node, user, mesh, capability),
  `conflict` (stale settings revision, another resource provider, a second
  single contributor), `denied` (outside the settings namespace, read-scoped
  `settings.set` on behalf, password `sessions.create`, ID token with
  `scopes` or a foreign `iss`, `jwt` key outside its allow-list, key backup
  without `admin`), `unavailable` (undeclared `stream` port),
  `resource_exhausted` (node body over 32 KiB), `invalid_request` (credential
  header, no port member, TTL bounds, removed point, foreign backup blob).
* Deadlines: `nodes.http` to a stalled node with `timeout_ms: 400` ends after
  420 ms with `uncertain`.
* Streamed `nodes.http`: a 100 000-byte node body as data frames; an
  80 000-byte streamed request body reaches the node.
* Gateway: token injected, outside the prefix 403, wrong method 403, after
  revoke 403, after the generation unloads 403. Edge forward: the node's
  answer reaches the client (200); a node 403 is never relayed (502).
* Extensions through the host: registration response, status sections (a
  slow one is `{"available": false}` within its 200 ms), node trust, peers,
  host claims (the claim local policy allows kept, the other refused).
* Fan-out: `settings.changed`, `resource.owner_changed`, `node.updated`,
  `node.registered`, `node.removed`, `focus.changed` and `user.created`
  (C1's `POST /api/v1/users`) reach all 26 subscribers, bodies valid against
  the event schemas, `settings.changed` without the value.

## B5 against the real core

The host is at ABI 1.1 and the live set uses ABI 1.2–1.4 fields and core
minor 4–5, so B5 still skips on the live set (as in B1.1). Run against the
A4.4 snapshot (`controller-migration/artifacts` `29636873b`, core contract
minor 1, extracted to `/tmp/c7-b5-snapshot`), as B1.1 did:

    OZMA_B5_REPO=/tmp/c7-b5-snapshot cargo test -p ozma-controller --test b5_real_core

`b5_real_core.rs` includes B5's three suites unchanged; its build script
sets `cfg(b5_real_core)`, under which `b5_support::CoreStub` sends every
core call to the integrated core first and passes the answer on when it is
schema-valid under the snapshot's contract; otherwise the stub's sample
stands in (so B5's routing assertions keep their meaning) and the real
outcome is recorded in `target/tmp/b5/real-core-*.json`. 11 of 11 tests
pass. Of 132 core calls: 25 answers passed on as is; 29 valid answers in
the minor-5 shape the minor-1 schema refuses (`nodeView` with minor 3–5
members, `controller.info` with `api_port`, `identity.public_keys` with
C4.1 members, `nodes.upsert`); the other 78 are the core's faults for B5's
sample arguments: 22 `invalid_request` for the minor-1 shapes C4-WIRE-NAMES
replaced (`secrets.open {resource}`, `identity.sign {domain, data_b64}`,
`secrets.derive`, `secrets.unseal`) and for the snapshot's extension
points, 29 `denied` for settings keys outside the namespace and for
`users.authenticate` with a wrong password, 14 `not_found` for sample node
and user IDs, 13 `unavailable` for nodes without an API port and for
credentials (no gateway in that fixture). B5 on the live set needs B1.2 (ABI 1.3/1.4).

## Ports against the real core

A port's suite builds its own host with its mock as `CoreService`; no port
reads a core endpoint from the environment. Each port below was run from a
scratch copy under `/tmp/c7-ports/` (the port worktrees are untouched): its
`ozma-capability` path pointed at this branch's crate, `ozma-controller`
added as a dev-dependency, and the mock's `call` forwarding to the
integrated core (`/tmp/c7-ports/real_core_adapter.rs`), whose registry is
seeded from the mock's nodes (with owners and shares, the fixture node token
and `OZMA_AUTH=1`, as the mocks report).

| Port | Result against the real core | Mismatches and causes |
|---|---|---|
| grid | **pass** (in-tree: `ozma-controller/tests/grid.rs` and the P1 gate use the real core's `settings.get`) | — |
| nodes-proxy (ABI 1.0 port) | unit 8/8; behaviour 5/8; fixtures 628 of 631 steps | `edge_forward_handle`: the real edge forward served the node's bytes and the single-use handle, then the test reads the mock's internal handle table (harness only). `denied_fixtures`: toggles the mock's `auth_enabled` (the real core's is fixed). `remote_control_requires_a_user`: node and service principals get 401 from the ABI 1.1 host (route `principals`) where the port's ABI 1.0 host let them through to the capability's 403 (host, not core). Fixtures `remote-control-0/1/3`: online counts and seat parents come from `last_seen_age_ms` and `parent_node_id` in the fixture's node list, which the real registry derives itself (liveness from heartbeats, seats from `PUT seats`). Two ABI 1.1 field additions in its tests (`auth_method`, `upgrade`/`client_cert`) |
| discovery (ABI 1.0 port) | unit 17/17; events 3/3; fixtures 4/4; probes 2/2; process 1/1; mDNS 3/4 | `interop_with_python_zeroconf` compares the mock's stored upsert body with the legacy registration byte for byte; the real registry holds a `nodeView` (registration plus controller fields), so the equality fails although the upsert calls match. ABI 1.1 adaptations: `Phase::Ping` arm in `src/lib.rs`, `HttpCall` fields in tests |
| screens (ABI 1.1 port) | unit 14/14; behaviour 10/10; fonts, lvgl, trust pass; fixtures 339 of 340 steps | `display-topology`: the fixture node's `machine_class` `appliance` is not a legacy class (`state.MACHINE_CLASSES`); the core normalises it to `workstation`, the mock kept it |

Not run against the real core in C7 (each needs its own adapter for mock
state its tests read back): observability, automation, power-devices,
audio, control-surfaces, identity-services, remote-access, cameras,
home-iot, broadcast, mesh-connect, input. Six of them (identity-services,
screens, remote-access, cameras, home-iot, broadcast) already build against
an ABI 1.1 `ozma-capability` with the same `CoreCall`/`CoreService`; the
others are on ABI 1.0 and need the adaptations noted for nodes-proxy and
discovery.

## Mock-vs-contract disagreements

The core follows the contract in each case.

| Port mock | Mock | Contract (core) |
|---|---|---|
| automation, observability, mesh-connect | `secrets.open {resource}`, `secrets.seal` → `{envelope_b64}`, `secrets.unseal {envelope_b64}` (pre-C4-WIRE-NAMES) | `{lease, operations}`, `{sealed, algorithm, key_id}`, `{handle, sealed}`; `envelope_b64` only as the stored SEALED-SECRET-FORMAT member |
| automation | `secrets.open` answers `{handle}` only | `{handle, secret, operations, expires_at_ms, algorithm, key_id}` |
| identity-services | `users.authenticate` allows identity-services; `extensions.register` takes `auth.browser_session` (`idp.validate_session`); no `sessions.create` | minor 5 (IDS-SESSION-OWNER): authenticate for remote-access and media only, the point is removed (`invalid_request`), `sessions.create` for federated logins |
| audio, cameras, discovery and most other mocks | seeded settings answer `revision: 1` | an operator value the store has not written is read through at `revision: 0`; the first `settings.set` gives 1 |
| screens, power-devices | `settings.set` ignores `expected_revision` | compare-and-set, `conflict` on mismatch |
| screens | `secrets.open` answers `expires_at_ms: 0`, `algorithm: "mock"` | the handle's real expiry and algorithm |
| screens fixture | keeps `machine_class: "appliance"` | the registry accepts `workstation`, `server`, `kiosk`, `camera` (legacy `MACHINE_CLASSES`) |
| discovery | `nodes.upsert` stores and answers the registration as sent | answers the merged `nodeView` with controller fields; source `mdns` or `auto_configure` recorded |
| discovery | `nodes.remove` of an unknown node `{removed: false}` | same (the INT-1 core answered `not_found` and `{was_present}`; fixed) |
| nodes-proxy | no `port` selector or streamed `nodes.http`; edge forward done by the harness | `port` (minor 4), streamed bodies, edge forward by the core |
| nodes-proxy, every mock | node tokens: one fixture token for every node | with auth enabled the core issues per-node tokens at registration (D1/D2) and injects the node's own token |

Findings in the manifests: `plugins` requires `settings.get` and
`secrets.open` but declares no `setting` or `secret` lease, so both are
always `denied`; `input` requires `secrets.seal` without a `secret` lease
(it seals with a `sessions.get` handle, which needs core transport
sessions).

## What remains for C6 and G-core

C6 (legacy shims):

* C6.1 node HTTP inventory is recorded in
  `gate/C6.1-NODE-HTTP-INVENTORY.md` on
  `controller-migration/c6-1-node-gateway`. C7 already removed
  `legacy.node_tokens.get`; the inventory classifies the remaining Python
  callers by bounded `nodes.http`, streamed gateway, edge-forward and
  protocol-specific transport. Migration is still required before G-core.

* `legacy.nodes.snapshot` and `CoreRegistryShim` (main.py's `NodeInfo`
  mirror), `legacy.events.put`, and the new `legacy.audit.append`
  (`CoreAuditShim`).
* Move `GET /api/v1/status` into the core with `status.section` (it still
  needs main.py's `meeting_detect`), the X25519 session monitor
  (`session.node_trust`, then a real `sessions.get` handle for input), the
  sharing proxy (`sharing.peers`), and the service-proxy Host hand-off
  (`edge.host_route` claims are kept, the edge does not act on them yet).
* INT-1's list stands: the auth shim, `--legacy-node-tokens`, JWT issuing
  and the mesh CA in the core (Python's `MeshCaIssuer` must stop rotating
  once its CA is in the core), C1's four credential-forward routes and
  `api_origin`.
* Fill the remaining settings sources at the settings import (sealed
  members such as `observability.supervisor.token_sealed` and the TURN
  secret are sealed then, never read through).

G-core blockers:

* C5: full state import into the core and the reverse export (settings
  store, ownership entries and extension registrations are new core state).
* C6 as above.
* B1.2: the host at ABI 1.3/1.4 (route `forward`, `pass_typed`,
  `credential`, `browser_session: "optional"`, fault `code`), so the live
  manifests are admitted and B5 runs on the live set.
* Port cut-overs: the mocks listed above move to the contract names and
  shapes; each port's suite then runs against the core through an adapter
  like `/tmp/c7-ports/real_core_adapter.rs`.

## Commits (on `7744c12b1`)

| Commit | Subject |
|---|---|
| `4c5bbfb5b` | feat(capability): let the core call capabilities, stream core answers and forward node bodies |
| `1fbf13940` | feat(controller-core): serve nodeView at core minor 5 and the node update methods |
| `4a28994b0` | feat(controller-keystore): sign OIDC ID tokens and export the key backup blob |
| `76e9b586a` | feat(controller-auth): add sessions.create and userView email |
| `1ba56674d` | feat(controller): serve every core contract operation the manifests require |
| `da5d7b40f` | test(controller): add the C7 conformance suite and run B5 against the real core |
| (this file) | docs(controller): record the C7 results |
