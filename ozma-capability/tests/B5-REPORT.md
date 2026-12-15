# B5: event bus and RPC routing in the core

Plan node B5 (`docs/controller-capability-migration-plan.md`). Gate: every
A2 event and call is expressible and routed with scope and generation
checks; every subscriber receives every event.

Branch `controller-migration/b5-bus-check` on top of `54a346847` (B1 + B4).
Contract A4.3, `sdk-a4` at `87ddfe8`.

**B1.1 note.** On `controller-migration/b1-1-host` (ABI 1.1) these suites
run against a capability set written for revision 4: the
`controller-migration/artifacts` snapshot `29636873b` (core contract minor 1)
passes all three. The live set since `1628c038e` (GEN-5, A4.5) declares core
contract minor 2, and seven manifests (grid, media, mesh-connect, msp-it,
nodes-proxy, screens, video-streams) use ABI 1.2 fields (egress ranges, route
`credential`, route `forward`). An ABI 1.1 core must not admit them, so the
suites print `SKIP` for such a set. Running them against it is B1.2's work.

## Result

| Gate item | Result |
|---|---|
| `cargo build -p ozma-capability -p ozma-capability-workload` | pass |
| `cargo clippy -p ozma-capability -p ozma-capability-workload --all-targets -- -D warnings` | pass |
| `cargo test -p ozma-capability -p ozma-capability-workload` | pass: 56 earlier `ozma-capability` tests, 11 new B5 tests, 1 new unit test, and the 22 `ozma-capability-workload` tests |
| All 25 manifests admitted by the Rust host (crypto policy and local policy) | pass |
| Rust and Python set checkers on the same sets | agree on 22 of 22 sets, and give the same load order on the full set |
| A2 edges accounted for | 363 of 363. 362 have an expression; 1 has none (see [Edges not expressible](#edges-not-expressible)) |
| Every `requires` pair and method routed | 211 calls over 58 pairs, all reach the right provider and return schema-valid results |
| Every declared topic delivered to every subscriber exactly once | 149 topics, 180 deliveries, no missing or duplicate deliveries; the core relay gets all 149 |
| Undeclared calls and publishes denied by the host | 716 attempts, all `denied`; no provider or subscriber saw any of them |
| `on_behalf_of` scope checks | pass (SDK path and raw wire peer) |
| Generation fencing during a hot update | pass |
| Fan-out under load | no loss and per-publisher order while the queue holds the backlog; with the default queue every loss is reported in `dropped` |
| Bugs found in `ozma-capability` | 2, both fixed (see [Bugs fixed](#bugs-fixed-on-this-branch)) |

## Inputs

Read-only, from the main checkout `/applications/data/projects/ozma` (at
`d6e7d6537`; `capabilities/` and `docs/controller-migration/` are untracked
there):

- `capabilities/<id>/manifest.json` for 24 capabilities, plus
  `capabilities/media/manifest.draft.json`;
- `capabilities/core/core.json` (sha256 `1d3ddfdd2989b071…`),
  `capabilities/local-policy.json` (`86dfa3ef131d10b6…`), and each
  `overrides.json` and `contract.schema.json`;
- `docs/controller-migration/callback-graph.json` (`f4d57d775f3b650d…`, the
  hash `index.json` records).

The suite records the SHA-256 of every file it reads in
`target/tmp/b5/set.json` (`input_digests`).

The source manifests are unsigned. The suite signs copies at test time
through `tests/b5_support/a4_checker.py`, which calls the A4 checker's `sign`
with the golden test key `pq-2025` (ML-DSA-65), the same way
`manifest_gen.py --verify` does. It then runs the checker's `admit` on each
copy (all 25 pass). The Rust host verifies those Python-made signatures under
the contract's default crypto policy (`ml-dsa-65`, rule `any`), trusting the
golden public key. If Python is missing, the suite signs in Rust with the
same seed and first checks that the seed derives the golden public key.

## 1. Set admission, Rust against Python

`b5_set.rs::full_set_admits_and_rust_python_agree`:

- All 25 signed copies verify. A tampered copy and an unsigned copy are
  rejected.
- Rust `verify_set` passes the full set, with the same load order as Python
  `verify_set`: `mesh-connect, audio, automation, observability,
  video-streams, cameras, broadcast, power-devices, control-surfaces,
  discovery, grid, home-iot, identity-services, input, media, msp-it,
  network-services, nodes-proxy, plugins, remote-access, rpa-vision,
  screens, security-filtering, storage-backup, voice`.
- `Host::admit` takes all 25 one at a time, and each is activated with a
  stub attached. Admission order: `discovery, mesh-connect, audio,
  automation, observability, video-streams, cameras, broadcast, input,
  power-devices, control-surfaces, grid, rpa-vision, home-iot,
  identity-services, media, msp-it, network-services, nodes-proxy, plugins,
  remote-access, screens, security-filtering, storage-backup, voice`.

The Rust and Python checkers gave the same verdict on all 22 sets: the full
set and 21 perturbations of it. The perturbations are: missing provider,
duplicate publisher, exact subscription without a publisher, wildcard
subscription without a publisher (accepted by both), subscription under
another major, route conflict between capabilities, route conflict with a
core route, `min_minor` too high, dependency cycle, ABI minor newer than the
core's, duplicate provider, a capability requiring its own contract, wildcard
publication, empty `requires[].methods`, unknown provider major, duplicate
capability, an `auth: none` capability missing from policy, an unlisted
unauthenticated write route, core `reserved_prefixes`, conflicting core
routes, and a topic published by both the core and a capability. The error
texts match too, apart from how each side prints the ABI and the schema
messages. **No disagreement found.**

Differences that do not change a verdict:

- **Admission order.** The host admits one manifest at a time and checks
  the loaded set plus the newcomer. Every exact subscription therefore needs
  its publisher admitted first. The dependency-first load order that
  `verify_set` returns does not guarantee this. Admitting in that order fails
  at `mesh-connect: subscribes to
  org.ozma.controller.discovery.peer.discovered/1 with no publisher`. The
  suite admits providers and exact-subscription publishers first, which works
  for this set.
- **Mutual exact subscriptions** (gap, not fixed). Two capabilities that
  each subscribe exactly to the other's topic pass `verify_set` (Rust and
  Python agree). Neither order of one-by-one admission works, because the
  host has no set admission. This set has no such pair. See
  `b5_set.rs::mutual_exact_subscriptions_need_set_admission`.
- **Extra keys in `core.json`.** `CoreDescriptor::from_value` refuses
  unknown keys, but `core.json` also carries `$comment`, `routes`,
  `extension_points`, `fallback_routes` and `a3_inventory_sha256`. Python
  ignores them. The suite passes only `contract`, `contracts`, `topics` and
  `reserved_routes`.
- **Local policy keys.** Both set checkers consume only `unauthenticated`.
  The other keys in `local-policy.json` (`node_credentials`,
  `client_certificates`, `browser_session`, `set_cookie`) are edge rules that
  neither set checker enforces.

## 2. Every A2 edge

`b5_edges.rs::every_a2_edge_is_accounted_for` classifies all 363 edges. It
applies the A2 resolutions and the GEN-2/GEN-3 decisions, using the same
mappings as `manifest_gen.py`, then checks each result against the manifests:

- an `rpc` expression needs the consumer's `requires` to allow the method and
  the provider's schema to declare it;
- an event expression needs a published topic that the subscriber's
  subscriptions match.

The decisions applied are the providers' `rpc_decisions`, `requires_remove`
and `events.unsubscribe`, and the core's `operations`, `imports`, `unmapped`
and `extension_points`. The precedence is: a provider decision on the
symbol, then the A2 resolution, then the edge kind.

| A2 kind | rpc-method | rpc-contract | core-operation | core-import | extension-point | event | core-relay | dropped | intra-capability | not-expressible | total |
|---|---|---|---|---|---|---|---|---|---|---|---|
| event | 0 | 0 | 0 | 0 | 0 | 9 | 41 | 3 | 0 | 1 | 54 |
| rpc | 72 | 0 | 38 | 0 | 3 | 3 | 0 | 23 | 0 | 0 | 139 |
| shared-state | 0 | 0 | 48 | 0 | 0 | 0 | 0 | 31 | 0 | 0 | 79 |
| import | 0 | 23 | 1 | 38 | 0 | 5 | 0 | 19 | 5 | 0 | 91 |
| **all** | **72** | **23** | **87** | **38** | **3** | **17** | **41** | **76** | **5** | **1** | **363** |

What each column means:

- **rpc-method:** a provider method, allowed by the consumer's `requires`
  and declared in the provider's schema.
- **rpc-contract:** a type import. The consumer requires the provider's
  contract.
- **core-operation:** a core `operations` entry the consumer requires, or a
  "Core-owned" decision.
- **core-import:** the core `imports` replacement (SDK types or core
  operations).
- **extension-point:** a decision naming one of the core's extension
  points (`status.section`, `session.node_trust`).
- **event:** a topic published by the producer (or by the caller, for
  RES-02/04/11/15) and matched by the subscriber.
- **core-relay:** an event read by the core's aggregators. The core relays
  every publish to the UI event stream (core `notes`).
- **dropped:** a recorded reason: `rpc_decisions` "Not an operation",
  `requires_remove`, `events.unsubscribe`, core `unmapped`, RES-06/RES-14
  (moved to SDK types), or an aggregator import.
- **intra-capability:** an edge left inside one capability by the A3
  splits.

Per-row reasons are in `target/tmp/b5/edges.json` (`rows`). The plan edge
dropped in A2 (automation → control-surfaces) is not in the edge list.

### Edges not expressible

| Edge | Source | Why |
|---|---|---|
| cameras → core, `event`, topic `*` (`event_queue=state.events`) | `controller/main.py:819` | cameras declares no publication, so there is nothing to relay. cameras' `overrides.json` notes (item 2) say `CameraRecordingManager` is given `state.events` but its `on_event` is never called and `_drain_events` is a no-op. The edge is a queue handed over and never used, not a publication. It needs a formal decision in cameras' overrides (drop the edge, or declare the topics if recording triggers get implemented). |

Notable expressions:

- **RES-03** says scenario activation moves to core `focus.activate`.
  broadcast instead calls `automation#scenarios.activate`, which calls the
  core focus operations itself (automation's contract). control-surfaces
  uses `automation#scenarios.*` and core `focus.active`.
- **RES-12** says network-services subscribes to core node events.
  network-services subscribes to nothing. Its `rpc_decisions
  [state.network_inventory]` makes the inventory internal to the capability,
  and that decision also covers the import edge of the same pair.
- **Aggregator edges** (`gql.*`, `mcp_server` into the core): events are
  core-relay. The imports and calls are dropped by decision: the core never
  calls a capability, and RV-MCP moves the MCP server to rpa-vision.
- voice's and plugins' `requires` list 12 media methods, but media has only
  an inventory draft with no method schemas. The stub answers them, so they
  route, but they are unchecked.

### Per capability

The edge columns count an edge once for each side it touches. `calls ok` is
calls routed from the capability that reached the right provider with
schema-valid arguments and results. `pub` is topics published. `recv` is
deliveries received / expected.

| capability | edges | rpc-method | core-op | event/relay | dropped | other | calls ok | pub | recv |
|---|---|---|---|---|---|---|---|---|---|
| audio | 16 | 5 | 2 | 3 | 5 | 1 | 5/5 | 6 | 10/10 |
| automation | 35 | 11 | 2 | 8 | 11 | 3 | 11/11 | 14 | - |
| broadcast | 16 | 9 | 1 | 0 | 2 | 4 | 9/9 | 1 | - |
| cameras | 28 | 12 | 5 | 0 | 7 | 4 | 17/17 | 0 | 1/1 |
| control-surfaces | 28 | 15 | 6 | 1 | 4 | 2 | 16/16 | 5 | 149/149 |
| discovery | 36 | 0 | 14 | 12 | 2 | 8 | 6/6 | 6 | - |
| grid | 0 | 0 | 0 | 0 | 0 | 0 | 1/1 | 0 | - |
| home-iot | 15 | 0 | 2 | 4 | 6 | 3 | 4/4 | 11 | 7/7 |
| identity-services | 4 | 0 | 3 | 0 | 1 | 0 | 5/5 | 0 | - |
| input | 21 | 3 | 11 | 0 | 2 | 5 | 10/10 | 2 | - |
| media | 17 | 0 | 2 | 0 | 0 | 15 | 3/3 | 0 | - |
| mesh-connect | 34 | 17 | 6 | 2 | 2 | 7 | 8/8 | 4 | 2/2 |
| msp-it | 29 | 10 | 2 | 4 | 8 | 5 | 8/8 | 18 | - |
| network-services | 20 | 13 | 0 | 2 | 5 | 0 | 16/16 | 18 | - |
| nodes-proxy | 3 | 0 | 0 | 0 | 3 | 0 | 5/5 | 0 | - |
| observability | 37 | 16 | 4 | 5 | 10 | 2 | 5/5 | 11 | - |
| plugins | 3 | 0 | 0 | 0 | 1 | 2 | 4/4 | 0 | - |
| power-devices | 9 | 3 | 0 | 3 | 1 | 2 | 4/4 | 6 | 5/5 |
| remote-access | 23 | 2 | 9 | 1 | 7 | 4 | 12/12 | 4 | - |
| rpa-vision | 31 | 6 | 10 | 3 | 9 | 3 | 14/14 | 5 | - |
| screens | 13 | 3 | 2 | 0 | 3 | 5 | 11/11 | 0 | - |
| security-filtering | 12 | 7 | 0 | 4 | 1 | 0 | 10/10 | 10 | - |
| storage-backup | 8 | 1 | 0 | 4 | 2 | 1 | 9/9 | 4 | - |
| video-streams | 49 | 10 | 7 | 9 | 14 | 9 | 7/7 | 1 | 6/6 |
| voice | 11 | 1 | 0 | 0 | 2 | 8 | 11/11 | 0 | - |
| core | 223 | 0 | 86 | 51 | 44 | 42 | - | 23 | - |

## 3. Routing through the host with 25 stubs

`b5_bus.rs` loads the full set into one host, with an in-process stub
attached to each capability and a stub for the core's contract.

- Each stub answers every method its contract schema declares. It checks
  the arguments against `rpc.<m>.request` and returns an instance of
  `rpc.<m>.response`, generated from the schema and checked with
  `jsonschema`.
- Each stub records the events it receives and checks their data against
  the publisher's `event.<topic>` schema.
- Each stub's SDK runs with a widened manifest: every contract required,
  with all methods, and every topic publishable. The SDK therefore refuses
  nothing locally, and every check below is the host's.

| Test | What it shows |
|---|---|
| `every_required_method_routes` | One call for each of the 210 `requires[].methods` entries and for the 1 pair without a list (media → video-streams). That is all 58 provides/requires pairs. Each call reached the declared provider, with the right caller, and arguments and results were schema-valid. 199 calls were checked against schemas; 12 went to the media draft, which has no schema. |
| `every_topic_reaches_every_subscriber_once` | One publish for each of the 149 declared topics (126 from capabilities, 23 from the core). Each gave exactly the 180 expected deliveries: none missing, duplicated or unexpected. The publisher was named correctly, data matched its schema, and `seq` was contiguous per subscriber with no `dropped`. Wildcard subscribers are included: control-surfaces (`org.ozma.controller.*`) got all 149. The one exact plus wildcard double match (control-surfaces, `input.hotkey.pressed`) was delivered once. A core-local relay subscriber (`org.ozma.controller.*`) got each of the 149 topics once. |
| `undeclared_calls_and_publishes_are_denied` | 567 calls to contracts not required, 57 calls to methods outside `requires[].methods`, 75 publishes outside `events.publish` (another capability's topic, a core topic, an unknown topic) and 17 publishes under the wrong major. All were `denied`, and no provider, subscriber or relay saw any of them. `publish_core` on a capability topic is also refused. |
| `on_behalf_of_carries_exactly_the_edge_authority` | audio handles `GET /api/v1/audio-fabric/snapshot` and calls `mesh-connect#connect.get_mic_curves` and core `focus.active` on behalf of the request. Both receive principal `alice`, session `sess-1` and exactly the granted scopes, unexpanded (`[read]`, `[admin]`, `[read, write]`). A call without `on_behalf_of` carries no principal. mesh-connect passes the authority on to core `extensions.register` (chained). `on_behalf_of` is denied for an rpc without a principal, an event delivery, an `auth: none` request (identity-services `/.well-known/openid-configuration`), and a request already answered. |
| `on_behalf_of_is_checked_by_the_host_per_generation` | A raw wire peer serves generations 2 and 3 of audio and sends IDs that the Rust SDK would refuse. A request in flight on the caller's generation is accepted, and the provider sees alice / `[read]`. Denied: a fabricated ID; a request in flight but a method outside `requires`; a request in flight on the other generation of the same capability; the same request after it is answered. Naming a request still in flight on a draining generation is allowed by that generation. |
| `hot_update_fences_provider_generations` | audio calls mesh-connect (drain 400 ms), and mesh-connect is hot-updated in the middle of the calls. A call finishing inside the drain keeps its answer from the old generation. A call held past the drain (its handler sleeps 3 s) resolves `uncertain` 351 ms after the swap, and the late answer is discarded. Its exact retry (same `request_id`) runs on the new generation. Calls after the swap go to the new generation, and 227 background calls across the swap all succeeded. The old launch handle is revoked and the old generation is `Unregistered`. `fence_generation` in the middle of a call gives `uncertain`, then `unavailable`, until generation 3 serves. |

## 4. Fan-out under load and throughput

`b5_bus.rs::fan_out_under_load` uses 4 publishers and 16 subscribers. Half
the subscribers use a wildcard only; the other half use exact subscriptions
plus a wildcard on the same topics. Three runs:

- **sequential:** the Rust SDK, awaiting each publish;
- **pipelined:** a raw peer writes 64 event frames back to back before
  reading their acks;
- **default queue:** like pipelined, but with the default 256-event
  subscriber queue.

`rpc_throughput` runs one caller sequentially and 16 callers concurrently
against one provider. All runs are in-process, on this machine, with
`--release`, `B5_LOAD_EVENTS=10000` and `B5_LOAD_CALLS=20000`:

| Run | Events | Deliveries | Lost | Out of order | Publish rate | Delivery rate |
|---|---|---|---|---|---|---|
| sequential, queue 40000 | 40 000 | 640 000 / 640 000 | 0 | 0 | 43 900 events/s | 273 000 deliveries/s |
| pipelined (64 in flight), queue 40000 | 40 000 | 640 000 / 640 000 | 0 | 0 | 46 500 events/s | 269 000 deliveries/s |
| pipelined, default queue 256 | 40 000 | 202 328 delivered, 437 672 reported in `dropped` (sum 640 000) | all reported | 0 | 46 800 events/s | 233 000 deliveries/s |

| RPC | Calls | Rate |
|---|---|---|
| 1 caller, sequential | 20 000 | 15 100 rpc/s |
| 16 callers, concurrent | 80 000 | 62 100 rpc/s |

Debug build, default sizes (2 000 events per publisher, 2 000 calls): 9 300
events/s publish, 23 000 deliveries/s, 1 700 rpc/s sequential and 5 500
rpc/s concurrent.

The subscriber queue bound (`HostConfig::event_queue`, default 256) decides
whether a burst is lost. A burst larger than the queue, published faster
than one subscriber can acknowledge, loses the oldest events. Every lost
event is reported through `dropped` on the next delivery, as the contract
requires. The gate "every subscriber receives every event" holds while the
queue holds the backlog. Sizing that queue is a deployment choice.

## Bugs fixed on this branch

1. **Events could reach the bus out of order** (`0865cd849`, `src/host.rs`).
   The host served each event frame from a separate task. A publisher with
   several events in flight could therefore have them published, and
   delivered, out of order. This breaks "delivery is ordered per publisher
   and topic". In the pipelined run, 6 784 of 128 000 deliveries arrived out
   of order. Events are now published from the connection's read loop in
   arrival order. Receipt handling is unchanged.
2. **Every request scanned every receipt** (`7c9f4e340`,
   `src/receipts.rs`). `Receipts::begin` swept all rows on every request.
   Rows live for the TTL (10 minutes), so the cost of each rpc and event
   grew with the traffic of the last 10 minutes. The core and the
   capability side both use this code. With 16 concurrent callers,
   throughput fell to 2 200 rpc/s after 100 000 calls, and publishing ran at
   9 400 events/s. The sweep now runs at most once per second, and the row a
   request names expires exactly. That gives 62 100 rpc/s and 46 500
   events/s. A unit test covers exact expiry between sweeps, and the A4
   receipt vectors still pass.

## Gaps found, not fixed

- **No set admission.** See section 1: one-by-one admission needs
  publishers first, and mutual exact subscriptions cannot be admitted at
  all.
- **Silent loss on failed delivery.** An event whose delivery fails (the
  subscriber faults or times out), or that is dequeued while the subscriber
  is not serving, is lost without being counted in `dropped`.
  `subscribe_local` drops on a full channel the same way; only the `seq` gap
  shows it. The contract defines `dropped` only for overflow. Found by
  reading the code; not exercised by a test.
- **The Rust SDK gives no order to concurrent publishes.**
  `CoreClient::publish` assigns the request ID and writes the frame when the
  future is first polled. Publishes started together (for example with
  `join_all` of more than 30) can go out in any order. A capability that
  needs ordering must await each publish: about 44 000 events/s in release,
  in-process.

## Running

```
cargo test -p ozma-capability --test b5_set --test b5_edges --test b5_bus
B5_LOAD_EVENTS=10000 B5_LOAD_CALLS=20000 cargo test --release -p ozma-capability --test b5_bus -- fan_out rpc_throughput
```

Environment variables:

- `OZMA_B5_REPO`: the checkout with `capabilities/` and
  `docs/controller-migration/` (default `../../../ozma` from the crate).
- `OZMA_B5_SDK`: the A4 SDK worktree (default `../../sdk-a4`).
- `OZMA_B5_PYTHON`: the Python interpreter (default `python3`).
- `B5_LOAD_EVENTS`, `B5_LOAD_PUBLISHERS`, `B5_LOAD_SUBSCRIBERS`,
  `B5_LOAD_CALLS`: load test sizes.

When the inputs are missing, the tests print `SKIP` and pass. The
machine-readable results are written to `target/tmp/b5/*.json`: `set`,
`set-gap`, `edges`, `calls`, `events`, `denials`, `on-behalf-of`,
`on-behalf-of-host`, `fencing`, `load-events` and `load-rpc`.
