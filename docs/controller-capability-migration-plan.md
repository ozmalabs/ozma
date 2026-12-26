# Controller migration: Rust core with separate capabilities

Status: migration in progress. The Python controller in `controller/` remains
the production controller until the cutover gates in the work DAG below pass.
The integrated Rust core and capability host have passed their recorded
implementation gates. C6.1's caller audit, full C6 ownership suite, gateway,
revocation, and isolated whole-product rollback gates passed on 2026-12-17
(see the recorded report and inventory below). G-core remains open: legacy event/audit/state consumers, core-owned auth/key lifecycle, contract and capability cutovers, and the synthetic differential lifecycle replay are not complete. The legacy queue still feeds `/api/v1/events`, notifications and control surfaces; only node/focus/user core events have moved to direct GraphQL dispatch. Their marked legacy queue copies preserve WebSocket, notifications and control consumers without duplicating GraphQL delivery; unmarked Python rollback events still route through the legacy pump. UI-1/2/3 are a parallel, not core-blocking, first-class target track
defined below.

## Goal

Replace the monolithic Python controller with:

1. A small **Rust core** (`ozma-controller`) that owns identity, auth, the node
   registry, focus, the event bus, the HTTP/WS edge on port 7380 and the
   capability host.
2. Every other controller service packaged as a separate **capability** with a
   manifest, its own lifecycle and a versioned contract with the core.
3. Each capability can be implemented in **Python or Rust** behind the same
   contract, so the migration can proceed one capability at a time.
4. Every capability, including Tiers 4 and 5, ported to Rust. The Python
   capability runtime stays permanently as a supported option for third-party
   capabilities.

Scope (confirmed): "the option to have it in Python" means a capability may
run as a Python implementation under the Rust core. The core has no Python
implementation. The existing Python controller stays available only as the
whole-product rollback, as the node policy already does for `node/`,
`softnode/` and `agent/`.

## Starting point

| Item | Size and state |
|---|---|
| `controller/` | 252 top-level modules plus 11 packages (368 modules in total), ~157k lines. `api.py` alone is 19,096 lines and holds 979 route decorators. |
| Pinned contract | `docs/openapi-controller.json`: 923 paths, 1,113 operations. It is stale: 155 handlers are missing, mostly `/api/v1/media`, Jellyfin-compatible and voice routes. The parity oracle is the union of the pinned spec and a working-tree spec (`docs/controller-migration/openapi-working-tree.json`). |
| Tests | 157 files in `tests/unit/controller/`. |
| Wiring | `main.py::run` constructs ~100 subsystems and connects them with callbacks (for example KDE Connect events to notifications, OCR triggers to alerts). These are the hidden cross-capability dependencies. |
| Shared state | `state.py` (`AppState`, `NodeInfo`) and `node_auth.py` have the highest import fan-in (13 each), then `media_index`, `controls`, `transport`, `auth`. |
| Existing extension models | `controller/component_manager.py` (ABI 1, manifest, refcount, hot update with rollback, per-component ASGI sub-app), `controller/plugin_api.py` (startup plugins with typed registrations), `controller/plugins/` (7 plugins). |
| Existing Rust pieces | `ozma-component` (manifest, registry, refcount, ML-DSA signed releases, `cdylib` driver), `ozma-api` (Axum), `ozma-auth`, `ozma-aperture`, `ozma-transport`, `ozma-mesh`, `ozma-controller-service` (Connect sidecar that calls the Python controller over HTTP), and domain crates (audio, input, capture, rtp, display-ir, device-ir, zigbee, power, usb, thermal, hardware). |
| Node side | `ozma-node/src/controller_compat.rs` (28,776 lines) speaks the Python controller's registration and proxy protocol. The Rust core must keep that wire compatible. |

Pinned paths owned per capability (A1): nodes-proxy 91, msp-it 91,
storage-backup 77, core 75, security-filtering 69, screens 56, audio 50,
mesh-connect 48, network-services 48, automation 38, rpa-vision 37, cameras 35,
broadcast 31, home-iot 30, video-streams 29, observability 29, input 23,
power-devices 20, remote-access 18, grid 10, discovery 7, identity-services 6,
control-surfaces 5. Media, voice and plugins own only working-tree routes.

Existing defects found by A2, to fix during the migration rather than port:
grid's health loop polls `/api/v1/status` without credentials, so any desk
with auth enabled is marked offline and triggers failover (K-grid);
`main.py:261` imports a non-existent `net_integrations.provisioner`, so the
network backend never starts; `ssh_bastion.py` calls `AppState` members that do
not exist; `onboarding` and `gql.dispatcher` wait for topics nothing emits.

## Crossover with ozmad (`../ozmadev/ozmaos` at `f286171`)

`ozmad` is the OzmaOS Supervisor: service manager, admission, leases, seat
broker, boot generations and logs, with no systemd on the host. It is a
development prototype, not a qualified runtime. The controller migration
should reuse its contracts and avoid building a second, competing supervisor.

| ozmad piece | Use in the controller |
|---|---|
| `contracts/broker` (`BrokerRequest`, `StrictJson` rejecting duplicate keys, `BrokerFault`, `RequestAuthorizer`, `AuthorizedRequestContext` with operation and capability grants, 64 KiB frames) | Adopt the same envelope, fault vocabulary and authorization shape for core↔capability RPC. Map `BrokerFault` to HTTP once, in the core. Authority comes from the core's context, never from request payloads. |
| `platform/unix-peer-credentials` | Authenticate capability worker processes on the local socket by peer credentials plus a launch handle. |
| `core/runtime-services` workload lifecycle (`WorkloadBackend`, submit/get/stop, durable desired vs observed state, `NativeProcessBackend`) | On non-OzmaOS hosts the core supervises capability workers through the same trait. On OzmaOS the core does not supervise: it submits each capability as an `ozmad` workload and observes it. |
| SDK `org.ozma.service-dispatch/1` (template, dispatcher, instance, lease, admission) | Describe each capability as a service-dispatch template (`singleton` for most; `per-session` for terminal, remote desktop and similar). This is the record `ozmad` already consumes. |
| `docs/native-host-adapter-contract.md` conformance sequence | Apply it to the capability host adapter: ABI negotiation, typed denial/unavailable/uncertain, bounded frames and deadlines, idempotent request IDs with receipt replay, session-bound handle revocation. |
| `core/settings-broker`, private settings, vault APIs | Source of capability configuration and secrets, instead of each Python module reading its own JSON file and key material. |
| `ozma_log` bounded circular log | Capability log sink on OzmaOS. Off OzmaOS, the same API over the core's log. |
| Portable app manifest and `sign-portable-app` (ed25519) vs `ozma-component` manifest and signing (ML-DSA-65) | These overlap. Capabilities use the `ozma-component` manifest lineage and ML-DSA-65 signatures (decision D2). The signing code moves to `sdk/rust` so `ozmad` can verify capability manifests. `ozmad`'s ed25519 portable-app signing is outside this plan. |
| Seat broker | The controller's `seats.py` and multi-seat grouping become a consumer of the `ozmad` seat broker on OzmaOS. |
| Hypervisor backend (ozmad starts VMs; the soft node owns QMP) | Controller power/VM capabilities call `ozmad` on OzmaOS and must never open a QMP socket themselves. |
| SQLite item store / OzmaFS | Candidate backing store for capability state that today lives in ad-hoc JSON files (`users.json`, `macros.json`, `scenarios.json`, `wg_state.json` and others). |

Constraints from the crossover:

- **Separate repos and workspaces.** Shared crates live in the SDK
  (`sdk/rust`): the broker envelope, peer credentials and ML-DSA component
  signing. Both repos depend on the SDK, not on each other (decision D3).
- **Licences.** The `ozmaos` and ozma licences differ, but one owner holds
  both, so code can move between them freely (decision D4). Shared crates take
  the SDK's licence.
- **ozmad is not production.** The controller core must run on conventional
  Linux, Windows and macOS hosts without `ozmad`. `ozmad` integration is an
  additional backend, not a prerequisite.

## Coordination with the SDK and OzmaOS

### Pins and inputs

For this checkout, record the controller revision and `git ls-tree HEAD sdk`.
The runtime SDK gitlink is `549db9b`. The [capability manifest](../ozma-capability/Cargo.toml)
uses a **separate development snapshot** for the broker, peer credentials and
suite crates. The [snapshot provenance](../vendor/ozma-sdk-candidate/README.md)
pins SDK `7d965693da470a75a5b1d917247410177eeb4d53`. No adjacent `sdk-a5`
worktree is required. Keep both inputs unchanged for reproduction. A build
against this snapshot does not close provenance review or consumer acceptance.

For the remaining state transfer, compare the [C6.1 inventory](../ozma-controller/gate/C6.1-NODE-HTTP-INVENTORY.md)
with the [replay requirements](controller-migration/core-replay/README.md).
Verify ownership, lifecycle replay and rollback before changing any default.
The [Media checklist](../capabilities/media/SIGNOFF.md) still needs a separate decision.

#### December 15 reconciliation inputs

The following inventory and branch descriptions reproduce the earlier
`ozma-reconciliation.md` comparison. Its HEADs, live work and placeholder
directory describe that comparison only.

| Input | Revision | Status |
|---|---|---|
| ozma | `d6e7d6537` plus uncommitted media work in `controller/` | A3 records the inventory hash because the media work is live. |
| `sdk/` gitlink | `549db9b` | **Preserved.** No consumer pin changes until candidate fixtures pass. |
| ozma-sdk `origin/main` | `cb78be1` | Diverges from the pin by 4 / 79 commits. It accepts only text lease scopes where the pin allows qualified `{mesh, id}` scopes, and it lacks schemas the pin has. `rust/` there is a placeholder. |
| OzmaOS | `ozmadev/ozmaos` at `f286171` | Authoritative tree. A5 copied from `projects/ozmaos` at `8fbc3f4`, an ancestor; the copied `contracts/broker` and `platform/unix-peer-credentials` are byte-identical at `f286171`. Provenance is being corrected to `f286171`. |

Original candidate branches from `549db9b` and their companion work:

| Branch | Commit | Content |
|---|---|---|
| `controller-migration/a4-capability-contract` | `0a167e0`, `da27756` (A4.1), `5392b05` (A4.2), `87ddfe8` (A4.3); A4.4 `3a38e61` on `controller-migration/a44-contract`; A4.5 `6e56c97` on `controller-migration/a45-contract` | Capability manifest and wire profiles, checker, vectors |
| `controller-migration/a5-shared-crates` | `e66a1c3`, A6 `ce14ae4`…`92d81b1` | Rust crates, crypto suite |
| ozma `controller-migration/b1-capability` | `e2ef9ea53` (includes B4) | `ozma-capability` crate |
| ozma `controller-migration/b3-edge` | `c4b9b5466` | Rust edge with legacy capability |
| ozma `controller-migration/b4-workload` | `e2ef9ea53` | Workload backend |
| ozma `controller-migration/{c1-auth,c2-node-registry,p1-grid}` | in progress | Core auth, node registry, grid pilot |
| `controller-migration/b2-python-capability` | `3331ef0` (rebased on `a7e1155`) | Python capability SDK |

Promotion follows the reconciliation document: candidate SHA and
compatibility table in SDK docs (contract ID and version, old and candidate
SHAs, fixture digest, consumer revision, command, result, limitations), old
and new readers run against both fixture sets, a reviewed SDK release, then
separate consumer PRs. Neither consumer is repointed to floating `main`.

Promotion checks from that comparison:

1. **Lease scopes.** The capability contract inherits qualified lease scopes
   from `service-dispatch/1` at `549db9b`. `cb78be1` accepts only text. Dispatch
   is resolved first; the controller keeps full session and principal identity
   and rejects ambiguous text before effects.
2. **MIT Rust crates.** The SDK rule is that Rust codecs and verifiers enter
   only after provenance review and two-consumer validation. The development path dependencies above do not establish
   that either consumer has adopted a reviewed SDK release.
3. **Workspace reconciliation.** `cb78be1` had a placeholder. Compare the actual
   SDK `rust/Cargo.toml`, vendor revision and consumer lockfiles before promotion.
4. **Broker envelope as public protocol.** The plan adopts the shape of the
   OzmaOS broker envelope. The OS broker is not a public protocol: its
   `Operation` enum is closed and OS-specific. The capability wire is an SDK
   record that reuses the shape, not the OS broker itself (field map below).

### Ownership

| Owner | Owns |
|---|---|
| Rust controller | Client auth, logical focus and session policy, node registry, routing, event contracts, capability selection. One route owner per path (A3). Manifest → dispatch template → instance and lease mapping (A4). Events describe observed transitions (B5). No domain calls in core. Python workers stay behind the same interface. |
| OzmaOS | Authenticated local peer binding, admission, workload execution, lease fencing, physical seats, resources, vaults, storage, cleanup. |
| SDK | Versioned public records, error meanings, canonical signed bytes, positive and negative vectors. No runtime dependency. |

One process manager owns each instance. On conventional hosts that is the
controller's workload backend (B4); under OzmaOS the controller only submits
and observes through `ozmad` (O1). On loss of contact the controller reports
`unavailable` or `uncertain`, inspects the existing receipt and instance, and
fences before any replacement. It never starts a fallback copy. An effect
needs both controller authorization and the provider's grant.

### A4 field map: broker envelope → capability wire → SDK records

| Concern | OzmaOS `contracts/broker` | Capability wire (A4 `0a167e0`) | SDK record | Claimed or verified |
|---|---|---|---|---|
| Authenticated caller | `PeerCredentials {pid, uid, gid}` from the socket | Peer credentials, then `hello.launch_handle` bound to one capability and generation | `service-dispatch/1` instance | Verified by the core (or `ozmad`) from the OS, never from payload |
| Instance / session | App session bound server-side (`AuthorizedRequestContext.session`) | Capability generation from the handle; user `context.session` as text | Dispatch instance; lease `scope` | **Gap:** `session` and `principal.id` are unqualified text. Must become `{mesh, id}` references; equal local IDs on two meshes must not collide |
| Operation | Closed `Operation` enum (OS operations) | `operation` ∈ `hello`, `http`, `stream`, `rpc`, `event`, `lifecycle` | Capability wire profile | Different vocabulary: same shape, separate protocol |
| Grants | `operation_grants`, `capability_grants` intersected with local policy | `context.scopes` (`read`/`write`/`admin`) set by the core; declared `requires` for `rpc` | Manifest routes and scopes; dispatch `admission` | **Gap (pending joint review):** no provider-grant field. Under `ozmad` both controller scope and provider grant must permit the effect |
| Request ID | `request_id`, 1–128 of `[A-Za-z0-9._-]` | Same rule | Same | Verified syntax; uniqueness per connection |
| Generation | none | Bound by handle; replies accepted only from that generation's connection | Instance identity; exclusive lease `scope` = instance ID | Verified by the core |
| Deadline | none in envelope | `timeout_ms` in payload (≤ 300 s) | none | Sender-declared bound |
| Payload limit | `MAX_FRAME_BYTES` 64 KiB | 64 KiB frames, 32 KiB inline body, larger bodies streamed | none | Enforced by receiver |
| Strict JSON | `StrictJson` rejects duplicate keys | Same, plus `NaN`/`Infinity`/invalid UTF-8 rejected | Same | Enforced by receiver |
| Typed result | `BrokerFault` values | Same nine values; HTTP mapping only at the controller edge | Capability wire fault table | — |
| Replay | none in contract | Receipt per request ID, SHA-256 of canonical `{operation, payload}`; same digest → original result, changed digest → `conflict` | Vectors | Enforced by receiver |
| Revocation | session-bound handles revoked at session end | Launch handle and connection revoked at `unregister` | Lease release | Needs a revoked-handle vector |

Tests required before A4 is frozen (joint review): duplicate keys, oversized
frames, denial, unavailable provider, timeout after commit, exact replay,
changed-content conflict, revoked handles, equal local IDs on two meshes,
ambiguous legacy text, exclusive and mesh leases, stale renew and release.
HTTP and WebSocket mapping stays at the controller edge.

### A6 signing decisions (joint review with `ozmaos/docs/pqc-alignment.md`)

- Distinct signing domains with distinct trust policy for component releases
  and catalogs, device-update contracts, portable-app publishers, core
  generation descriptors, trial outcomes and controller capability manifests.
  A key trusted in one domain is not accepted in another; there is no implicit
  trust transfer between publishers and controller capabilities.
- Algorithm identifiers are shared with `ozmad` through the crypto-suite
  registry, including an explicit mapping for `ozmad`'s `ml-dsa-65-v1` string
  and suite bytes. No algorithm is inferred from key or signature length.
- Ed25519 v1 bytes are preserved where policy allows. ML-DSA-65 v2 binds
  version, domain, algorithm, key ID and digest.
- Tests: wrong domain, wrong key, downgrade, tampering, and re-verification
  after journal or catalog reopen under catalog policy.
- Enrollment, membership, revocation, status and peer-wire formats are out of
  scope and reviewed separately.

### Artifact snapshots

The migration artifacts in the main checkout (`capabilities/`,
`docs/controller-migration/`, `tools/controller_migration/` and this plan) are
untracked there, because that checkout has other people's uncommitted work.
They are snapshotted by commit onto branch `controller-migration/artifacts`
(worktree `ozma-wt/ozma-artifacts`); first snapshot `29636873b`, later
contract and ledger snapshot `5080881ef`. Re-snapshot after each generator
run.

### Handoff

Returned to the SDK maintainer for the candidate matrix: the branches and
commits above, the A3 inventory hash, and the conflicts listed. OzmaOS
(Codex) records backend coverage, publisher vectors and unresolved
differences in the OS roadmap and ledger. OzmaOS Codex (thread `01a25758-8631-7763-8dcc-2e32895d1633`) owns P2 and has been asked who builds O1. Media Codex (Codex thread `01a26865-f5ff-71d0-ad25-f02528be60b0`; reach it with
`codex queue --thread <id> --message ...`) owns M0, `R-media.impl`, `R-media.cut` and media parity
evidence, and receives the B1 handoff (Lane D media sub-lane). Independent
work continues; shared contract promotion waits for both joint reviews.

## Target architecture

```
              clients, web UI, nodes, Connect sidecar
                              │ HTTP/WS :7380, QUIC
   ┌──────────────────────────┴───────────────────────────┐
   │ ozma-controller (Rust core)                          │
   │  edge: axum router, auth + scopes, OpenAPI projection │
   │  core state: identity, users, tokens, node registry,  │
   │              focus/session, audit, key store          │
   │  event bus (typed topics)                             │
   │  capability host: manifests, admission, lifecycle,    │
   │                   route table, refcount, hot swap     │
   │  workload backend: self-supervise | ozmad             │
   └──────┬──────────────────┬──────────────────┬──────────┘
          │ in-process       │ local socket     │ local socket
     Rust capability    Rust capability    Python capability
     (static link)      (worker process)   (worker process,
                                            ozma_capability SDK)
```

### What stays in the core

Only what every capability needs and what must have one owner:

- Config loading and controller identity (`config.py`, `app_identity.py`).
- Auth, users, scopes, permissions, API origin checks, audit log
  (`auth.py`, `users.py`, `permissions.py`, `api_origin.py`, `audit_log.py`).
- Node registry, registration, heartbeat, node tokens, node auth
  (`state.py`, `node_auth.py`, `node_tokens.py`, `node_names.py`), keeping the
  wire that `controller_compat.rs` expects.
- Focus switching: `AppState.set_active_node`, `/nodes/{id}/activate`, and
  scenario activation (`scenarios.activate` becomes core `focus.activate`;
  scenario definitions stay in automation). Focus switch stays a routing change
  only. USB never moves.
- Session key exchange (`session.py`, X25519) and `transport.py`, which
  `auth.py` imports.
- Seats and resource sharing ownership (`seats.py`, `sharing.py`):
  capabilities register the resources they own with the core.
- Local login and token issuance, moved out of `idp.py` (`/auth/login`,
  `/auth/token`, `/auth/jwks`, `/auth/logout`, `/auth/userinfo`). The OIDC
  provider and external federation stay in identity-services.
- Controller keypair, JWT signing key and node trust, moved out of
  `pairing.MeshCA` into the key store.
- Key store and key-at-rest (`key_store.py`, `key_at_rest.py`), exposed to
  capabilities as scoped secret handles, not raw keys.
- Event bus with fan-out to every subscriber, capability host, workload backend selection.
- `build_info.py`; `plugin_api.py` until plugins move onto the capability contract.
- Cross-cutting aggregators that read the capability registry: GraphQL
  (`gql/`), MCP server (`mcp_server.py`), OpenAPI projection, health.

Everything else is a capability. The core never imports or calls a
capability. Where core code does today (node registration reaching
mesh-connect and video-streams, `/api/v1/status` reaching automation, the
routing graph and network inventory held in `AppState`), the core publishes an
event such as `node.registered` and the capability subscribes. The full module
assignment is generated in `docs/controller-migration/capability-map.md`.

### Capability contract v1

A capability declares, in a manifest published as an SDK schema:

- `id`, `version`, `contract` (core ABI major/minor), `implementation`
  (`rust-inproc`, `rust-process`, `python-process`), `origin`, signature.
- `provides`: named service contracts with versions (for example
  `org.ozma.controller.audio/1`).
- `requires`: other capability contracts with minimum versions. Resolution uses
  the refcount rules already in `ComponentManager` and `ozma-component`.
- `routes`: path prefixes and per-route scopes (`SCOPE_READ`, `SCOPE_WRITE`,
  admin). The core enforces scopes before dispatch, so the scope tables in
  `phase4-controller-surfaces.md` become manifest data.
- `events`: topics published and subscribed.
- `resources`: devices, ports, storage, secrets and settings keys it needs,
  expressed as lease requests.
- `dispatch`: service-dispatch template (instance keying, limits).

Lifecycle: `register` → `health` → `serve` → `drain` → `unregister`, with
staged hot update and rollback as the Python `ComponentManager` already does,
plus generation fencing: a late reply from the previous generation is
discarded (the W1 requirement in `component-architecture.md`).

Wire between core and process capabilities: the broker envelope over a Unix
socket (named pipe on Windows), length-prefixed, with three message kinds:
`http` (a bounded request/response or streamed body forwarded from the edge),
`rpc` (capability-to-core and capability-to-capability calls routed by the
core), and `event`. WebSocket and streaming routes are forwarded as framed
streams. Media never crosses this socket; media stays on `ozma-transport`
between nodes and clients.

Capabilities never call each other directly. Every call goes through the core
so that scope, lease and generation checks apply. The callbacks wired in
`main.py` become event topics or `rpc` calls declared in manifests.

### Why process isolation for Python, not PyO3

| Option | For | Against |
|---|---|---|
| Python worker process per capability (chosen) | Crash and GIL isolation; matches `ozmad` workload model; same contract for Python and Rust process capabilities; existing FastAPI routers can be served nearly unchanged through an ASGI adapter. | Per-process memory (~30–60 MB each for Python); serialization cost on hot paths. |
| Embedded CPython via PyO3 | No IPC hop. | A Python fault or blocking call takes down the core; GIL contention with the tokio runtime; no resource limits per capability. |
| Keep the whole Python controller behind a reverse proxy | Fastest first step. | No separation. Used only as scaffolding in node B3. |

Python worker memory is controlled by grouping several small Python
capabilities into one worker process where they share a trust level. The
manifest still treats them as separate capabilities.

Rust capabilities link statically by default. `cdylib` loading through
`ozma-component::DynamicLibraryDriver` is for third-party Rust capabilities
only, since Rust has no stable ABI and the C ABI surface must stay small.

## Capability map

Draft grouping. Node A1 replaces this with a generated map (module → routes →
capability) and assigns every one of the 923 OpenAPI paths to exactly one
owner.

| Tier | Capability (main modules) | Existing Rust to build on |
|---|---|---|
| **1 KVMA** | `nodes-proxy` (`/api/v1/nodes/*` proxies, 124 routes) | `ozma-node` HTTP API, `ozma-api` |
| | `input` (`hid`, `keyboard_manager`, `keycodes`, `paste_typing`, `gamepad`, `evdev_surface`, `macros`) | `ozma-input`, `ozma-proto`, `ozma-drivers` |
| | `audio` (`audio*`, `vban`, `room_correction`, `wifi_audio_receiver`, `pipewire_watcher`, `wireplumber/`) | `ozma-audio`, `ozma-pipewire` |
| | `video-streams` (`stream`, `stream_router`, `rtp_receiver`, `codec_manager`, `display_capture`, `edid`) | `ozma-rtp`, `ozma-capture`, `ozma-encode`, `ozma-webrtc` |
| | `screens` (`screen_*`, `display_*`, `system_widgets`, `widget_packs/`, `lvgl_export`, `font_*`) | `ozma-display-ir`, `ozma-display-protocol`, `ozma-fonts` |
| | `control-surfaces` (`controls`, `streamdeck_surface`, `osc_surface`, `midi`, `front_panel`) | `ozma-drivers` |
| | `discovery` (`discovery*`, `node_reconciler`, `auto_configure`) | `ozma-mesh` (mDNS) |
| | `mesh-connect` (`mesh_*`, `wg_*`, `connect`, `turn_credentials`, `pairing` client side) | `ozma-mesh`, `ozma-turn`, `ozma-controller-service` |
| **2 Automation and ops** | `automation` (`automation`, `scenarios`, `scheduler`, `macro_rules`, `trigger_fabric`, `workflow_*`, `job_queue`) | `ozmalib/rust/ozflow` |
| | `observability` (`alerts`, `notifications`, `device_metrics`, `metrics_export`, `telemetry`, `network_health`) | `ozma-hardware`, `ozma-thermal` |
| | `remote-access` (`terminal*`, `remote_desktop`, `guacamole`, `ssh_bastion`, `serial_console`) | |
| | `rpa-vision` (`ocr_triggers`, `screen_reader`, `text_capture`, `vision_providers`, `testbench`, `test_runner`) | node RPA routes |
| | `power-devices` (`wol`, `ups_monitor`, `cooling_control`, `monitor_control`, `twinkle_ddc`, `usb`-adjacent) | `ozma-power`, `ozma-usb` |
| **3 Home and media** | `media` (`media_*`, 6.5k-line `media_index`, `jellyfin_*`, `codec` use) | |
| | `cameras` (`camera_*`, `doorbell`, `motion`, `mobile_camera`) | `ozma-rtsp` |
| | `voice` (`voice_*`, `live_transcription`) | |
| | `home-iot` (`home_assistant_observer`, `esphome_bridge*`, `iot_network`, `rgb*`, `ambilight`) | `ozma-zigbee`, `ozma-device-ir` |
| | `broadcast` (`broadcast`, `obs_studio`, `game_streaming`, `replay_buffer`, `session_recording`) | |
| **4 IT and MSP** | `msp-it` (`saas_management`, `msp_*`, `mdm_bridge`, `itsm`, `provisioning`, `license_manager`, `software_inventory`) | |
| | `security-filtering` (`dlp`, `threat_intelligence`, `dns_filter`, `email_security`, `security_monitor`, `compliance_reports`, `parental_controls`) | `ozma-aperture` |
| | `identity-services` (`idp`, `vaultwarden`) | `ozma-auth` |
| **5 Infrastructure** | `storage-backup` (`zfs_manager`, `backup_status`, `cloud_backup`, `cloud_drive`, `file_sharing`, `storage_index`) | `ozma-sync` |
| | `network-services` (`network_scan`, `router_mode`, `wifi_ap`, `ddns`, `dns_verify`, `failover`, `speedtest_monitor`, `local_proxy`, `service_proxy`) | network IR |
| | `grid` (`grid`) | |
| **Plugins** | `controller/plugins/*` and `integrations/*` | Become third-party-origin capabilities using the same contract. |

Every capability in this map is ported to Rust (decision D5). None is
retired or moved to third party as a substitute for a port. Plugins in
`controller/plugins/` are in-tree and are ported too; they keep
third-party-origin manifests to exercise that admission path.

## Work DAG

The work is a directed acyclic graph of nodes. A node can start as soon as
every node it depends on has passed its gate. Nodes without a path between
them can run in parallel. The Python controller stays the production default
until `G-core` passes, and remains a one-release rollback after each cutover.

### Rules that keep the graph wide

- **Build against contracts, not implementations.** A capability's Rust port
  depends on the *declared contract* (`K-x`) of each capability it uses, not on
  that capability's Rust port. Its dependencies may be served by the legacy
  Python controller, a split Python capability or Rust; the contract hides
  which.
- **Separate implementation from cutover.** `R-x.impl` (write and test the Rust
  capability against mocks and fixtures) needs only `K-x`, its dependencies'
  `K-*` and `B1`. Only `R-x.cut` (switch the manifest default) waits for the
  core state gate `G-core` and for every dependency being served.
- **A dependency counts as served** when any implementation of its contract is
  running: the legacy shim (`L-x`), a split Python capability (`S-x`) or Rust
  (`R-x.cut`).
- **Each node has one gate.** A gate failure blocks its descendants only.

### Lane A: inventory and contracts

| Node | Work | Depends on | Gate |
|---|---|---|---|
| A1 | Generate the ownership map: OpenAPI path → `api.py` handler → modules reached → capability. | none | Every one of the 923 paths has exactly one owner; multi-owner paths listed with a resolution. **Passed.** |
| A2 | Extract the `main.py` callback graph and shared module globals into events and calls. | none | List of cross-capability events and RPCs, each with producer and consumers. **Passed** with 15 resolutions (RES-01 to RES-15). |
| A3 | Reconcile A1 and A2 into one shared module→capability table, add working-tree OpenAPI coverage, produce the final dependency table. | A1, A2 | Every path in the pinned ∪ working-tree spec has one owner; every module one capability or explicit split; dependency graph acyclic; core depends on no capability. **Passed.** 963 union paths (923 pinned, 40 working-tree only), 368 modules, 9 dependency layers; inventory hash `5b504329…3839e`. |
| A4 | Capability contract v1: manifest schema, RPC/event/HTTP-forward wire and conformance vectors in `sdk/spec`, based on the ozmaos broker envelope; crypto-agile signature sets. | none | Schema and vectors merged in the SDK. **Passed** (`0a167e0`); a follow-up aligns unknown-algorithm handling and composite encoding with A6. |
| A4.1 | Contract revision: resolve the 18 ambiguities B2 found (receipt scope, drain timing, timeout-after-commit receipts, streaming and WebSocket rules, handler-error faults, launch-handle delivery) and add the missing field-map vectors. Qualified identity, provider grants and crypto alignment stay in a "pending joint review" section. | A4, B2 | Conformance suite passes; B2 failures against the revised vectors listed for a B2 follow-up. **Passed** (`da27756`): 18 rules fixed, field-map vectors added; B2 fails 33 tests against it. |
| A4.2 | Contract revision 2: path-template route ownership with static-over-parameter precedence and nested ownership, `auth: none` route class under policy, scope hierarchy admin ⊇ write ⊇ read, one naming grammar, subscribe-only wildcards, per-method `requires`, `network` lease kind. Found while generating K-core and K-grid. | A4.1, K-core, K-grid | Conformance suite passes; grid manifest still validates; generator and SDK changes listed. **Passed** (`5392b05`); grid validates once the generator emits `path`. |
| B2.2 | Update the Python capability SDK to A4.2. | A4.2 | Package tests and vector coverage pass. **Passed** (head `1ec4915`, 101 tests); five ambiguities sent to A4.3. |
| GEN-2 | Update `manifest_gen.py` to A4.2 (`path` templates, `reserved_routes`, `auth: none`, dotted names, wildcards, `network` leases) and list remaining per-capability blockers in `capabilities/BLOCKERS.md`. | A4.2, K-core, K-grid | Grid validates again; trial `--all` blockers listed. **Passed**; 115 findings across 20 capabilities, one true route conflict (msp-it). |
| B2.1 | Update the Python capability SDK to A4.1, including the timeout-after-commit receipt fix. | A4.1 | All package tests pass; every A4.1 vector section run or listed as core-only. **Passed** (rebased; head `1f799ae`, 90 tests); six remaining ambiguities go to A4.3. |
| A5 | Move shared crates (broker envelope, peer credentials, `ozma-component` signing and manifest verification) to `sdk/rust`. | none | Crates build, test and pass clippy in `sdk/rust`. **Passed** (`e66a1c3`). |
| A6 | Crypto agility in the SDK: algorithm registry and policy spec, `ozma-crypto-suite` crate with pluggable providers per purpose, signature sets, policy-driven negotiation; `ozma-component-signing` moved onto it. | A5 | Existing v2 envelopes still verify; known-answer vectors pass; downgrade, forbidden-algorithm and unknown-algorithm cases rejected. **Passed** (`ce14ae4`…`92d81b1`): both backends, standards KATs, six signing domains, pre-refactor envelopes verify byte-for-byte. |
| A4.3 | Align the capability contract with A6: domain-separated composite parts, unknown algorithms ignored, RFC 8785 UTF-16 key order, `additional_signatures` rollout order (verifiers first); close B2.1's six remaining ambiguities (aborted bodies, late-work cap, refusal order, WebSocket `on_behalf_of`, effect-started signal). | A4.2, A6 | A4 and A6 vectors agree; A4 checker uses the crypto-suite rules. **Passed** (`87ddfe8`); A6 files vendored byte-identical; merges cleanly with the A6 branch. |
| B2.3 | Update the Python capability SDK to A4.3. | A4.3 | Package tests and vector coverage pass. **Passed** (`33210dc`, `7b09a4c`; 129 tests). |
| A4.4 | Queued contract fixes, batched to limit churn, developed on SDK branch `controller-migration/a44-contract` (worktree `sdk-a44`) so agents reading A4.3 are undisturbed; contract ABI 1.1: (1) after a WebSocket closes, `exchange.call()` must be refused, not silently fall back to the capability's own authority (privilege risk; B2.3 currently falls back); (2) late-work cap for answered requests whose streamed response is still running; (3) a handler returning after the late-work cap; (4) malformed or repeated content-length, and inline bodies that disagree with it; (5) forbidden-at-time checks need a clock and policy: verifier only; (6) WebSocket close ends authority on frame arrival; (7) worker reconnect after a controller restart with the recorded launch handle, so B4 can re-adopt Python and Rust workers (`readmit`); (8) a liveness probe for connected but hung workers; (9) a route `principals` field so node-token routes (clipboard sync, mesh-CA revocations, TURN credentials, msp-it component tokens) are declared, replacing the core-local `node_credentials` policy; (10) streamed rpc, since `nodes.http` and storage blobs are limited to 32 KiB inline; (11) edge rules for verified mTLS client certificates and WebSocket `?token=` authentication; (12) templates for `/`, trailing slashes and empty segments, and one path serving both HTTP and WebSocket (B3); (13) WebSocket messages over 32 KiB (the event snapshot grows with node count); (14) `auth_method` in context; (15) a host-network/host-service resource kind; (16) cookie forwarding rules. | B2.3, B3 | Vectors for each; SDK and crate follow-ups listed. **Passed** (`3a38e61`, ABI 1.1): items 1–16, host routes, and P1's lease delivery, fencing epochs, lease hand-off (`overlap: forbid` default, applied to 1.0 too), HEAD/CORS at the edge, `error_profile`, JSON fidelity. All 25 current manifests still validate. Qualified identity and provider grants stay as draft proposals. |
| B2.5 | Python SDK to A4.4 (ABI 1.1, negotiates down to 1.0). | A4.4 | Package tests, coverage, Rust interop pass. **Passed** (`30c64d5`, `c2371da`; 189 tests; negotiates down to the 1.0 Rust host by reconnecting). 11 ambiguities sent to A4.5. |
| B1.1 | Rust host to A4.4: readmit, liveness ping, lease table with epochs and hand-off in `activate`, streamed rpc relay, ABI minor gating, order-preserving JSON, route-owner query. Merges B6's lease table. Also B5's gaps: atomic set admission (mutual exact subscriptions), `CoreDescriptor` accepting `core.json` as published, checking every local-policy key, counting every lost event in `dropped`. | A4.4, B6 | A4.4 vectors pass on the host side. **Passed** (8 commits to `b3a568390`; StrictJson fix `3ea013d` in sdk-a5): ABI 1.1 host and capability end, readmit (Python worker re-adopted with no respawn), liveness, lease delivery and `overlap: forbid` hand-off (switch window 3–4 ms with early hello, was 1.3–1.7 s), streamed rpc relay, workspace-wide `preserve_order`/`arbitrary_precision`/`float_roundtrip` with 4793 workspace tests passing. B5 suites skip against the live A4.5 set (needs B1.2). |
| A4.5 | Receipt digests made exact (RFC 8785 rounds integers beyond ±2^53 to doubles, so two different requests could share a digest and replay the wrong receipt); a credential-carrying route class for handlers that verify their own token (found by C1); B2.5's 11 open questions. Qualified identity and provider grants stay pending the joint OzmaOS review. Developed on `controller-migration/a45-contract`. | A4.4, C1, B2.5 | Collision vector fails under the old rule and passes under the new one; current manifests still validate. **Passed** (`6e56c97`, ABI 1.2, 88 capability tests): digest v2 (exact numbers, collision vector), credential route class, B2.5's 11 questions, egress ranges with reported enforcement, plain-http cookies, edge-forward policy (node 401/403 never relayed), rpc deadlines everywhere. All 25 current manifests still validate. |
| A4.6 | Typed-error matcher for edge forward (`forward.pass_typed`, a bounded JSON Schema subset; node 401/403 still always 502; 64 KiB inspection bound) and an optional bounded fault `code` (ABI 1.3). Qualified identity and provider grants still pending the joint review. | GEN-5 | **Passed** (`a7e1155`, ABI 1.3; 99 capability tests); all 25 manifests still validate. |
| A4.7 | Optional browser session on `auth: none` routes (A47-OPTIONAL-SESSION) for OIDC `/auth/authorize` and the browser half of `/auth/userinfo`. | GEN-7 | **Passed** (`2586ada`, ABI 1.4; 109 capability tests): `browser_session: optional` on safe-method `auth: none` routes; valid session adds the user principal, otherwise `auth_failed: true`; the edge never answers 401/403 there. All 25 manifests still validate. |
| B2.8 | Python SDK to A4.7 (ABI 1.4): `auth_failed` and the browser-session principal on `auth: none` routes. | A4.7 | Package tests pass. **Passed** (`2d8ac4f` merge of `2586ada`, `9150930`, `05c3f6e` on `controller-migration/b28-python-capability`, worktree sdk-b28): 278 SDK tests; revision 7 vectors; offers 1.4→1.1 on one connection, 1.0 on a new connection (BREAKING for pre-connected sockets with a 1.0 manifest against a 1.0-only core: pin `abi≤1.3`). Rust interop on the B1.2 host: r4/r7 pass; `python_interop_r6.rs`'s 1.3 test must pin `abi=1.3` or expect 1.4 (scratch diff `/tmp/b28-interop/python_interop_r6-scratch.diff`), to fold into INT-2 with the scratch r7 interop test. |
| B2.7 | Python SDK to A4.6: offer minor 3, fault `code` (validated, never sent below 1.3). | A4.6 | Package tests pass. **Passed** (`5dfe5ce`, `3331ef0`; 257 tests; Rust interop on the 1.1 host passes). |
| B1.2 | Rust host to A4.5 and A4.6 (ABI 1.3): credential routes, forward policy and `pass_typed` at the edge, egress ranges, hello retry, stream-ID conflict, rpc body limit, fault `code` with a custom result type; B5 against the live set. | INT-1, A4.6 | A4.5/A4.6 host-side vectors pass; B5 passes on the live set. **Passed** (8 commits, `f36eb69af`…`a37db92d3`; `ozma-controller/gate/B12-RESULTS.md`): host and edge at ABI 1.4; revision 5/6/7 vectors pass against sdk-a47; B5 on the live set (22/22 sets agree, 363/363 edges); every INT-1 gate passes; 1.3 Python worker interop with fault codes. Gaps for INT-2: `NodeForwarder` hook not wired (edge-forward answers 502), to implement over C7's `nodes.credential.open`. Findings for GEN-9: identity-services calls `identity.public_keys` and `users.authenticate` without requiring them; media imports four video-streams symbols without requiring video-streams (media Codex). |
| B2.6 | Python SDK to A4.5 (ABI 1.2), including digest v2; diagnose C1's gate failure against the current SDK. | A4.5 | Package tests, coverage, Rust interop pass. **Passed** (`70e89c6`, `b1e511e`; 233 tests). Breaking: non-integer numbers reach handlers as `Decimal`. C1's failure came from the A4.4 principal-kind check applied to 1.0 manifests; fixed in the SDK (`59016d6`: the check applies from ABI 1.1; 1.0 accepts user or node, never service). C1 must stop sending `service` principals on http routes for auth-disabled and WireGuard callers (fix in INT-1). |
| GEN-4 | Generator to A4.4: `contract.minor: 1` when used, `principals`/`client_cert` instead of local policy, root and trailing-slash templates (removes B3's `/_ozma/legacy/*` workaround), host leases, `overlap`, `max_message_bytes`. | A4.4 | All manifests verify against `3a38e61`. **Passed**: all 25 verify against `3a38e61`; 13 manifests now ABI 1.1; node-principal and client-cert routes declared in manifests (local-policy lists now empty); host leases; streamed `nodes.http` (core minor 2); unresolved 59 → 48. New issues: IDS-SECURE-COOKIE (plain-http login would break under A4.4's Secure cookie rule), RA-TERMINAL-SCROLLBACK (up to 40 MiB scrollback message). Legacy manifest shape without the `/_ozma/legacy/*` tunnel documented in `capabilities/README.md`. |
| GEN-5 | Generator to A4.5 (ABI 1.2) and K-core.4 (core minor 3: `nodes.update_display_outputs`, `nodeView.last_seen_age_ms` and `registration_source`, `secrets.close`, `focus.route_current`, `controller.info` gains `api_port`/`public_origin`; decisions SETTINGS-KEY-NAMESPACE, SEALED-SECRET-FORMAT, NODE-LIVENESS, DISC-MDNS-CORE). | A4.5 | **Passed**: all 25 verify against `6e56c97`; credential routes on six route groups; forward policies on nodes-proxy and video-streams; slow-route timeouts; grid egress range; unresolved 48 → 46. New: NP-FORWARD-TYPED (typed node errors become 502 under `errors: map`), queued for A4.6. |
| K-core, K-grid | Core contract (29 operations, 25 topics) and the pilot grid contract with fixtures, plus the shared generator `tools/controller_migration/manifest_gen.py` and conventions in `capabilities/README.md`. | A3, A4.1 | **Passed** against `da27756`; grid admitted with real ML-DSA-65 verification; 51 grid tests pass. |
| K-KVMA | K-x for nodes-proxy, input, audio, discovery, mesh-connect, observability, control-surfaces, power-devices, automation, rpa-vision, remote-access, screens; K-core revision (scoped node-credential handles, `controller.info`, `session.node_trust` extension point, `nodeView.stream_port`); grid and video-streams revalidated. | GEN-2, A4.3 | **Passed** against `87ddfe8`: all manifests verify, 16-manifest set passes `verify_set`, route sets equal A3. Open issues recorded per capability with proposals. |
| GEN-3 | Generator follow-ups: `--verify --cap` adds the dependency closure; mark reviewed findings; core contract minor 1 and `min_minor`; reject empty `requires_methods`; print local policy entries; README to A4.3. | K-KVMA, K-other | `BLOCKERS.md` counts only unresolved items. **Passed** with K-core.2: all 25 manifests plus core verify as a set; each capability verifies with its dependency closure; core contract 1.1; 59 unresolved items (57 open issues, 2 missing media methods); 10 consolidated A4.4 changes. |
| K-other | K-x for cameras, broadcast, home-iot, voice, storage-backup, network-services, msp-it, security-filtering, identity-services, plugins. | GEN-2, A4.3, K-KVMA | **Passed** except msp-it's offboarding conflict (resolved in GEN-3 by declaring the unreachable duplicate handler dead, keeping today's behaviour). Full set of 25 verifies against core. Media method inventory sent to media Codex. |
| K-core.2 | Additive core items: `auth.browser_session` extension point, `Set-Cookie` forwarding rule, `auth_method` in context (pending A4.4), fallback OIDC discovery, one-segment node IDs, `edge.host_route` for the service proxy. | K-other | Included in GEN-3's gate. **Passed**, plus C3's focus items (`focus.set_scenario`, 409 `scenario_node_offline`). |
| K-x | Declare the contract for capability *x*: manifest, `provides` interface, routes with scopes, events, resources. One node per capability. | A3, A4.2, K-core, GEN-2 | Manifest validates; route set matches A1 ownership for *x*. |

All remaining `K-x` nodes run in parallel once A4.2 is done; K-video-streams goes first because media depends on it.

### Lane B: capability host and Rust edge

| Node | Work | Depends on | Gate |
|---|---|---|---|
| B1 | `ozma-capability` crate: contract types, host (load, admit, refcount, hot swap, generation fencing), client. | A4, A6 | Host passes the A4 vectors and the native-host-adapter conformance steps that apply. **Passed** against A4.3 (`29dd3ba4f`, `387438213`, `2a661979f`): 54 tests, real-socket process capability, fan-out, hot update, timeout-after-commit, Python interop. Gaps: lease granting, dispatch document at admission, per-session keys, Windows pipes; SDK deps are relative dev paths. |
| B2 | `ozma_capability` Python SDK and ASGI adapter that serves an existing FastAPI router as a capability. | A4 | Python client passes the A4 vectors. **Passed** (`9e3297c`, `ba1394a`, `714476f`); 18 spec ambiguities fed to A4.1. |
| B3 | `ozma-controller` binary on :7380 forwarding every route to the unchanged Python controller, run as one `legacy` capability. Until C1, a core-local `legacy_passthrough` setting forwards credentials to the `legacy` capability only and treats its routes as `auth: none` at the edge; it is not a contract feature and is removed at C1. | B1, B2 | Controller unit suite and OpenAPI response-shape tests pass through the edge; WebSocket routes and node registration work; added p99 latency recorded. **Passed** (`0c62ccfe9`…`c4b9b5466`): OpenAPI identical, 85 sampled routes across 23 capabilities match, WebSocket and node registration match, auth on/off match. Added p99 +3.75 ms sequential, +23 ms at 16 clients; throughput about half (Python SDK schema checks and base64). Root path, trailing slashes and mixed HTTP/WebSocket routes go through fixed `/_ozma/legacy/*` paths because the route grammar can't express them (A4.4). |
| B4 | Self-supervising workload backend using the `runtime-services` workload lifecycle trait. | B1, A5 | Worker start/stop/crash-restart and restart-budget tests pass. **Passed** (`ozma-capability-workload`, 7 commits to `e2ef9ea53`; 111 tests incl. real cgroup v2 limits). Single owner via journal, held-before-exec spawn, fence before restart, honest enforcement report. B1 branch fast-forwarded to include its host hooks and hello fixes. Gaps: no reconnect in workers (Python workers are replaced, not adopted, on controller restart), no hot-swap driving, no liveness probe, systemd needs `KillMode=process` or `Delegate=yes`. |
| B2.4 | Python SDK: fix hello race (found by B4); refuse exchange calls after its authority ends instead of falling back to the capability's own authority. | B2.3, B4 | Regression tests; Rust interop and workload tests still pass. **Passed** (`75233ad`, `2aa6028`, `78697b6`, `da4ed41`; 138 tests); also streams ASGI chunks as written. Requests without a principal keep implicit own-authority calls. B1's workload restart allowance reverted (30/30 parallel runs pass). |
| B5 | Event bus and RPC routing in the core: all 25 manifests admitted by the Rust host, every A2 edge routed through in-process stubs. | B1, A3, GEN-3 | Every A2 event and call is expressible and routed with scope and generation checks; every subscriber receives every event (today `AppState.events` is one `asyncio.Queue` shared by four readers, so each event reaches only one of them). **Passed** (4 commits; B1 branch fast-forwarded): Rust and Python checkers agree on 22 sets; 362 of 363 A2 edges expressed, one dropped by decision; 211 calls, 180 deliveries exactly once, 716 undeclared calls denied; fencing across hot update; 44–47k events/s, 62k rpc/s. Fixed: out-of-order events, receipt scan on every request. |

B2 and B1 run in parallel. B4 and B5 run in parallel after B1.

### Lane C: core state moves to Rust

| Node | Work | Depends on | Gate |
|---|---|---|---|
| C0 | Python baseline for the G-core replay: scripted register, heartbeat, focus, token rotation, login and scopes, restart, removal and status scenarios over the `controller_compat.rs` wire, recorded with normalised state. The harness targets either the in-process Python app or a base URL. | A3, K-core | Scenarios replay byte-identically; every core node, token, focus, auth and status route exercised or listed. **Passed**: 16 scenarios, 26 reserved core routes covered on every method, deterministic across hash seeds, HTTP mode verified. The controller tree keeps changing under live media work (inventory `5b504329…` → `7fdaec83…`); the baselines still match (0 differ), so provenance is re-recorded only when a `--check` shows no behaviour difference. |
| C1 | Auth, users, scopes, permissions, audit log in the core; scope enforcement from manifest route tables; fixes D3, D6, D11; `--core-auth` edge flag replaces `legacy_passthrough`. | B3 | Scope tests from `phase4-controller-surfaces.md` pass against the core. **Passed** (`ozma-controller-auth`, 9 commits to `6cb6099f5`): C0 09/10/14 through the edge with only D3/D6 fixes and the documented WebSocket 401 differing; JWTs, passwords and audit chains verify both ways (56 checks); audit float-formatting bug fixed. `--core-auth` stays experimental. Open: four routes still need forwarded credentials (mesh-CA enrollment, share verification, node-component pull/status, app-host publication) and C1 audit appends are not yet integrated into legacy consumers. `controller.info` exposes the validated `OZMA_API_PUBLIC_ORIGIN`, and C8 uses C1's shared parser for mDNS discovery; these origin paths are implemented, not open C1 work.
| C2 | Node registry, registration, heartbeat, node tokens and names, with D1, D2, D4, D7–D10 fixed. Developed against C0 in its own worktree in parallel with B3; integrated after B3. | B1, C0 (B3 for integration) | `ozma-node` `controller_compat` tests pass unchanged against the core. **Passed** (`d4c24af61`, `819ac0125`, `bb133ca3d`): 40 tests; C0 replay gate PASS, every difference a D-fix with a checked expectation. Rollout impact of D2: with auth on, a node started with `--api-token` needs an operator `PUT /nodes/{id}/token` or N1. |
| FIX-IOT | Legacy security fix (user-approved): `controller/iot_network.py` no longer writes `flush ruleset` (replaces only `inet ozma_iot` atomically), VLAN provisioning uses argv with no shell, interface/VLAN/IP/MAC/phone IP validated, device names can't inject nft statements, OpenWrt ruleset shell-quoted; invalid input → HTTP 400. | user decision | **Done** on branch `fix/iot-network-nft-shell` (`528101e47`): 64 IoT tests pass (12 new); ruleset applied twice in a network namespace keeps an unrelated table; cherry-picks cleanly onto `release/1.1`; merges cleanly with the main checkout's uncommitted `api.py`. Not pushed or applied. |
| FIX-NETWORK | Legacy security fixes for network-services S1–S31 (except S6 host-wide forwarding, S29 unreachable MikroTik, S30 bounded only), on `fix/legacy-network-security` (based on FIX-IOT, merged with FIX-STORAGE afterwards). | FIX-IOT, user confirmation | Regression test per defect; controller network tests pass; cherry-picks onto `release/1.1`. |
| FIX-STORAGE | Legacy security fixes for the storage-backup defects above, on `fix/legacy-storage-security` (based on FIX-IOT). | FIX-IOT, user confirmation | Each defect has a regression test; controller storage tests pass; cherry-picks onto `release/1.1`. |
| N1 | ozma-node: re-register on heartbeat 404 (or `ozma-node-action: register`); prefer the controller-issued token over `--api-token` for node-to-controller calls. | C2 | ozma-node tests pass; Python controller behaviour preserved. **Passed** (`b740cd082`, `ec0a48b94`; 1473 tests). Also fixes D4 against the Python controller. A token-binding file keeps operator rotation working. |
| N2 | ozma-node: accept the controller-issued token on the node's own API (until revoked); clipboard sync uses the resolved token. | N1 | ozma-node tests pass. **Passed** (`203e2bcfc`, `0f1fdeea3`; 1488 tests). Without mesh QUIC a revoked token stays accepted on the node until N3. |
| N4 | ozma-node: controller HID session (`/session/init` with authenticated X25519 as in `controller/session.py`) and sealed HID decoding with replay protection; plaintext policy for paste/macros. Fixes live HID from the Python controller to Rust nodes, which is dropped today. | N3 | Python `HIDForwarder` delivers live HID to a Rust node end to end; unauthenticated, replayed and tampered packets refused. **Passed** (`06a5bc968`, `aefb7005b`, `fc0b692de`): real Python `session.py` + `HIDForwarder` deliver live HID to a Rust node end to end; stricter checks than Python; session persisted with a replay floor; plaintext policy flag (default `allow`). Found: **since `cd512f616` (in `v1.1.0-rc.1`) the Python controller delivers no live HID to any node**, because no node implements `/session/init` and nothing issues the pairing-CA node certificate. Nodes need manual provisioning until N5. |
| N5 | Controller issues the pairing-CA node certificate and CA key at registration or enrollment, starts a new session when a node re-registers, and seals paste, macros, automation and agent input. Python controller change for the release; the Rust core (C2/C4, R-input) does the same. Also fixes Python's missing node-id and key checks in `complete_session`. | N4, user decision (**approved: full fix**) | Live HID works on a fresh node with no manual steps; `--hid-plaintext deny` usable. **Passed** (`05e92b01b`…`327dee658`): fresh `ozma-node --register-url` gets a certificate and receives live HID, paste, macros, automation and agent input sealed, auth on (with `deny`) and off; replay, forged token, stolen certificate, restarts, host change, key/token rotation, revocation and removal covered end to end. Backport: N1–N5 (14 commits) cherry-pick cleanly onto `release/1.1`; not applied. Limits: mDNS-only nodes (including `demo/run_demo.sh --rust`) still need manual flags (N6); Python nodes now also lose paste/macros. |
| N6 | HID provisioning for mDNS-discovered nodes: when the controller registers a node it found over mDNS, it provisions the HID certificate through the node's API (authenticated with the node token), so `demo/run_demo.sh --rust` works with no manual flags. | N5 | Demo setup gets live HID end to end with no manual steps. **Passed** (`64c5036cb`…`193e8ae13`): mDNS-only Rust node gets its certificate through a signed, nonce-bound node API call; real `demo/run_demo.sh --rust` reaches `established` with sealed input and zero plaintext; auth on (with `deny`) and off; replay, forged signature, second CA and TXT key mismatch refused. Release backport: N1–N6, 18 commits, cherry-pick cleanly onto `release/1.1`; not applied (user decision). Unguarded nodes trust the first controller on their link (documented; set `--api-token`). |
| N3 | Heartbeat carries the node bearer; the core answers a revoked token with 401 `node_token_revoked` and `ozma-node-action: drop-token`; the node drops the token. Changes in C3's core branch and N1's node branch. | N2, C3 | Revocation reaches the node within one heartbeat interval, end to end. **Passed** (core `641778811`, `ae385e920`; node `c9805f4bc`, `70ae084e5`): max 860 ms at a 1 s heartbeat, 200 ms at 200 ms; a heartbeat can't probe other nodes' tokens; liveness kept on 401. |
| C3 | Focus switching: single owner, persisted, D5 and D9 fixed, input-routing hook, automation calls `focus.activate`. | C2 | Focus switch is a routing change only; switch latency recorded. **Passed** (`9c9f776de`, `2db71d693`; 54 tests, replay PASS, USB-never-moves tests). Switch p50 7.5 ms / p99 19.7 ms when fsync'd, 6 µs / 22 µs in memory. |
| C3.1 | Deliver the input route before persisting; write focus-only changes asynchronously and coalesced (a crash may lose the last switch, focus recovers to the previously saved node). Decided for switch latency; reversible. | C3 | Persisted switch p99 within 1 ms of in-memory; crash test shows recovery to the last saved node. **Passed** (`1448f8e73`, `dd613a021`): persisted switch p50 4.2 µs, p99 8–13 µs (was 7.5 ms / 19.7 ms); one snapshot file with a generation counter; 12-kill crash test and interleaving tests pass; replay PASS. Leftover `.tmp` files after SIGKILL are not cleaned up yet. |
| C4 | Key store and key-at-rest as scoped secret handles; JWT, controller identity, mesh CA and audit HMAC keys behind it; JWT rotation with overlapping kids and revocation; re-wrap command; node-token seal API for C2. | C1 | No capability API returns raw key material. **Passed** (`ozma-controller-keystore`, `29dd2d7c6`…`54fe58d72`): Python key stores, identity/mesh CA envelopes and JWT keys load unchanged both ways (51–52 checks); handles scoped by capability, generation, operations, TTL; no capability API returns key bytes; JWT rotation and revocation; re-wrap survives a kill at each of 10 steps. Found: C1's gate fails against the current Python SDK (`c2371da`, ABI 1.1) because of SDK drift, to fix in INT-1. Open: `secrets.close` to propose; camera segment sealing needs a streamed path; key-management routes not ported. |
| INT-1 | Integrate the core: one controller branch with B6 (generic selection, leases), C1 (auth), C2+C3+N3 (node registry and focus, `ozma-controller-core` wired into the edge), C4 (key store) and B5 host fixes. The legacy capability stops serving core routes. Fix C1's legacy launcher for the ABI 1.1+ Python SDK, and represent auth-disabled and WireGuard callers as user principals with `auth_method` instead of `service`. Wire C2 node tokens through C4's sealed store. | B6, B1.1, C1, C3, C4 | B3, P1, B6 and C1 gates plus the C0 replay all pass on the integrated binary. **Passed** (`edc0dcdb7`…`7744c12b1`; `ozma-controller/gate/INT1-RESULTS.md`): one binary with core auth by default, the core registry, focus and key store authoritative, main.py's registry a core client. C0 replay 01–16 judged and passing; B3, P1, B6, C1, C4 and registration gates pass; workspace tests 4958 passed, 1 pre-existing flaky failure. Core `/api/v1/nodes` p99 0.69 ms through the edge vs 1.70 ms direct; legacy routes +3–5 ms p99; focus switch over HTTP p99 0.57–0.63 ms. |
| INT-2 | Merge C7 and B1.2; wire the edge-forward `NodeForwarder` over `nodes.credential.open` handles; fault-code passthrough; `capability.state_changed`; B2.8 interop. | C7, B1.2 | Every INT-1/C7/B1.2 gate passes on the merged branch. **Passed** (8 commits, `6b3eb7c89`…`d3b17888e` on `controller-migration/int-2`; `ozma-controller/gate/INT2-RESULTS.md`): one hook (B1.2's `NodeForwarder`, implemented by core `NodeAccess`, handle-scoped by capability, generation, request, method, path prefix and uses; node 401/403 → 502 `node_credential_rejected`); B5 11/11 on the live set and against the real core (165 calls); vectors r4–r7; r6 (pinned 1.3) and new r7 Python interop; B3, C0, B6, P1, C1, C4 gates pass. Core originates no fault codes (K-core.5–7) but passes them through. Flakes: keystore `ttl_close_and_limits` under load; two C1 background runs died silently (passed alone). |
| C7 | Implement every core contract operation the 25 manifests require (settings, secrets via C4, identity, resources ownership, extensions, audit append, controller.info, nodes.credential.* and the node gateway, sessions, users, capability registry, status sections) in the integrated core, replacing B6's transitional bridges to main.py's registry. | INT-1, C4 | Each operation passes contract vectors; every manifest's `requires` is served by the core; B5's suite runs against the real core instead of stubs for core methods. **Passed** (7 commits, `4c5bbfb5b`…`27b2024c5`; `ozma-controller/gate/C7-RESULTS.md`): 36 required methods served; conformance suite with 26 stubs (156 schema-valid answers, 48 denials, 32 fault cases); B5 11/11 against the real core on the A4.4 snapshot; every INT-1 gate passes. Partial: `sessions.get` (no transport sessions yet), `session.node_trust`/`sharing.peers`/`edge.host_route` registered but consumers still in main.py (C6). `status.section` is composed by the core `/api/v1/status` response (C7); remaining verification is against the production route and expected capability set. Fault-code/1.2+ support is in B1.2. `capability.state_changed` is published and consumed by the integrated legacy launcher (INT-2); node, focus and user lifecycle events dispatch directly to GraphQL while legacy queue consumers remain. Other Python event consumers are not thereby migrated. New shim `legacy.audit.append` for C6. C5 must also carry settings, ownership and extension state. Manifest findings for GEN-9: `plugins` lacks a `setting`/secret lease; `input` lacks a secret lease. Port mocks still use pre-C4-WIRE-NAMES names (automation, observability, mesh-connect) and other differences listed in C7-RESULTS. |
| C8 | Core mDNS: one 5353 socket per host, cache engine, node feed into the registry with registration-source and stale eviction, controller announcement signed with the controller identity, `mdns.browse` and `mdns.service_changed` for capabilities. Moved from R-discovery's `mdns` module. | INT-1, C4, R-discovery.impl | **Passed** (2026-12-15; HTTPS-origin extension rerun 2026-12-17; `ozma-controller/gate/C8-RESULTS.md`): isolated-network live interop against the same Python-zeroconf fake node and peer; core and legacy runs registered the node and peer, advertised exactly one controller responder, and used the same controller identity. Core signature verified; the core announced `https://controller.example:8443`, and `/api/v1/peers/discover` resolved the peer's `https://peer.example:8443` `api_origin` to `base_url`. Legacy peers without that TXT field retain the HTTP fallback; malformed HTTPS origins are rejected. Loopback multicast only; physical interfaces and VLAN traversal remain unverified. |
| C4.1 | Core X.509 mesh CA in the key store: `identity.public_keys` purpose `mesh-ca-x509`; `identity.sign` domains `mesh-x509-tbs-v1` (core checks the TBS policy: end-entity under this CA, CA:false, ≤366 days) and `mesh-revocation-feed-v1`; `identity.rotate_mesh_ca` with overlap; import of legacy `OZMA_MESH_CA_DIR`; optional `secrets.mac` for TURN. API shape proposed and mocked by R-mesh-connect. | C4, R-mesh-connect.impl | R-mesh-connect's PKI tests pass against the real key store; Python-issued leaves and feeds still verify. **Passed** (`6c51c8335`…`dcda0fe24`): mesh-connect's PKI tests against the real store; Rust leaves for Python's CSRs are byte-identical to Python's TBS; feeds equal Python's except signature bytes; crash tests at every rotation and rewrap step; `secrets.mac` reproduces TURN vectors. Integration: enable `KeyStoreOptions::mesh_ca_x509` in INT-1, and Python's issuer must stop rotating after import. Field-name mismatch with the core contract (`resource`/`envelope_b64` vs `lease`/`sealed`) to reconcile in C7/GEN-6. |
| C4.2 | Streamed `secrets.seal`/`secrets.unseal` for large payloads (camera segments, CAM-SEGMENT-SEAL), byte-compatible with the existing single-shot envelope, or an in-process cipher object for in-process capabilities. | C4, INT-1 | A 200 KiB Python v2 segment round-trips through the streamed path; key never leaves the store. **Passed** (`bd41f1e82`…`1648da226` on `controller-migration/c4-2-streamed-seal`; `ozma-controller/gate/C42-RESULTS.md`): streamed forms of `secrets.seal`/`unseal` (one AEAD message computed incrementally, ciphertext-only 0600 spool, tag checked before any plaintext is released), byte-identical to single-shot and to Python v2 segments (200 KiB, 3 MiB); tamper/truncate/reorder release 0 bytes; 128 MiB at +3 MiB RSS; limits 1 GiB and 8 concurrent. Proposed contract delta C42-STREAMED-SEAL (core minor 6, additive). Also fixed a client race in `ozma-capability` affecting every streamed core call (`27a959f5f`). Cameras cut: switch `CoreFootageCipher` to `call_stream`, `min_minor: 6`. |
| C5 | State import (`users.json`, `nodes_meta.json`, token store, key store, and since C7 the settings store, resource ownership and extension registrations) with backup and reverse export. | C1, C2, C4, INT-2 | Round trip import → export → import is lossless on fixtures. **Passed** (`c4ed822c2`, `599633ba2`, `728fabae8` on `controller-migration/c5-state-import`; `ozma-controller/gate/C5-RESULTS.md`): `ozma-controller state import|export`; validate-all-then-write, timestamped backup, staged build checked with the core's own stores, single-rename swap, crash-safe at every step; 18/18 fixtures round-trip (Python files byte-identical; Python loaders accept the export); 22 bad inputs fail closed. Core-only state (node records, focus, capability settings) rides in `ozma-core-export.json`. Owners and extension registrations start empty per generation; legacy env/config settings stay read-through. Rollback caveats: D3 (Python ignores the JWT deny-list, so revoked tokens work again under Python), D4 (core-only node data lost under Python until re-import). G-core switch: point the server's users/keys at `<state>/core` once C6 stops main.py writing them; stop both controllers before import. |
| C6 | Legacy shims: `AppState`, `node_auth`, `auth` in the legacy capability become core RPC clients. | C1, C2, C3, C4, B5 | Legacy controller suite passes with Rust as the only state owner. C6.1 node gateway and Python rollback sub-gates pass; C6 as a whole remains incomplete until the other shims and consumers migrate. |
| G-core | Core state cutover. | C0, C5, C6, B4 | Replay of a synthetic session lifecycle (register, heartbeat, focus switch, token rotation, restart) matches between Python-only and Rust core plus legacy, per the project plan's D4/P3/R3 method in `rust-reconciliation-plan.md`. Not passed: C5 import/export and an isolated authenticated lifecycle are verified, but production state cutover is not; remaining C6 shims and contract cutovers remain open. C6.1's node gateway and rollback gate passed 2026-12-17. The current INT-2 C0 replay passes but is not the lifecycle cutover gate. |

C1, C2 and C4 run in parallel after B3.

**Python defects the Rust core fixes rather than ports** (found by C0;
details in `docs/controller-migration/core-replay/README.md`). Each fix is an
allowed G-core difference only with its own scenario step showing the new
behaviour:

| ID | Defect | Rust core behaviour |
|---|---|---|
| D1 | Unauthenticated re-registration after token revoke mints a new enrollment token and clears the tombstone | Tombstone holds until an authenticated admin clears it |
| D2 | Registration stores a caller-chosen `api_token` for any node without one, undoes `forget_token`, and can move a node to another host | Tokens are issued by the core only; host changes need the node's current credential |
| D3 | JWTs survive user deletion and role changes until expiry | Tokens are checked against the current user and role on each request |
| D4 | Registry, focus and active scenario are lost on restart; ozma-node never re-registers after 404 | Registry and focus persisted; heartbeat 404 tells the node to re-register (with an ozma-node change if needed) |
| D5 | Scenario bound to an offline node returns 200 without moving focus; direct activation leaves `active_scenario_id` stale | Typed failure; one focus owner updates both |
| D6 | Members cannot update their own profile (`PUT /users/{id}` mapped to admin) | Self-update allowed for own profile fields |
| D7 | 500 on malformed `display_outputs`, `camera_streams`, `pci_devices`, non-string heartbeat `node_id` | 400/422 |
| D8 | Stored tokens cannot be revoked while the node is absent | Revocation works on stored tokens regardless of presence |
| D9 | Removing the active node publishes no focus event | `focus.changed` published |
| D10 | Merged capability lists in hash-seed order | Stable order |
| D11 | `PUT /owner` needs only write scope, no user check, no per-node permission | Admin or node owner; user must exist |

### Lane D: one sub-lane per capability

Each capability *x* has up to four nodes. Which ones it uses depends on its
tier.

| Node | Work | Depends on | Gate |
|---|---|---|---|
| L-x | Legacy shim: the legacy capability serves *x*'s declared contract over RPC and events, so other capabilities can depend on it before it is split or ported. | K-x, B5, C6, C7 | Contract vectors for *x* pass against the legacy capability. |
| S-x | Split *x* out of the legacy capability into its own Python capability and worker. Used only when the Rust port is not imminent (Tiers 3 to 5 by default). | K-x, B2, B4, B6, C7, L-x, served deps | Its tests pass in its own worker; killing the worker returns typed 503s on its routes only. |
| R-x.impl | Rust implementation of *x* against its contract, with tests ported from Python and dependencies mocked by their contracts. | K-x, K-(deps), B1 | Contract vectors and ported tests pass in isolation. |
| R-x.cut | Refresh the port to the current generated manifest (no deltas except implementation fields), then shadow reads against the current implementation, then make Rust the default; Python stays selectable for one release. | R-x.impl, G-core, served deps, B1.2 for ABI 1.2+ manifests | OpenAPI subset and scope checks match; shadow diff clean over a recorded window; memory and startup recorded; rollback by configuration only. |

**Joined-slice pilot.** Before any broad migration, one low-risk capability
goes through the whole path. The pilot is **grid**: 10 paths, depends only on
the observability contract (no code calls), no core→capability edges, its own
test file, and no uncommitted work in progress. Node registration
compatibility is checked through the core in P1 regardless of the pilot.
Discovery was the alternative (exercises registration directly) but has writes
and live uncommitted changes.

| Node | Work | Depends on | Gate |
|---|---|---|---|
| P1 | Pilot capability: export its manifest, client requests and responses and expected events; run the Python baseline, a Python worker and a Rust worker through the same edge, including denied access and node registration compatibility. | A3, K-pilot, B1, B2, B3, B4 | Identical responses, faults and events across the three; denial and registration compatibility pass. **Passed** (`a80461170`…`733d4ab04`): 42/42 fixture steps identical across legacy, Python and Rust; denied access and registration compatibility pass; rust → python → legacy rollback under load (4,813 requests) kept one owner and every committed claim, 1.3–1.7 s unavailable per switch. |
| B6 | Generalise P1: core-config selection for every capability (`legacy | python | rust-process | rust-inproc`) with one switch procedure; generic legacy exclusion of split-out background services; host lease table with epochs and hand-off; async authenticator; edge implicit HEAD, CORS and legacy error profile. Proven on grid plus one more capability. | P1 | P1 gate passes through the generic mechanism; second capability split and rolled back with one owner throughout. **Passed** (`db4faf331`…`201e02932`): P1 gate unchanged through the generic selector; discovery split to a Python worker and rolled back with one owner (0.44 s / 0.06 s windows); HEAD/CORS per A4.4. Finding: every other manifest needs core operations that don't exist yet, so C7 is the real blocker for broad S-x. |
| B6.1 | Per-route selection: a capability can be split while named routes stay on the legacy worker (needed for audio's phone-audio routes and mesh-connect's ABI 1.2 routes until the host supports them). | B6, INT-1 | A capability serves all but listed routes; the listed routes reach legacy; one owner per route at every step. |
| P2 | OzmaOS runs the same lifecycle fixture through the controller's local adapter and an `ozmad` development backend: admit once, start, readiness, interrupted reply, restart, reconcile, revoke, stop, cleanup. | P1, O1 | One live owner, one committed effect, no privilege expansion, no stale handles; unsupported paths recorded. |
| P3 | SDK publishes the shared vectors and compatibility matrix; both consumers run them in CI. | P1, P2, A4 and A6 joint reviews | Parity, failure and recovery traces, exact pins, rollback rehearsal. |

Every `S-x` and every `R-x.cut` other than the pilot depends on P1 and B6. Enabling
the `ozmad` backend for any capability depends on P3. After the pilot,
capabilities expand one at a time, with seats, storage, mesh and media last.

**Media fulfilment sub-lane.** Media is a Rust capability dependent on the
Rust core. It is not the host pilot (grid is). The product acceptance plan is
[`media-fulfilment-plan.md`](media-fulfilment-plan.md); this document is its
Rust dependency graph (reconciliation document section 3).

| Node | Owner | Work | Depends on | Gate |
|---|---|---|---|---|
| M0 | media Codex | Keep Python as the reference. Capture sanitized fixtures for scoped catalog reads, provider failures, playback decisions, recovery and receiver outcomes, including the live media and Jellyfin-compatible routes missing from the saved API (A3: 38 working-tree-only media paths plus 87 Jellyfin-compatible handlers in neither spec). Keep the media plan's deployment gates open. | none | Fixtures reproducible against the Python controller at a recorded inventory hash. **Met** (media Codex, at inventory `2932c913…`; `docs/media-migration/m0/`). |
| K-video-streams | Kiro | Contract for video-streams, the only capability media depends on (A3 table). Includes `routing/`, which A3 placed in video-streams. | A3, A4, K-core | As K-x, plus media Codex review of the parts media consumes. **Generated** (52 routes, validated on A4.2; A4.3 revalidation in progress); 7 open design issues. Finding: media uses only `routing/` library code (probe, FFmpeg inventory, format types), no service calls. Proposed to media Codex: make those a shared library, so media's dependency on video-streams becomes a library dependency. The stricter gate stays until media Codex agrees. |
| K-media | Kiro and media Codex | One agreed route and provider inventory before any implementation: every media route (pinned, working-tree-only and Jellyfin-compatible), provider adapters, events, resources. Kiro generates the manifest with the shared generator; media Codex signs off on the inventory. | A3, A4, K-core, K-video-streams, M0 | As K-x, plus media Codex sign-off recorded in `capabilities/media/`. **Generated** (A4.5): 128 routes (41 A3 + 87 Jellyfin-compatible with credential routes), 13 `media.*` methods, 22 leases, library record for `ozma-media-probe`, media no longer requires video-streams. Waiting for media Codex to tick `capabilities/media/SIGNOFF.md` (12 open issues). |
| L-media-probe | media Codex | Rust port of the shared library `ozma-media-probe` (from `routing/probe`, `ffmpeg_provider`, `formats`): standalone, no dependency on `ozma-media` or `ozma-encode`; consumed by media and video-streams. Accepted by media Codex; replaces media's contract dependency on video-streams. | K-media | Python probe, format and FFmpeg-inventory fixtures match; video-streams reviews the API. |
| B1 handoff | Kiro → media Codex | Kiro hands over the `ozma-capability` crate, `K-core`, `K-video-streams` and `K-media`, with revisions and known gaps. | B1, K-media | Media Codex confirms it can build `R-media.impl` against them without core changes. |
| R-media.impl | media Codex | Rust media capability in isolation. Consumes core auth, session, events and lifecycle through `K-core` only; streams stay on `ozma-transport`, never on capability IPC. | K-media, K-video-streams, K-core, B1, M0 | Fixtures and ported tests pass in isolation. |
| R-media.cut | media Codex, Kiro gates | Shadow reads against the Python reference only. Writes and playback exercised once against controlled providers. | R-media.impl, **G-core**, **`ozma-media-probe` qualified** (L-media-probe; replaces the earlier video-streams-served gate once K-media validates the library edge), P1 | Equivalent scopes, faults, state recovery and observable outcomes; a rehearsed single-owner rollback. A core pass does not qualify a receiver or provider; the media plan's deployment gates stay separate. |

No Kiro agent implements `R-media.impl` or `R-media.cut`. Kiro's media work is
limited to `K-core`, `K-video-streams`, the `K-media` manifest, B1, and
enforcing the `R-media.cut` gate. Voice and the media-router plugin depend on
the media contract; until `R-media.cut` they are served by the Python media
implementation (`L-media` or `S-media`).

Contract dependencies between capabilities (the `K-(deps)` and "served deps"
inputs above), generated by A3 in `docs/controller-migration/capability-map.md`
(evidence per edge there). Core is implicit for every capability and depends
on none.

| Capability | Depends on contracts of |
|---|---|
| nodes-proxy, video-streams, discovery, mesh-connect, observability | none (roots) |
| input | video-streams |
| audio | mesh-connect |
| media | video-streams |
| power-devices | nodes-proxy |
| storage-backup | mesh-connect, nodes-proxy |
| grid, identity-services | observability |
| automation | input, observability |
| cameras | audio, mesh-connect, observability, video-streams |
| control-surfaces | audio, automation, cameras, input, observability, power-devices |
| broadcast | audio, automation, cameras, video-streams |
| screens | control-surfaces, mesh-connect, observability |
| rpa-vision | broadcast, input, observability, video-streams |
| home-iot | nodes-proxy, observability, screens |
| remote-access | input, nodes-proxy, observability, rpa-vision, video-streams |
| voice | audio, automation, home-iot, media, mesh-connect |
| msp-it | observability, remote-access, rpa-vision, screens |
| network-services | automation, mesh-connect, msp-it |
| plugins | media, voice |
| security-filtering | msp-it, network-services, observability |

Any new edge goes in the generated table before its `K-x` gate passes. The table must stay acyclic. A cycle found in A2
is resolved by moving the shared piece into the core or into an event.

Default paths per tier:

- Tiers 1 and 2: `K-x → R-x.impl → R-x.cut`, with `L-x` only if another
  capability needs *x* served before `R-x.cut`.
- Media follows its own sub-lane above.
- `R-nodes-proxy.impl` **passed** (`267519520`, `e5af47c06`): 94 routes, 631 fixture steps; 17 classified differences, mostly edge-forward error/header mapping (sent to A4.5) and the ABI 1.0 32 KiB limit. Needs: `timeout_ms` overrides for slow routes, `last_seen_age_ms` in `nodeView`, a core method to update `display_outputs`, ABI 1.1. Built as its own workspace until B1.1 enables `preserve_order`/`arbitrary_precision` workspace-wide.
- `R-input.impl` **passed** (`46efacccc`, `5ade7e0f9`, `08ba68cbe`): 28 routes, 236 fixture steps, byte-identical sealed HID datagrams vs Python, paste timing within 2.7 ms, 300 focus switches with no USB change, switch-to-first-report p99 23 µs. Found: Rust nodes can't receive live HID from the Python controller (no session support in `controller_compat.rs`), fixed in N4. R-input.cut needs N4, a paste/macro wire decision, `macros.json` migration, evdev handover and the control-surfaces hotkey subscriber.
- `R-observability.impl` **passed** (`585e32a7c`, `aec270d8d`): 31 routes, 12 rpc methods called with each consumer's real `requires`, 11 topics, 247 of 250 fixture steps exact (3 documented), webhook/Slack/Discord payloads byte-exact, email via fake SMTP with STARTTLS. Found: `StrictJson` mangles numbers under `arbitrary_precision` (fix sent to B1.1). Cut needs `secrets.unseal`, egress profiles for supervisor and snapshots, a decision on OBS-ROUTE-OWNERSHIP and OBS-SNAPSHOT-PROXY, and migration of the supervisor env vars and description packs.
- `R-discovery.impl` **passed** (`fc531e221`, `a4f028cb7`): 9 routes, auto-configure byte-identical `devices.json`, all probes, mDNS interop both ways with Python zeroconf inside a network namespace, signed advertisements, and the `/peers/discover` 500 fixed (two stacked defects). Decision DISC-MDNS-CORE: the mDNS socket, cache, node feed and signed controller announcement move into the core (C8); peer handling stays in discovery. Cut needs B6 to make `DiscoveryService` switchable, mesh-connect to take over WireGuard peering, and `peer.linked`/`peer.unlinked` moved to mesh-connect.
- `R-automation.impl` **passed** (`953e7aeba`, `d12df5a9f`, `07ca5a121`): 45 routes, 177 of 179 fixture steps exact (2 are the C3 D5 fix), scheduler identical to Python across DST in three time zones, ozflow as the workflow engine (as Python's host already used via pyo3). Cut needs the RES-04 subscribers (audio, home-iot, power-devices) live first, state files copied into the lease, `node.updated` on seat changes, node-agent WebSocket auth at the edge, and a decision on the `code` node sandbox.
- `R-mesh-connect.impl` **passed** (`3b6e4d75b`…`4929e3b60`): 53 route/method pairs, 20 methods, 219 of 220 fixture steps exact; X.509 leaves and dual-signed revocation feeds interoperate both ways with Python and ozma-mesh; enrollment tokens single-use under concurrency; TURN and NaCl vectors match; no plaintext secrets at rest. Takes over WireGuard peering and `peer.linked`/`peer.unlinked`. Cut needs the host at ABI 1.2 (client certs, route credentials, streamed rpc), the core X.509 mesh CA (C4.1), a state import and settings migration. The observability branch's copied pyextra test asserts the old StrictJson bug and now fails; fix when that branch is next touched.
- `R-power-devices.impl` **passed** (`3c07321f6`, `303ea06e6`, `c224ec8e6`): 22 routes, 5 methods, 166 of 169 fixture steps exact (3 classified), WoL byte-identical, NUT/serial/MQTT/DDC against fakes, shutdown only through the `host-power` handle. Cut needs migration of UPS state and the motion mapping, a host power provider, the ABI 1.1+ host, and cutting with or before automation (RES-04 subscriber).
- `R-audio.impl` **passed** (`816623bfa`…`8d3fff4c9`): 60 routes, 209 of 212 fixture steps exact (3 classified: VBAN port stays local), VBAN packets byte-identical, room-correction EQ bit-exact (FFT within 2e-13 dB), no PCM or VBAN bytes cross capability IPC. Cut needs `nodes.http` with a port selector, `submit_mic_measurement` in mesh-connect, host leases for VBAN/AirPlay/PipeWire, and AU-PHONE-PCM resolved; until then the three phone-audio routes stay on legacy, which needs B6.1.
- `R-control-surfaces.impl` **passed** (`eb2120c94`…`3df345f0e`): 6 routes, 38 actions, every surface type (hotkeys, MIDI, OSC, gamepad, evdev, Stream Deck, drivers socket, triggers), 201 of 219 fixture steps exact (18 classified, mostly the C3 offline-scenario fix). Found: legacy never handled ozma-drivers socket lines (two readers closed immediately on Python 3.12+), and visual Stream Deck keys never got scenario feedback because `main.py` never wired it; both work in the port. Cut needs input publishing `hotkey.pressed`, exclusive device/OSC/front-panel leases, and screens calling `controls.execute_action`.
- `R-identity-services.impl` **passed** (4 commits): 11 routes plus `idp.validate_session`, OIDC code flow with PKCE/nonce/state/exact redirect/audience checks, federation against a fake provider, JWKS byte-identical to Python, ID tokens signed by the core and unusable as API credentials, Vaultwarden behind two explicit Docker opt-ins with secrets as files. 69 of 83 fixture steps exact, the rest classified or edge-owned.
- **Decision IDS-SESSION-OWNER** (one session store): the core owns local login, logout, JWKS and the browser-session store, and validates `ozma_session` itself (the `auth.browser_session` extension point becomes unnecessary). identity-services owns the OIDC provider (`/auth/authorize`, `/auth/token`, `/auth/userinfo`, discovery) and social federation; after a federated login it asks the core to create the session (`sessions.create`). Implemented in GEN-7 and the port; reversible.
- `R-screens.impl` **passed** (7 commits to `4a840333b`): 61 routes, 338 of 340 fixture steps exact, 333 ML-DSA-65/Ed25519 pack signature vectors, LVGL export and font translation byte-identical to Python (565 font vectors). Decision: the screen WebSocket stays its own listener on a `screen-ws` port lease (7391), not capability routes; 7390 is the Node renderer and isn't part of screens. Not ported yet: hardware screen drivers, frame push, display importers, protobuf screen wire, font file reading. Cut needs the ABI 1.2 host (app-host credential routes), the `screen-ws` lease, settings migration from `OZMA_DISPLAY_*`/`OZMA_APP_HOST_PUBLISHERS`/`OZMA_SCREEN_TOKEN`, and a control-surfaces contract extension for extra `execute_action` arguments.
- `R-cameras.impl` **passed** (5 commits): 39 routes, 111 of 124 fixture steps exact (9 normalised, 4 classified), v2 segment envelopes byte-identical with Python both ways, fail-closed encrypted policies, streamed footage upload against mock mesh-connect, WHIP working (legacy had no aiortc). Legacy defects fixed: `/recording/start|stop` always answered 500, Connect footage upload called a non-existent method. Sealing decision: the capability builds the envelope, the core encrypts (key never leaves C4); segments over 16 KiB fail closed until C4.2. Cut needs C4.2, capability-side streamed rpc in the Rust SDK (B1.2), mesh-connect serving streamed upload, the snapshot 307/data-plane decision with video-streams, and the `media-dataplane` lease.
- `R-remote-access.impl` **passed** (`a11d55b6c`…`239f8301b`): 20 HTTP and 3 WebSocket routes; HID sequences identical to Python through input's sealed `hid.send_reports`; scrollback split into ≤1 MiB messages with the same SHA-256; terminal renderer byte-identical (libjpeg, Pillow Lanczos and numpy/CPython float summation reproduced); SSH bastion as an in-process russh server with a sealed host key. Legacy defects found: the SSH bastion never worked (login called a missing method, asyncssh absent), and the terminal bridge never broadcast frames on Python 3.12. Cut needs input and video-streams served, RA-SECRETS-METHODS and RA-SNAPSHOT-LEASE added to the contract, Guacamole and bastion settings migration, and a decision on the clipboard gap.
- `R-home-iot.impl` **passed** (`1e8b7af98`…`5001350f7`): 33 routes, 151 of 153 fixture steps exact (2 classified), ESPHome protobuf frames as aioesphomeapi encodes them, WLED/Art-Net/Ambilight/compositor byte parity, Home Assistant observer identical side by side, RES-04 reactions to scenario events. Security changes: per-entity ESPHome grants, egress-only RGB destinations, nftables limited to the `inet ozma_iot` table, no shell. **Legacy production defects found:** `controller/iot_network.py:247` writes `flush ruleset`, which removes every other nftables table on the host whenever the IoT network is applied; `iot_network.py:229` runs `ip link` commands through a shell with the admin-supplied interface name (command injection); `AlertManager.create` fails whenever a KDE Connect phone is connected. Cut with or before automation.
- `R-broadcast.impl` **passed** (`d7e2852a0`…`ed7ec2d09`): 32 routes, 101 of 103 fixture steps exact (2 are a fixed OBS disconnect defect), obs-websocket frames byte-identical, Moonlight pairing handshake vectors and a fake TLS client, real ffmpeg recording and RTP; no media bytes cross IPC. Legacy defects fixed: OBS status stayed connected after a disconnect, re-enabling a node started a second Sunshine, capture-to-Moonlight's GStreamer pipeline was invalid. Cut needs BC-STATIC decided with video-streams and the core, the port and device leases, and legacy OBS/Sunshine/Moonlight managers stopped.
- `R-rpa-vision.impl` **passed** (`89237e361`…`9bceb2a32`): 44 routes, 138 fixture steps (2 classified: overlay labels drawn with a different font), 18 scripts with HID sequences identical to Python through sealed `hid.send_reports`, Pillow 10.2.0 image pipeline reproduced pixel-for-pixel so OCR depends only on the tesseract binary (5.3.4 used). Legacy defects found: OCR triggers and script text conditions never worked (nothing fed the shared OCR a frame), approval notifications called a non-existent `notifier.send`, and test results were served without authentication from `static/`. Cut needs input and video-streams (`display_capture.get_frame_ref`) served, and a decision on RV-APPROVAL-STATUS (status topic instead of an rpc cycle with mesh-connect).
- `R-storage-backup.impl` **passed** (`15d6542e6`…`d36d6fa8c`): 93 routes (96 operations), 208 of 236 fixture steps exact (6 normalised, 22 classified), credential and rclone-config envelopes byte-compatible with Python and real rclone, mesh sync ported with Python semantics (ozma-sync's chunking and Merkle roots differ) and a deterministic vector-clock test (Python's flakiness came from a same-tick stat-cache miss). **Legacy production security defects found:** Samba config injection via newline in share fields (e.g. `root preexec`, runs as root); NFS export path with spaces exported `/` read-write `no_root_squash`; option injection into `smbpasswd`, `zfs` and `rclone` (`--password-command` runs a program); `DELETE /zfs/snapshots/<dataset>` without `@` destroyed the whole dataset; a write principal could redirect the Connect bearer token via `PATCH /zfs/config`; path traversal in cloud file names; SSRF in storage analysis. **FIX-STORAGE passed** (`77710a1fb` on `fix/legacy-storage-security`, on top of FIX-IOT `528101e47`): all nine defects fixed (Samba/NFS injection, smbpasswd/zfs/rclone option injection, snapshot destroy needs `dataset@label`, `connect_backup_url` admin-only and token sent only to the Connect origin, path traversal, URL encoding, index-query flags, hardware-parity SSRF now via the node proxy). 69 new tests (63 fail on base); 1123 pass, 31 pre-existing failures unchanged; cherry-picks cleanly onto `release/1.1`; 0 conflicts with the main checkout. OpenAPI and `mobile/src/api/generated.ts` updated for the storage-analyze schema. Left: smb.conf at `/tmp/ozma-smb.conf`, config-only `rclone_flags`, the same SSRF on other `/hardware-parity/node/*` routes, unencoded Graph/Gmail user IDs.
- `R-network-services.impl` **passed** (`ab949984b`, `082b3c8fc`, `0038db365`): 65 routes, 157 of 183 fixture steps exact (26 classified), no shell anywhere, nftables limited to `inet ozma_router`, dnsmasq/hostapd/Caddy configs from validated typed fields (generated dnsmasq passes `dnsmasq --test`; legacy's doesn't). **31 legacy defects found (S1–S31)**, including: a write principal can inject `flush ruleset` into router-mode nft (S1); a newline in dnsmasq fields adds `dhcp-script=` (root code execution, S3); hostapd directive injection (S8); a write principal can set `caddy_binary`, which is then executed (S10); `ca_cert_path` turns into an arbitrary file read (S11); the path proxy forwards the caller's bearer token and cookies to backends (S18); `nmap_args` reaches root nmap (`--script`, S21); admins can exfiltrate environment variables (S23); DDNS and IoT PSK secrets returned to read principals (S9, S26). Legacy bugs fixed: msp-it tickets were never created, failover scenario sync called missing methods, router-mode DNS never started. **FIX-NETWORK passed** (`5de6563d6`…`ba43a9839` on `fix/legacy-network-security`, on top of FIX-IOT `528101e47`): S1–S5, S7–S28, S30, S31 fixed with typed 400/403 errors; nft re-apply replaces only `inet ozma_router` via stdin; dnsmasq passes `dnsmasq --test` (the old default never started); proxy drops credentials and pins resolved IPs; rebinding guard wired. 1131 unit tests pass; cherry-picks cleanly onto `release/1.1` (394 tests there); 0 conflicts with the main checkout's uncommitted `api.py`/`main.py`. Left: S6 (host-wide `ip_forward`), S29 (unreachable MikroTik), node-ID spoofing in DNS verify (needs core node identity). Behaviour changes: private-resolving service host names need a rebinding allow-list entry; Frigate needs `OZMA_FRIGATE_IMAGE` pinned by digest; self-signed Nessus needs `OZMA_NESSUS_INSECURE_TLS=1`; custom Caddy path moves to `OZMA_CADDY_BINARY`.
- `R-msp-it.impl` **passed** (`6d0ea4727`…`43a4bacf7`): 95 routes (107 operations), 315 of 318 fixture steps exact (3 classified), 160 denied cases, ML-DSA and Python catalog vectors both ways, 27 OTA v2 cases, 128 MiB artifact streaming (peak 53 MiB). ozma-node now sends its bearer token with software reports (`67c390895`). Legacy defects fixed: licence renewal alerts never fired (TypeError), ITSM escalation timeout cancelled itself. **Legacy security findings:** unauthenticated software-inventory ingest (any host's inventory overwritable); stored XSS on the portal; ITSM webhook, MSP `controller_url` and OTA `apply` URL unrestricted (SSRF, `file://`); weak fallback WireGuard key generator. Kept for parity: plaintext MSP `api_token` returned by the API, WireGuard private keys on disk, no tenant auth on `/portal/{client_id}`. Cut needs: manifest refresh to ABI 1.2 credential routes, MSP-INVENTORY-OPEN/OTA-SLOT/SECRETS-METHODS/CATALOG-SIGN, node upgrade before enforcing inventory auth, config migration, consumers of `msp-it.*` topics, announcing the two fixed alerting defects.
- `R-security-filtering.impl` **passed** (`850fb403d`, `df6b8a952`, `3971e297c`): 85 routes (90 operations), 312 of 318 fixture steps exact (6 classified), 141 denied cases, all five background loops; mocks use C4 wire names. Legacy defects fixed: DLP and threat findings never opened ITSM tickets (swallowed TypeError). **Legacy security findings:** dnsmasq line injection via DNS record fields (critical, root `dhcp-script=`); write principal sets `conf_dir`/`dnsmasq_pid_file` (root writes anywhere, SIGHUP any pid); admin DLP scans read any root-readable file, daily scan reads `/home`; HIBP key and parental PIN hash returned to read principals; block-list SSRF; DLP ReDoS. Folded into FIX-LEGACY-2. Kept: DLP incident context readable at read scope. Needs: `secrets.seal/unseal/close` on `credentials`, new `dlp-scan` storage lease (contract change), host `dns-blocklist` provider, four egress profiles. Cut: state copy of the four data dirs plus `/var/lib/ozma/dns_filter_state.json`, choose the `dlp-scan` tree, announce ITSM tickets starting.
- C6 **passed** on `controller-migration/c6-legacy-shims` (`c6ee2963b`,
  implementation and gate adaptation through `a889ac340`). Full gate ran all
  nine legacy test modules plus the C6 ownership suite: 489 pass, 46 expected
  core-state refusals, 39 replaced store/policy cases, zero unclassified
  failures. Details: `ozma-controller/gate/C6-RESULTS.md`. C7 removed
  `legacy.node_tokens.get`; C6.1 is on
  `controller-migration/c6-1-node-gateway` (`96b75a892`, `e3de136e7`,
  `871841ccd`, `a9b580702`, `f9d39ce1f`, `a89950204`, `b68ac3b74`,
  `a8344ef25`, `742045301`, `410fa01e9`, `f67875975`, `e016f5cee`,
  `db4104cd6`, `ff15a81ad`, `bebb5a94a`, `98271854d`, `fc419d968`,
  `d0c062b61`, `1836c37cd`, `a0fd54f12`, `1ebd43882`, `46798522a`,
  `5f08d9828`, `6fce034ea`, `9eb668f73`, `d2cb0ba4e`, `4540b6b89`,
  `b7c7236f1`, `5abc64438`, `4cfd17ba9`, `a7eb93182`, `a0d82ee99`,
  `ffae33946`). The Python adapter, bounded controller and subsystem calls,
  soft-node stream controls and session initialization use `nodes.http` in
  capability mode. Large or streamed payloads use scoped gateway handles,
  including audio artwork, WebRTC signaling, screenshots, serial reads and
  soft-node stream frames. Direct Python whole-product rollback clients remain.
  Agent UI hints now select the core gateway's `agent` service when no API
  port is declared; the gateway resolves that service to the legacy soft-node
  port 7390. Focused Rust coverage verifies both declared-port and fallback
  resolution. `cargo test -p ozma-controller --test c7_conformance` passes.
  The focused Rust test and `pytest -q
  tests/unit/controller/test_core_node_http.py
  tests/unit/controller/test_node_api_token_direct.py
  tests/unit/controller/test_node_api_token_proxy.py` pass (Rust test plus
  464 Python tests),
  covering core gateway use and direct Python rollback behavior.
  The caller inventory and C6.1 completion evidence are in
  `ozma-controller/gate/C6.1-NODE-HTTP-INVENTORY.md`. The authenticated
  direct-node caller audit, token-mirror and transitional snapshot removal,
  full C6 ownership gate, active-transfer revocation test, and isolated
  whole-product Python rollback passed. C6.1 is complete; remaining C6 shims,
  consumers, auth/identity migration, and the G-core lifecycle gate remain
  open. Clipboard sync, TURN credentials and mesh revocation
  now use the node principal forwarded by C1 in capability mode; direct-Python
  rollback retains its local token check. Serial SSE, video and display MJPEG
  now return request-bound `nodes.credential.open` handles for the Rust edge to
  stream, with route-specific error relay and response header allowlists.
  `cargo test -p ozma-controller --test c7_conformance`, the legacy manifest
  admission test, and the C1 core-auth integration test pass. The expanded
  gateway, rollback and clipboard suite passes (468 Python tests); the full
  node-proxy suite passes (420 tests), including direct-Python streaming
  rollback and core-forward marker coverage. Capability mode no longer reads
  the node-token file or reconstructs node bearer headers; Python rollback
  keeps its own token store. Core minor 6 adds `nodeView.registered_host`, and
  the legacy registry shim now mirrors `nodes.list` plus `focus.active` rather
  than the transitional `legacy.nodes.snapshot`. The snapshot method is
  removed from the core dispatcher and legacy manifest. This metadata contract
  step is implemented on `controller-migration/c6-1-node-gateway`. The shim
  also clears the controller-wide node fallback from capability `AppState`,
  and passes an empty fallback to `api.build_app`, keeping missed rollback
  branches from attaching its bearer header; whole-product Python mode retains
  the configured fallback. The caller audit found
  the HLS manifest/segment proxy still using direct node HTTP; it now uses a
  one-use `/stream` gateway handle in capability mode and keeps direct HTTP
  only for whole-product rollback. It also found the hardware-parity API
  accepted caller-supplied node URLs and bearer tokens; capability mode now
  resolves origins to registered nodes and uses one-use exact-path gateway
  handles, while direct Python keeps its existing client. Review then found
  that the gateway used core authority without applying the caller's per-node
  permission. Capability gateway calls now apply the node-session `use`
  policy (owned nodes require node `use`; contexts without a user identity
  require controller `admin`) before dispatch. The direct-Python rollback

**C1/C8 API-origin follow-up (2026-12-17):** `ozma-controller/src/core_mdns.rs` delegates HTTPS-origin validation to `ozma-controller-auth::origin::parse_https_origin`, removing the duplicate parser and preserving Python `urllib.parse` behavior for empty `?`/`#` delimiters. `ControllerCore::build` now exposes validated `OZMA_API_PUBLIC_ORIGIN` from `controller.info.public_origin`, falling back to the existing `OZMA_PUBLIC_ORIGIN`/OIDC issuer only when no API origin is configured; malformed configured origins fail startup rather than being silently advertised. Targeted checks recorded below. Python peer discovery consumes advertised `api_origin`; C1 audit appends and four credential-forward routes remain open. The UI-1/2/3 parallel lane remains as recorded below and does not block C6.1/G-core.
Python peer discovery now consumes the advertised HTTPS `api_origin`, rejects malformed values and retains `http://host:port` only for peers without that TXT property. C1 origin parity: `cargo test -p ozma-controller-auth origin` (3 passed); the C1 compatibility harness compared Python and Rust over 18 inputs. Python/C8: `PYTHONPATH=controller python3 -m pytest -q tests/unit/controller/test_discovery_fields.py` (24 passed); isolated C8 rerun `/tmp/ozma-c8-origin-final/` passed core and legacy modes with zero failures, same controller identity, verified core signature and both advertised origins. C1 audit appends, four credential-forward routes and remaining C6/G-core gates remain open; this does not close C1 or G-core. The API-origin path is implemented, not an open cutover.

**C6.1 integrated ownership gate (2026-12-17):** the full C6 gate was rerun
against the integrated worktree using matching cached base XML. The report at
`/applications/data/projects/ozma-c6-full-final-20261217/report.md` records
496 passed, 37 expected core-owned-state refusals, 67 replaced cases, zero
pre-existing outcomes and zero failures (`GATE PASS`); all five C6 owner tests
passed. Focused verification on this worktree also passed after the gate:
`cargo test -p ozma-controller --test c7_conformance` (1 test) and
`pytest -q tests/unit/controller/test_core_node_http.py
tests/unit/controller/test_node_api_token_direct.py
tests/unit/controller/test_node_api_token_proxy.py` (489 passed, one
Starlette/httpx deprecation warning). The C6.1 node-gateway and recorded
rollback sub-gates are complete. The direct-token module's raw capability-mode
pytest process exits 1 because three Python helper/header assertions inspect
behavior intentionally replaced by the core; the scoped rerun reports 27 pass,
3 replaced and zero unclassified failures, and the full C6 gate remains PASS.
The module exit is therefore not itself a C6 gate failure; do not reclassify
those cases as identity/auth regressions. The integrated C0 replay and
candidate-only C2/C3 checks also pass; the independent 500-switch HTTP
measurement recorded activation p99 0.639 ms and zero stale status reads.
These are gate evidence, not G-core completion. G-core remains open for other
C6 state/event/audit shims, remaining auth/key ownership, contract cutovers and
the synthetic
differential lifecycle replay.

**INT-2 removal of unreachable audit bridge (2026-12-17):** the current
integrated candidate no longer exposes the transitional
`legacy.audit.append` RPC or patches `audit_log.AuditLogger`. Source inspection
found no production `AuditLogger` construction/import in `controller/main.py` or
consumers, and `main.py` passes `audit=None` to the SSH bastion. Removed the
launcher shim, its reconnect kick, the RPC dispatch/allowlist, and the stale
README reference; the Rust core's `audit.append` remains the sole audit writer.
This is not an audit consumer migration: audit producers and verification
handlers that remain live in Python are not proven ported, and no claim is made
about parity for those unused logger callsites. The only transitional method
left by this change is `legacy.nodes.snapshot`. Verified after the final edit with `CARGO_BUILD_JOBS=1 cargo test -p
 ozma-controller retired_audit_bridge_is_not_admitted_to_the_legacy_manifest`
(1 passed), `cargo test -p ozma-controller-auth audit::tests` (6 passed),
`/usr/bin/python3 -m py_compile
 ozma-controller/legacy/ozma_legacy_capability.py`, and `git diff --check`.
The controller crate has no `core_service::tests` unit tests; dispatcher coverage
is provided by the manifest admission test and the focused INT-2 integration
suite, not by a nonexistent core-service test module.
The launcher SHA is derived from the edited embedded source, and the legacy
manifest-admission test confirms the removed method is absent from both its
requirements and transitional/core operation tables. These checks do not
exercise end-to-end audit producers or prove unused Python producer parity. G-core remains blocked by live Python event producers and
consumers, identity/key/state ownership and capability cutovers, plus the
synthetic differential lifecycle replay. No production cutover is implied.

**INT-2 edge-forward handle deadline regression (2026-12-17):** the current
integrated candidate's `NodeAccess::fetch` now bounds the HTTP fetch by the
handle's remaining lifetime instead of extending it to a minimum timeout. The
`int2_edge_forward` real-edge test gives the stalled-node request a one-second
handle, verifies the node received the request, and asserts the edge returns
502 within a three-second outer deadline. `CARGO_BUILD_JOBS=1 cargo test -p
 ozma-controller --test int2_edge_forward edge_forward_reaches_the_node_and_never_relays_401 -- --nocapture`
passed (1 test). The same integration test exercises streaming, node-auth
rejection, typed 404 mapping, out-of-prefix refusal, optional browser session,
and capability lifecycle events. This is a focused fake-node loopback test;
it does not qualify G-core, live nodes, revocation races after headers, or
whole-product rollback. The Python controller remains production.

**GE12 auth recipient-target refresh (2026-12-17):** the integrated
`ozma-controller/tests/core_auth.rs` real-edge test contrasts member self-update
with the same principal targeting the admin user: the member request is 403,
and a subsequent admin read confirms the recipient's `Admin` display name is
unchanged; the permitted self-target then succeeds. It also contrasts a
wrong principal on the read-scoped pairing route (403) with the same principal
on a route it may call (200), and verifies a JWT supplied to public health is
stripped before the worker. Targeted run: `cargo test -p ozma-controller
--test core_auth -- --nocapture` passed (1 end-to-end test). Recipient-side
state confirms no target mutation for that wrong-target request; no separate
audit/event/notification or external receiver was observed, so absence of such
effects beyond the exercised request path remains unknown. Reverse this assessment if a supported member policy permits editing another user's profile, or a receiver trace shows denied requests mutate or notify another recipient. The same real-edge fixture now attempts a member-principal `DELETE` against the admin user and asserts 403; a subsequent owner read confirms the account still exists, and the target's preexisting token still receives 200 on the capability route. `cargo test -p ozma-controller --test core_auth -- --nocapture` passed (1 end-to-end test), with `git diff --check` on the test. This observes target state and credential usability, not separate audit, event, or notification recipients; those effects remain unknown. The same integrated edge test now contrasts a user JWT with the
capability's dedicated mesh-enrollment credential: the user JWT is forwarded
but rejected by the recipient with 401 before its enrollment counter changes;
the dedicated bearer is accepted and increments the receiver-side counter
exactly once. The test therefore observes both target outcome and effect for
this fixture, without implying live mesh-CA behavior or production enrollment
parity. Verified after the fixture and assertion edits with
`cd /applications/data/projects/ozma-wt/ozma-core-integration && cargo test -p ozma-controller --test core_auth -- --nocapture` (1 end-to-end test passed), plus `git diff --check` on both test files and this ledger. Reverse this result if the user principal causes an enrollment side
effect or if the dedicated credential fails to reach the handler unchanged.
**Denied user-delete receiver effects (2026-12-17):** `ozma-controller-auth/src/api.rs`'s lifecycle route test now creates a real member principal and an active session for the target user, attempts deletion as the member, and asserts 403, unchanged target existence, still-valid target session and no event beyond the prior `user.created`. The same test then successfully deletes the target as owner and retains exact lifecycle event assertions. It additionally asserts that successful deletion removes the account and makes the active session invalid. Verified with `CARGO_BUILD_JOBS=1 cargo test -p ozma-controller-auth user_lifecycle_routes_publish_contract_events -- --nocapture` (1 passed) and `git diff --check -- ozma-controller-auth/src/api.rs`. This observes core user-store, session-store and event-recorder effects for this route fixture; it does not measure separate audit, notification or external consumers, and does not establish full G-core parity.
**Core audit route response coverage (2026-12-17):** the Rust auth crate's audit route test now writes JSONL entries to the configured audit directory, verifies anonymous requests are refused, checks `?action=login` returns the normalized matching file entry, and checks `/api/v1/audit/log?limit=1` returns the last entry. The data is fixture-owned, not emitted through production audit producers. Verified with single-job focused audit route and projection tests (1 each) and `git diff --check`. This covers route-level read scope and file projection in isolation; live audit producer/consumer migration and cutover coordination remain open.
**Integrated browser-session revocation trace (2026-12-17):** the Rust real-edge `core_auth` test enables the local IdP router, logs in the newly created Milo account, extracts its `ozma_session` cookie, and confirms `/auth/userinfo` resolves the session to Milo through the core. After owner deletion, the same cookie receives 401 `unauthenticated`; the existing bearer JWT is also rejected. Verified with `CARGO_BUILD_JOBS=1 cargo test -p ozma-controller --test core_auth -- --nocapture` (1 passed) and `git diff --check` on the modified Rust test and migration ledger. This proves session revocation across the integrated local-login edge and core auth store for the test worker; federated identity-services session creation/cutover and full G-core remain open.
**`sessions.create` schema validation (2026-12-17):** core auth RPC rejects empty `user_id` and enforces the declared lower-case `auth_method` grammar, including the full 97-character maximum (32-character method, colon, 64-character provider), while preserving the policy that password login is core-only. The focused test accepts the schema maximum and checks malformed method variants return `invalid_request`, password returns `denied`, and the issued session remains valid. `CARGO_BUILD_JOBS=1 cargo test -p ozma-controller-auth sessions_create_enforces_contract_and_single_authority -- --nocapture` passed (1); `git diff --check` passed. This closes only validator parity for this RPC; it does not qualify the identity-services port or federated session cutover.
**Core-to-legacy event type integrity (2026-12-17, `619ef125ae`):** `spawn_bus_watch` now makes the mapped legacy event type authoritative after copying capability event data, so a payload's `type` field cannot redirect a forwarded event to another legacy consumer. The regression test asserts that the mapped type wins while unrelated event fields are preserved. Verified with `CARGO_BUILD_JOBS=1 cargo test -p ozma-controller mapped_legacy_event_type_cannot_be_overridden_by_payload -- --nocapture` (1 passed across 13 suites) and `git diff --check`. This hardens only event-type translation; the event bridge remains a C6 shim and Python event consumers have not been migrated or cut over.
The core auth producer now has direct regression coverage: `POST /api/v1/users`
emits `org.ozma.controller.core.user.created` with the returned user object,
and successful `DELETE /api/v1/users/{id}` emits
`org.ozma.controller.core.user.deleted` with only `user_id`; the test asserts
both exact topic/payload pairs and no extra emissions. Verified with
`cargo test -p ozma-controller-auth user_lifecycle_routes_publish_contract_events -- --nocapture` (1 passed). This confirms the core route producer contract, not the end-to-end capability subscriber or every Python queue consumer. The legacy callback maps these core topics into the legacy `user.created`/`user.deleted` payloads and direct GraphQL fan-out; the existing event pump still carries queue copies to WebSocket and other consumers. The C6 node-token mirror fixture now exercises both core user-created and user-deleted deliveries through the legacy receiver, asserting direct GraphQL dispatch markers and their exact Python queue event shapes. The GraphQL dispatcher regression also checks that core `user.deleted` is delivered to subscriber queues, alongside `user.created`. The Rust legacy manifest admission test asserts both user lifecycle topics are subscribed to by the legacy capability. Focused checks passed: `cargo test -p ozma-controller --test legacy_user_events -- --nocapture` (1), `python3 ozma-controller/gate/c6_node_token_mirror.py`, and `PYTHONPATH=controller pytest -q tests/unit/controller/test_graphql_subscriptions.py` (24). These fixture/unit assertions verify event declaration and individual consumers, not a live integrated capability-to-GraphQL/WebSocket trace; full consumer migration remains open.
**Integrated C7 lifecycle fan-out extension (2026-12-17):** `ozma-controller/tests/c7_conformance.rs` now creates a user through the core API, deletes that same user as an owner, and asserts `user.created` reaches every admitted subscriber and `user.deleted` reaches each exactly once with the deleted user's ID and a schema-valid payload. It also deletes a nonexistent user and asserts 404, preserves the existing target user, and emits no deletion event. Verified with `cargo test -p ozma-controller --test c7_conformance -- --nocapture` (1 passed). This proves core-to-host subscriber fan-out for both lifecycle topics in the integrated conformance harness; it does not execute the Python legacy callback, GraphQL/WebSocket receivers, or production subscriber side effects, and therefore does not close C6 or G-core.
The X.509 mesh CA is a concrete unresolved key-owner
cut: Python `MeshCaIssuer` still mutates the legacy PEM pair while Rust
mesh-connect's rotate/overlap handlers mutate the C4.1 key store. Although the
standalone Rust capability and core keystore implement these operations, the
integrated controller catalog currently offers only `grid` and `discovery`,
so there is no safe route cut in this integration yet. Integrate/select
mesh-connect or provide a core-backed adapter, migrate all CA consumers and
routes to the core owner, and preserve rollback through the key store's legacy
export before marking this C6/G-core blocker complete.

**Mesh-connect ABI 1.1 checkpoint (2026-12-17):** the isolated candidate now
marks the node-only TURN-credential and mesh-revocation routes with
`principals: ["node"]`. The host returns 401 for user/admin principals before
capability dispatch and admits node principals. Captured denied fixtures have
no declared events or receiver effects; the host/fixture tests also assert no
Connect/peer calls, WireGuard commands, or state changes. Same-route valid-node
fixtures demonstrate credential/revocation delivery, while the ABI 1.0
handler-generated error body changed to the generic edge `unauthenticated`
401. `cargo test --offline --manifest-path ozma-mesh-connect/Cargo.toml` passed
53 tests across eight suites. This closes the earlier ABI 1.0 fixture mismatch
for these routes only. It does not integrate or cut over mesh-connect: the
candidate is still outside the product Cargo workspace and catalog, ABI 1.2
client certificates/route credentials/streaming are not yet supported by this
manifest/host path, and CA key migration, settings/state import, and consumer
cutover remain open. Do not infer production receiver effects from isolated
fixtures; see the C6 GE12 comparison in `controller-migration/c6-1-node-gateway`
for the target/principal contrast and reversal criteria.
The product capability host boundary is covered independently by
`cargo test --offline -p ozma-capability --test host_r5` (6 passed), including
ABI 1.1 route-principal cases: the host refuses a user before dispatch on a
node-only route, admits a node exactly once there, and applies the default-user
principal rule on another route. This validates generic host enforcement, not
mesh-connect admission in the integrated catalog;
the isolated mesh-connect crate is still outside product feature-graph,
catalog and runtime qualification.

**Core integration repair (2026-12-17):** on the `auth-time-context` candidate,
reconciled `server.rs` with the current core APIs: removed the stale
`CoreParts.core_state_dir` initializer and restored `host_routes` to the
strictly deserialized core config, carrying it to extension claim validation.
The package compiles after the repair. Added a focused integration test for
exact and wildcard policy retention, the empty default, and malformed value
rejection. The stale C7 conformance fixture was aligned to the current public
auth API. The browser-session unit tests now construct their own auth fixture
instead of depending on another crate's `#[cfg(test)]` helper; the authentication
time test uses a live session and confirms creation time does not become auth
time. `cargo test -p ozma-controller --lib` passes (40 tests), the focused
`core_config` integration test passes (1), C7 conformance passes (1), and
`cargo check -p ozma-controller` passes. This repairs package/lib and focused
integration checks, not the broader migration: this is configuration plumbing
only, it does not implement Host hand-off or close C6/G-core. The auth crate's
own lib-test still has stale `api.rs` errors.

**Auth crate test-scope repair (2026-12-17):** removed test functions in
`ozma-controller-auth/src/api.rs` that exercise endpoints and API state now
owned by the integrated `ozma-controller` crate. Kept and ran the auth crate's
current user CRUD/auth-disabled/login session coverage; its lib-test now passes
(41 tests). The source repair is checkpointed locally on
`controller-migration/auth-time-context` at `0b315a7181e1a28392e904077bba97993ba0b406`.
This removes an obsolete test-target compilation blocker only;
does not add migration gate coverage or close C6/G-core. The moved route
behavior remains covered by integrated controller tests, not this auth crate.

**OIDC authenticated-at provenance gate (2026-12-17):** the browser-session
context in capability ABI 1.4 forwards principal, scopes, session ID and
`auth_method=browser_session`; it has no authenticated-at field. The core's
browser session stores `created_at` and `auth_method`; successful local password
login now records the core time at the password-verification boundary, while
the generic session-store API does not infer it. Identity-services' federation
callback creates a session after the provider return and must explicitly pass
verified provider authentication time. The identity capability's
own session store likewise records creation only, is process-local, and its
`sign_in` is used by both local password login and federation callback. The
federation verifier validates provider token `iat` for issuance-time bounds, but
does not preserve verified provider `auth_time` into `ExternalIdentity`, the
callback result, or the newly created session. The OIDC token endpoint only
supports `authorization_code`; no refresh-token grant or reauthentication
session-update path is present in this candidate. Core sessions are in-memory;
no restored-session authentication evidence is available. Thus there is no
provenance continuity across password login, reauthentication, refresh,
session rotation, restore and federation. In the core auth-time candidate,
`CoreSessions::lookup` now has a focused regression proving verified
`authenticated_at_ms` is forwarded unchanged and does not become the session's
later creation time; the browser-session library tests pass (3). This verifies
field pass-through only, not end-to-end OIDC freshness or the missing lifecycle
provenance cases. Reverification after the regression edit passed
`cargo test -p ozma-controller --lib browser_session::tests` (3 tests) and
`cargo test -p ozma-capability --test host_r5` (6 tests, including ABI 1.4
edge features). Session creation timestamps cannot
fill any of those gaps. No authentication-time value may be
synthesized from session creation, `iat`, token issuance, current time or a
client header.

**Auth-time edge boundary regression (2026-12-17):** the local ABI 1.6 optional browser-session edge test now supplies a client `authenticated_at_ms` header alongside both a session with verified evidence and one without. The forwarded timestamp remains the core session record's exact value in the first case; the second retains the valid user principal but omits the timestamp. Neither client value is trusted or used to synthesize evidence. Verified after the final test edit with `CARGO_BUILD_JOBS=1 cargo test -p ozma-capability --test host_r5 abi_1_4_edge_features` (1 passed), `CARGO_BUILD_JOBS=1 cargo test -p ozma-controller-auth sessions_create_enforces_contract_and_single_authority` (1 passed), `rustfmt --edition 2021 --check --config skip_children=true ozma-capability/tests/host_r5.rs`, and `git diff --check`. This exercises the local host's HTTP-header-to-context boundary and RPC evidence storage separately; it is not end-to-end OIDC `auth_time` provenance or coverage of login, refresh, reauthentication, rotation, restore or federated lifecycle continuity.

**Session authentication-time lifecycle regression (2026-12-17):** the core
session-store test creates one session with explicitly supplied evidence, then
a replacement without it. It asserts exact preservation on the first session
and no inheritance into the replacement. Successful local password login also
records the authentication time at password verification and keeps it distinct
from the session's separate creation field. Focused regressions cover explicit
evidence preservation, evidence-free replacement, and local password login.
These are store/API-input boundaries, not proof of refresh or reauthentication:
this candidate has no session refresh or in-place authentication-time update
operation. The auth-time contract for refresh, rotation/replacement with
reauthentication, restore and provider-to-edge continuity remains unqualified;
no time may be synthesized from session creation or token issuance. The core
remains sole authority.

**Core-auth integration and JWT state migration (2026-12-18):** default JWT
signing state (key, rotation ring and revocation list) now copies once from the
legacy path to `<state>/core/state`; existing core files take precedence, and
the legacy source remains unchanged for rollback. The core refuses non-regular,
symlinked or group/other-accessible source files. Explicit `OZMA_JWT_KEY_FILE`
remains authoritative, and the Python worker receives the same active JWT path.
Focused unit cases cover first copy, repeat-start precedence, file modes, unsafe
sources and explicit overrides. The core-auth HTTP integration asserts stable
key identity and bytes plus the worker's path while retaining auth/identity
forwarding checks. The default master key remains at its existing path. The registry and ZK
key-data stores are still opened at their legacy locations by core and Python
consumers; moving only the master would strand their encrypted envelopes.
Registry, ZK key-data and mesh-CA state must migrate as a coordinated group
before changing the default master-key path. This JWT-key move does not complete
C4 ownership or production cutover.


**Core-owned users store (2026-12-18):** the Rust core now imports the legacy
`<controller>/users.json` to `<state>/core/users.json` once, then uses that
path for auth, user routes and first-run admin migration. Existing core state
wins; the source is retained for rollback. The legacy worker receives
`OZMA_CORE_USERS_FILE`, so Connect sync, IdP and SSH-bastion readers use the same
file instead of a stale copy. The core-auth fixture verifies the worker's active
JWT path and that the worker uses the core users path; the HTTP test verifies the
admin record was imported byte-for-byte into core state and the legacy source
remained unchanged for rollback. The integration seeds an existing admin record, verifies byte-identical
first-start import and legacy-source retention, and asserts the worker's active
users, JWT, registry and ZK paths match the paths used by Rust. This fixes path
availability, not keystore ownership: Python API user mutations, MeshCA and
KeyStore remain active consumers behind C6 shims, and registry/ZK files plus the
default master remain at legacy paths. Those wrapped-key stores need coordinated
migration; C6 and G-core remain open.

**C6 core-worker fixture correction (2026-12-18):** C6's test adapter overwrites
`AppState.core_node_http` and `core_node_gateway_request` with the real launcher
callbacks. Tests that inject Python fake callbacks or patch Python HTTP clients
therefore cannot assert those callback results in the worker; their untouched
base-mode runs remain the rollback proof, and only the core-boundary cases they
do not model belong in the Rust gateway test suites. Corrected the C6 expectation
matrix for these named fixtures and the direct-Python-only assertions, rather
than weakening production adapter behavior. The stream discovery test now also
clears the launcher-installed gateway explicitly when it needs to exercise the
no-gateway state. A filtered core-mode C6 run passed (22 pass, 11 replaced,
0 failures); its base side passed 28 focused cases. The complete gate rerun
reused captured base JUnit results and reran every core test with current
worktree sources. It finished with 495 pass, 37 refused, 65 replaced, and **2
failures**: both remaining `test_capability_audio_node_selection_requires_use_before_gateway`
parametrizations deny the unshared caller before any callback and allow after
`use` is granted, but then assert invocation of injected Python callbacks. The
C6 adapter replaces those callbacks with core-owned clients, so Python callback
assertions cannot observe the effect. Classified only these two fixtures as
replaced; base rollback tests cover Python callbacks, and Rust node-gateway
conformance is tested at C7. This is a harness-boundary mismatch, not evidence
of a production authorization defect. The corrected expected-matrix rerun is
still required. C6.1/G-core remain blocked pending corrected C6 plus separate
rollback and integrated gateway acceptance checks.

**C6 GE12 comparison (2026-12-18):** In the audio node-selection fixture, the
request principal is `reader`, while the selected target is `fake-token-node`;
the registered node owner is `other-user`. Before a `use` share, the route
returns 403 and the injected test callback is untouched. After granting
`reader` the `use` permission, the route returns 200. In the C6 worker, that
injected callback is replaced by the core-owned client, so the test does not
observe the receiver effect; classify that effect as **unknown**, not as proof
of node-side execution. The base suite proves only the Python rollback callback.
Reverse this assessment with a Rust-edge integration trace showing the same
wrong-principal request has no receiver effect and the explicitly shared
principal/target produces the expected node request. No authority or grant was
widened to make the fixture pass.

**C6 gate result correction (2026-12-18):** the complete C6 rerun initially
reported two apparent failures because the expected matrix used literal pytest
parameter IDs containing `[` and `]`, which the judge evaluates as fnmatch
patterns. Replaced the per-case entries with a function-level `*` pattern and
rejudged the same complete captured base/core outputs. Corrected result:
**GATE PASS — 495 pass, 37 refused (guarded expected writes), 67 replaced,
0 failures.** The focused audio authorization test also passes locally (6/6).
C6.1 is not thereby closed: its caller audit, integrated node-grant gateway and
stream revocation/disconnect checks, and whole-product Python rollback exercise
remain required before G-core.

**C6 suite diagnosis (2026-12-18):** local isolated gate run from the
`auth-time-context` candidate using its release edge and the C6 launcher from
that worktree. The base runs passed: state 11, token store 14, direct node API
25, node proxy 436, auth 20, users 19, IdP 13, audit 34, MeshCA 22. The C6
judge returned **GATE FAIL** (495 pass, 37 refused, 59 replaced, 8 failures;
0 pre-existing). Failures are limited to: stream discovery still advertising
a proxy for an unproxyable core-owned stream record; a direct-Python audio
rollback assertion under core mode; direct-Python stream-URL rollback
assertions (two); `_proxy_node_raw` assumes `HTTPError.headers` implements
`get_content_type`, but the core gateway supplies `CIMultiDictProxy`; and four
invalid registered-authority cases whose node metadata is supplied only to the
Python fixture rather than the core registry. These are unclassified by the
current C6 expectation matrix; do not treat the gate as passing or alter
expectations without proving each behavior against the core contract.

The specifically requested `test_node_api_token_direct.py` rerun completed:
base 25 passed; raw core pytest exited 1 with 22 passes and 3 failures. The
three failures inspect Python token fallback/header state or mutate a local
`NodeInfo` after C6 has made the core registry authoritative. The focused C6
judge classified those three as `replaced` and reported 27 pass, 3 replaced,
0 failures; this explains the raw exit 1 but does not waive the full gate's
separate eight failures. The full isolated run and artifacts are under
`/tmp/ozma-c6-full-resume.Gzqvfz`. The `_proxy_node_raw` compatibility fix reads
`Content-Type` via the mapping API used by both urllib and aiohttp; its focused
typed-screenshot regression passed in the direct Python suite, but the updated
C6 core-worker rerun still needs to finish to prove it. The gate's two
core-mode Python adapter fixtures and stream metadata fixture were corrected or
classified according to behavior, while the base rollback suite remains
separate. C6.1 and G-core remain blocked pending a clean re-run and integrated
gateway/rollback verification.

**Core auth-time provenance correction (2026-12-17):** successful local password
login now records `authenticated_at_ms` explicitly at the password-verification
boundary. The lower-level session-store convenience API continues to omit the
field; session creation time is not substituted as authentication evidence.
Regressions cover successful login, asserting its verified timestamp matches
that login's separate creation clock within millisecond truncation, evidence-free
session replacement, and exact preservation of explicitly supplied evidence.
Verification after the source edit passed `cargo test -p ozma-controller-auth api::tests::local_login_sessions`,
`local_password_session_does_not_synthesize_authentication_time`,
`replacement_session_does_not_inherit_authentication_time`,
`authentication_time_is_preserved_only_when_explicitly_supplied`,
`sessions_create_enforces_contract_and_single_authority`,
`cargo test -p ozma-controller --lib browser_session::tests` (3), and
`cargo test -p ozma-capability --test host_r5 abi_1_4_edge_features` (1).
`cargo test -p ozma-controller --test core_auth core_authenticates_and_forwards_identity`
was also attempted but failed at its existing assertion that the JWT key is
under `core/state/`; that integration fixture is stale relative to this
candidate and is not evidence for this change. The separate identity-services
OIDC HTTP suite remains blocked at manifest admission because that port bundles
an older capability ABI rejecting the manifest's `credential` route property.
No end-to-end OIDC edge propagation or G-core cutover is claimed.

**ABI 1.6 edge and provider-source checkpoints (2026-12-18):** the INT-2 candidate locally advertises ABI 1.6 while retaining per-connection negotiation for ABI 1.5 and older workers; the pinned SDK A4.8 contract remains ABI 1.5. The `int2_edge_forward` integration covers core-session propagation, forged-header resistance and omission without evidence. Separately, the Rust identity-services port verifies signed provider OIDC claims, converts `auth_time` seconds to milliseconds and includes the optional value in `sessions.create`. Its focused `max_age` and claims unit tests pass, but the provider/federation integration test currently fails before exercising the callback: the port's bundled `ozma-capability` rejects its manifest's newer `credential` route field. That port is not integrated with this core candidate, so complete provider-to-edge propagation and reauthentication versus refresh/rotation remain unqualified. No timestamp is synthesized; no cutover is claimed.



**OIDC provider `max_age` regression (2026-12-17):** the Rust identity-services `Provider::authorize` test now checks the policy boundary directly: a missing time and a future time both produce `login_required`; a fresh supplied value creates a one-use authorization code carrying that exact value. `CARGO_BUILD_JOBS=1 cargo test --lib oidc::tests::max_age_requires_fresh_forwarded_authentication_time` and `cargo test --lib federation::tests::claims` both passed on `controller-migration/r-identity-services`. The integrated test binaries cannot currently be used for a process/edge regression: the port’s bundled `ozma-capability` is pre-A4.8 and rejects the port manifest's `credential` route field at test harness admission. This is provider-policy evidence only; no claim of core-edge-to-identity-services integration, end-to-end OIDC callback continuity, or production lifecycle provenance. Requalification requires syncing the port with a compatible current ABI/core candidate and proving verified provider `auth_time` through federation callback, `sessions.create`, the ABI 1.6 edge context and OIDC authorization; refresh, reauthentication, rotation and restoration semantics remain open.

The implementation omits OIDC `auth_time` when verified evidence is absent
and refuses `max_age` with `login_required`. Do not enable `prompt=login` until
reauthentication can update the authoritative evidence without a redirect loop.
The versioned optional browser-session context field (no extra RPC) is implemented in the INT-2 candidate as a local ABI 1.6 extension and sourced from the core's per-session authentication-time evidence. ABI 1.5 and older payloads omit the field. The separate Rust identity-services candidate converts signed provider OIDC `auth_time` seconds to milliseconds and supplies it to `sessions.create`; it is not yet integrated with this core candidate, and provider-source continuity through the integrated edge remains unqualified. The canonical A4.8 SDK schema/vectors and core override generator have not been updated, so ABI 1.6 is not yet a shared supported contract. The local checks cover ABI 1.5 compatibility, conversion, spoofed client headers, missing evidence, and a replacement session without inherited time. Reauthentication versus refresh/rotation and the full federation-to-edge lifecycle still require qualification. This gate is local-only; no production cutover or G-core pass is claimed.

**INT-2 local ABI 1.6 verification (2026-12-18):** the copied core descriptor and runtime now both offer contract minor 6; `sessions.create` is minor 6 and accepts optional authoritative `authenticated_at_ms`, and the edge field is stripped below ABI 1.6. The canonical SDK A4.8 contract remains ABI 1.5 with no frame field, and `capabilities/core/overrides.json` / generated source remain unchanged. This is candidate-local evidence, not a shared ABI adoption or SDK compatibility claim. After the final code edits, `CARGO_BUILD_JOBS=1 cargo test -p ozma-capability --test host_r5` passed (8), including ABI 1.5 stripping, 1.6 forwarding and rejection below 1.6; the two focused `ozma-controller-auth` evidence/store tests passed (1 each); `cargo test -p ozma-controller --test int2_edge_forward edge_forward_reaches_the_node_and_never_relays_401` passed (1; authoritative core value, forged-header resistance, no-evidence omission); C7 schema/contract conformance passed (1). `git diff --check` passed for the touched Rust and copied-contract files. Provider-side signed `auth_time` verification/conversion is covered by the separate Rust identity-services candidate's existing focused tests, but its callback integration remains blocked by its stale bundled capability schema rejecting `credential`; reauthentication, refresh/rotation and restoration are not proven. No production cutover or G-core pass.

**Identity-services HTTP harness blocker (2026-12-18):** the focused provider policy check `CARGO_BUILD_JOBS=1 cargo test --lib oidc::tests::max_age_requires_fresh_forwarded_authentication_time` passes (1 test) on `controller-migration/r-identity-services`. Attempting `CARGO_BUILD_JOBS=1 cargo test --test oidc code_flow_with_pkce_nonce_and_state` fails during harness admission, before the HTTP trace: its bundled `ozma-capability` rejects the identity-services manifest's existing `credential` route field as unknown. That SDK copy also has no optional browser-session route/session-store implementation or ABI 1.6 authenticated-time context, so provider-local correctness does not establish edge-to-provider auth-time propagation. Do not upgrade only the ABI number or synthesize the field in the harness. Prerequisite is a compatible shared SDK/core candidate with declared browser-session and credential support, then a real edge test showing verified evidence forwarded unchanged and absent evidence omitted; reauthentication versus refresh/rotation and federated callback lifecycle remain separately unqualified. This is a local blocker diagnosis, not a G-core/C6 pass or production cutover.

**Federation auth-time test attempt (2026-12-18):** `CARGO_BUILD_JOBS=1 cargo test --test federation oidc_provider_subject_link_eddsa` is blocked before its fake-provider callback assertions by the same bundled SDK schema error: unknown route field `credential`. The signed-claims unit now also rejects the rounded `u64::MAX` milliseconds boundary before float-to-integer conversion, which otherwise could saturate; `CARGO_BUILD_JOBS=1 cargo test --lib federation::tests::claims` and `CARGO_BUILD_JOBS=1 cargo test --lib oidc::tests::max_age_requires_fresh_forwarded_authentication_time` both pass (1 each), as does `git diff --check -- src/federation.rs`. Coverage includes missing evidence, exact milliseconds, fractional flooring, negative/string/future/out-of-range and rounded-u64-boundary values. The federation HTTP assertion that verified provider time reaches `sessions.create` unchanged, and missing time is omitted, remains unexecuted because the stale harness rejects its manifest. No provider-to-core callback result is newly qualified.

**INT-2 credential deadline bound (2026-12-18):** `NodeAccess::fetch` now refuses an expired credential handle and bounds the node HTTP request to the handle's remaining lifetime; the former one-second floor and five-minute minimum could outlive the one-use grant. The fake-node edge-forward regression stalls after receiving a request and asserts a 1-second handle produces HTTP 502 within a 3-second outer timeout. Verified with `cd /applications/data/projects/ozma-wt/ozma-int2 && CARGO_BUILD_JOBS=1 cargo test -p ozma-controller --test int2_edge_forward edge_forward_reaches_the_node_and_never_relays_401` (1 passed). Local checkpoint `7c1b23ca3f` on `controller-migration/int-2`. This closes the request deadline gap for this path only; it does not test revocation racing after response headers, live nodes, full rollback or G-core. The unrelated in-flight auth-time integration edits in the INT-2 worktree were not included.

**INT-2 authentication-time lifecycle edge regression (2026-12-18):** extended the real host/edge session test to distinguish three cases: the core-owned session value is forwarded unchanged despite a forged request header; a replacement session without new evidence (refresh/rotation) omits the prior value; a replacement session with newly supplied verified evidence forwards that exact new value. Verified with `cd /applications/data/projects/ozma-wt/ozma-int2 && CARGO_BUILD_JOBS=1 cargo test -p ozma-controller --test int2_edge_forward edge_forward_reaches_the_node_and_never_relays_401` (1 passed, including the 1-second credential deadline regression). `git diff --check -- ozma-controller/tests/int2_edge_forward.rs` passed. `rustfmt --check` on the test file reports pre-existing formatting differences throughout the file; no broad formatter rewrite was applied. This is an integrated core-session/edge propagation test using test-created sessions, not a live identity-services callback or proof that refresh/reauthentication routes construct sessions correctly. ABI 1.6 remains candidate-local; SDK/A4.8 integration, federated callback continuity, and G-core remain open.

**INT-2 local-password authentication-time provenance (2026-12-18):** the core `local_login_sessions` regression now checks that a failed password attempt creates no session and that a successful password verification records `authenticated_at_ms` within the successful login window, distinct from the earlier failed attempt. Verified alongside the integrated edge lifecycle trace with `CARGO_BUILD_JOBS=1 cargo test -p ozma-controller-auth local_login_sessions` (1 passed), `CARGO_BUILD_JOBS=1 cargo test -p ozma-controller --test int2_edge_forward edge_forward_reaches_the_node_and_never_relays_401` (1 passed), and `git diff --check` on both changed Rust files. This proves the local-password session boundary and core forwarding behavior in fixtures; it does not qualify live federation callback propagation or refresh-route construction. No time is inferred from failed login, session creation outside verified login, token issuance, or client headers. No G-core completion implied.

**C6 direct-token module exit-1 disposition (2026-12-18):** the current C6.1 worktree's full C6 rerun completed all nine base/core modules and owner checks. The judge report `/tmp/ozma-c61-c6-rerun-20261218/report.md` is **GATE PASS — 501 pass, 37 refused, 61 replaced, 0 pre-existing, 0 failures**. The raw `test_node_api_token_direct.py` core-mode exit 1 is accounted for by three legacy-only expectations (Python per-node/global token-helper fallback, Python auth-header/log behavior, and mutating a Python `NodeInfo` after handing its core-owned record to the gate); those expectations are classified replaced in `ozma-controller/gate/c6/c6-expected.json`. Treating this raw module exit as an unclassified C6 failure would contradict the captured judge result. C6/C6.1 are not migration completion: remaining G-core work includes Python event/audit/state/auth/key shims, capability route ownership/cuts and the synthetic lifecycle replay.

**C6 direct-token rerun (2026-12-18):** rebuilt `ozma-controller` from current `controller-migration/c6-1-node-gateway` with `CARGO_BUILD_JOBS=1 cargo build --release -p ozma-controller`, then reran only `test_node_api_token_direct.py` in the isolated C6 edge using that binary, the current worktree sources and SDK `sdk-b2`. Reused the base JUnit captured 2026-12-18 01:02 local time from `/tmp/ozma-c6-full-resume.Gzqvfz/base`. Core pytest again exited 1 on the same three expectations of retired Python token-helper/header behavior and mutation of a core-owned Python node mirror; the judge classifies them as replaced. Twenty-two core assertions passed, all five C6 owner tests passed with eight expected guard refusals, and the judge reports **27 pass, 3 replaced, 0 failures**. This reproduces the classified result at the current candidate; it does not close C6.1 rollback/revocation, C6 overall, or G-core.

**Fresh full C6 comparison (2026-12-18):** reran all nine Python base suites and all nine core-mode suites plus C6 owner tests from the current `controller-migration/c6-1-node-gateway` worktree, using the freshly built release edge and the candidate's source snapshot (`OZMA_C6_FROM_WORKTREE=1`). All 9 base suites passed: state 11, token store 14, direct node API 25, node API proxy 436, auth 20, users 19, IdP 13, audit 34, mesh CA 22. Core pytest module exits are nonzero for tests that assert the replaced Python token/auth/audit implementations or deliberately exercise guarded writes; the ownership judge classifies them. All five owner checks passed with eight expected write refusals. Report `/var/tmp/ozma-c6-full-fresh-20261218/report.md`; SHA-256 `135f44348e91dcfbdfe0cb4ffa0e359fb922a632d78c0a9ced8258801557f9a7`. Final **GATE PASS — 532 pass, 8 refused, 59 replaced, 0 pre-existing, 0 failures**. Fresh base and core outcomes were independently generated from the same worktree snapshot. This qualifies the C6 ownership test gate for this candidate only; C6.1’s full caller audit, streaming/revocation and Python rollback gates and G-core remain separate and are not claimed complete.

**Auth-time boundary verification (2026-12-18):** focused checks on `controller-migration/auth-time-context` pass: `sessions_create_enforces_contract_and_single_authority`, `replacement_session_does_not_inherit_authentication_time`, `local_password_session_does_not_synthesize_authentication_time`, `browser_session::tests` (3), `api::tests::local_login_sessions`, `edge_forward_reaches_the_node_and_never_relays_401` (includes authenticated-time propagation, spoofed header and omission), and `abi_1_4_edge_features`. On `controller-migration/r-identity-services`, `oidc::tests::max_age_requires_fresh_forwarded_authentication_time` and `federation::tests::claims` pass. `oidc_provider_subject_link_eddsa` fails before callback execution: its fixture rejects the manifest's `credential` route field (`unknown field credential`) because the candidate bundles a stale capability schema. Provider-to-edge integration, reauthentication/refresh/restore lifecycle and G-core remain unverified and open.

**C1 GE12 recipient-target check (2026-12-17):** the Rust user CRUD integration
trace contrasts two principals against the same target: the admin reads the
created user's record (200), while a separate read/write member principal is
refused by the admin-scope gate (403, `insufficient_scope`) and receives no
user fields. This is a read endpoint; no receiver-side effect applies, so this
is authorization/response evidence only, not a write-effect claim. The
reversal criterion is a non-admin receiving 200 or target-user fields. Verified
by `cargo test --offline -p ozma-controller-auth
login_and_user_crud_with_d3_and_d6` (1 passed). This strengthens C1 route
principal evidence; it does not close the C1 append audit, credential-forward
routes, C6, or G-core.
  client path is unchanged. C6.1
  is complete. An earlier C6.1-only run reported 532 pass, 8 refusals and 59
  replacements; it is superseded by the final integrated C6 ownership gate
  below (496 passed, 37 expected refusals, 67 replaced, zero failures).
  Active-transfer revocation passed. An isolated whole-product
  Python rollback in a private network namespace also passed `/health`,
  registration/list token secrecy, registered bearer use on the node proxy,
  and mode-0600 token-store persistence. These results close C6.1 only, not
  G-core. The source scan now classifies shared node-header sites as
  core-adapted or rollback-only,
   confirms token-management routes are Rust-reserved and documents the
   separate clipboard principal path. `cargo check -p ozma-controller` passes
   at core minor 6 after removing a stale dispatcher flag; Python syntax and
   contract JSON parsing pass. The final integrated C6 result is recorded
   above. Follow-up C6.1 commits: `5c05c89a0` (registered host contract and snapshot
  removal), `a83c1f591`/`5bdc57ab3` (remove capability fallback-token sources),
  `c788f0404` (HLS gateway), `8a3911933`/`b19e73464` (registered-node
  hardware-parity gateway and ambiguity rejection), `fb5e5b0ee` (static caller
  audit), and `791d28e2e` (warning-free Rust check).
  Commit `de84d3b67` applies the per-node authorization check to capability
  hardware-parity gateway calls. `python3 -m py_compile` for the changed API
  modules and `git diff --check` pass.
  Follow-up review found the same authority-boundary issue on path-addressed
  node proxy routes: route-level read/write scopes alone could expose the
  gateway's broader node authority. Capability-mode `_require_scope` now
  applies the existing node `use` grant to every request with a `node_id` path
  parameter before its handler can call the gateway; body-addressed
  hardware-parity targets use their explicit authorization callback. The
  guard is inactive in direct-Python rollback. Commit `23ff84f7b` records the
  shared guard. Regression coverage in `aacaad137` denies an ungranted caller
  before gateway dispatch and allows a `use` share. The full node-proxy suite
  passes (422 tests), focused hardware-parity coverage passes (6 tests), and
  direct token/API-governance coverage passes (40 tests). The node token-mirror
  gate passes. These checks verify the authorization and rollback changes;
  the full C6 suite and cutover gate are still outstanding.
  The C6.1 branch now includes the B1.2 ABI 1.4 host series (`ce83eaa8f`…
  `0361e2029`) and request-bound serial/video/MJPEG edge forwarding
  (`771ca387e`). The capability host vectors, B5 suites, revision 4–7 tests,
  C7 conformance, legacy manifest tests and 420 node-proxy tests pass there.
  A caller audit also fixed a remote-screenshot error path that could fall
  back to Python's node-token mirror after core gateway failure
  (`486e67acd`); focused success and failure cases pass.
  The core registry shim scrubs `NodeInfo.api_token` (`9af4c2879`); the
  capability worker now disables token-file loading and mutation, and no
  longer reconstructs node bearer headers (`e0d0c2ff3`). Node principals use
  the request context and component-update credentials retain their separate
  route credential path. The `CoreIdentityShim` script passes, core-auth
  integration passes, and 54 targeted Python rollback/component-credential
  tests pass.

  **Historical resume checkpoint (2026-12-16; superseded 2026-12-17):** C6.1
  is committed on `controller-migration/c6-1-node-gateway` as `16a74b031`
  (`test(controller): restore C6 ownership gate`). It keeps the Rust core as
  the state owner, runs the Python suite in the legacy capability, refuses
  Python writes to core-owned token files, and compares the core run with the
  saved base results. A first full run exposed that synchronous Python
  `TestClient` calls execute on a different asyncio loop from the legacy
  capability session. The test adapter now bridges core calls and refreshes
  onto the session loop; focused proxy and mesh-CA gate runs pass.

  The last completed full gate run was
  `/tmp/ozma-c61-c6-gate-recheck2/report.md`: 520 pass, 8 refused, 46 replaced,
  and 11 unclassified failures. Most remaining failures exercise in-process
  Python mocks for streaming paths now returned as Rust edge-forward markers;
  one RPA screenshot failure was a real `Content-Type` header compatibility
  bug and has a local fix awaiting a full rerun. The subsequent full C6 run in the integrated worktree completed with 496
passes, 37 expected refusals, 65 replaced outcomes, and one stale expectation
(`test_metrics_poller_sends_global_token`, which passed under the core because
the Python global token is intentionally cleared). The re-run with the cached base recorded two failures: the stale global-token
expectation and a codec fixture whose fake `/codec` endpoint returned a
generic success body. The expected-difference entry was removed and the fake
endpoint now returns the codec document. A subsequent full rerun exposed
missing node gateway adapters on AppState objects constructed by later test
modules. `c6_plugin.app_state_init` now attaches both adapters to every state,
filesystem was full (`tar: No space left on device`); it was not a gate result.
It was superseded by the successful full rerun on 2026-12-17 recorded above.
The base XML was taken from `/tmp/ozma-c61-c6-gate-full/base`.

  At pause, uncommitted C6.1 work in `/applications/data/projects/ozma-wt/ozma-c61`
  includes the test-loop bridge and core-token fixture adapter in
  `ozma-controller/gate/c6/c6_plugin.py`, corrected C6 expected-difference
  entries and endpoint-specific codec response fixture
  in `ozma-controller/gate/c6/c6-expected.json`, the AppState gateway adapter
  coverage in `ozma-controller/gate/c6/c6_plugin.py` and
  `test_c6_owner.py`, and API changes in
  `controller/api.py` for registered node URL validation and RPA screenshot
  error headers. Temporary diagnostic prints were removed. Review this diff
  before resuming the final gate. The latest additions after `recheck2`
  (RPA header fix and final replacement entries) have not been verified by a
  complete run.

  Resume by inspecting the C6.1 worktree diff, running
  `ozma-controller/gate/c6/run_c6_gate.sh` with the recorded environment and
  base XML directory, then reviewing each remaining failure against C7
  conformance and the Python rollback path. Update
  `ozma-controller/gate/C6.1-NODE-HTTP-INVENTORY.md` and this plan with the
  authoritative result. The full integrated C6 gate and the recorded rollback
  requirements now pass; see the 2026-12-17 result above. The main checkout is
  dirty with unrelated work; continue
  in the C6.1 worktree.

- C8 core mDNS gate **passed** on `controller-migration/c8-core-mdns`
  (`1cb2b0852` records the result; implementation `b8885e87a`). Private
  loopback multicast verified one signed core announcement, node feed,
  Python zeroconf verification, peer discovery, and legacy-mode rollback.
- `R-video-streams.impl` **passed** (`9398568f1`…`a0790a45d`): 51 routes, 10 methods, 196 of 214 fixture steps exact (18 classified), 68 denied cases, RTP receivers, RFB parsing fixed. `get_frame_ref`/`stream.get_snapshot` return single-use 30 s references on a new `media-http` data-plane lease; MJPEG answers `307` to signed URLs; node HLS/snapshot/screenshot are edge forwards. `ozma-media-probe` is untracked in the main checkout, so the NVENC rule sits behind `src/media_probe.rs` (requests sent to media Codex). **Legacy security findings:** stream routes read local files and write any path (S1, S2, high), ping option injection (S4), route URL passwords to read principals (S6): folded into FIX-LEGACY-2 (`stream_router.py` has someone's uncommitted edits). Open: S5 per-node permission (VS-NODE-PERMISSION), S7 edge forward keeps node `content-type` on HLS (EDGE-FORWARD-CTYPE, contract). Cut: switch to `ozma-media-probe`, manifest deltas into overrides, dashboard follows `307`s, `stream_routes.json` migration.
- `R-voice.impl` **passed** (`71ab304fd`…`c4d753a14`): all 6 routes (no rpc, events or manifest timers; the voice terminal modules run in a separate operator process outside the manifest and were reviewed, not ported). 112 of 126 fixture steps exact, 8 normalised (whisper offset fix), 6 classified; 9 denied cases. Legacy defects fixed: whisper.cpp never produced text (stdout parse, stray `false` arg); offsets ≤1000 ms left in ms; SQLite read lock after a malformed row. Findings: V1 any write principal records any PipeWire source and every read principal reads transcripts (kept; needs a session owner in the contract), V2 unbounded sessions (fixed, 8), V3 session-ID path traversal (fixed). Proposed contract deltas: VOICE-SECRET-LEASES (drop `seerr-api-key`/`jellyfin-token`), VOICE-MODELS, VOICE-PIPEWIRE, transcript owner. Cut: media serving delegated `media.acquisitions.list`, settings migration, shared SQLite store with the voice terminal, announce V1+V5 together.
- **All 24 Kiro-owned capability ports have passed R-x.impl;** media is media Codex's.
- C8 **passed** (see the C8 gate result above).
- A4.8 + GEN-10 in progress: contract deltas collected from the ports, plus a generic per-object permission primitive (user decision: voice transcripts get an owner with arbitrary, configurable grants).
- A6.1 queued: implement D2.1 in sdk-a5 crates (`ozma-crypto-suite` registry entries ML-DSA-87, LMS, XMSS, ML-KEM-1024, AES-256-GCM, SHA-384; policy dates and opt-in; `ozma-component-signing` LMS/XMSS) and the key store (AES-256-GCM sealing and SHA-384 digests under the `cnsa-2.0` profile). Needs A4.8.
- DLP (user decision): the `dlp-scan` lease has no default tree, so nothing is scanned until an admin chooses folders; incident context only for admins (Rust port via GEN-10, Python via FIX-LEGACY-2). The existing `controller/dlp_data/incidents.json` is left for the user. The security-filtering port's default must change at its refresh.
- REL-1.1-RC2 in progress (user approved): N1–N6, FIX-IOT, FIX-NETWORK, FIX-STORAGE onto local `release/1.1`; FIX-LEGACY-2 when done. Not pushed.
- `R-plugins.impl` **passed** (`d3ec40e9f`…`d87baf962`): the manifest has no routes; legacy never constructs `PluginManager`, so the port covers package inventory, the five share filters (compiled in, backend keys sealed in `plugins.share_backends`), and an adapter from legacy plugin manifests to signed third-party `python-process` capabilities (fixture plugin admitted under a trusted key and run on the sdk-b28 1.4 SDK). Replay 118 steps, 72 exact, 46 classified. Not ported: `media-router` (media builds its own), `ocelot-cognition` (to voice), dead `integrations/`. **Live legacy finding P7:** the Home Assistant long-lived token sits in the share grant's `resource_id`, which `GET /api/v1/shares` returns to grantees and read principals. Dormant-code findings P2–P13 fixed in the port. Needs: PLUG-SECRETS-METHODS, `proxied-service-backends` egress profile, core sharing change for P7 plus grant signals, workload backend verifying `artifact_sha256`. Cut: PLUG-DORMANT decision (move filters to network-services or drop the capability), PLUG-HOST-HOOKS.
- FIX-LEGACY-2 in progress on `fix/legacy-security-2`: plugins P7, msp-it portal XSS/SSRF/OTA `file://`/WireGuard keygen, storage leftovers, security-filtering dnsmasq injection, `conf_dir`/pid, HIBP key and PIN hash disclosure, block-list SSRF, DLP ReDoS.
- **GEN-9** **passed** against A4.7 (`2586ada`); A3 refreshed (`434842ec` → `f1c50218`, new module `gpu_order` assigned to video-streams). rpa-vision: video-streams `display_capture.get_frame_ref` and the `capture-media` lease (RV-FRAME-REF), topic `agent.approvals.status` (RV-APPROVAL-STATUS; mesh-connect subscribes when the queue moves), unused `models`/`vision-keys` leases and `secrets.open` removed. nodeView already had `vnc_host`, `vnc_port`, `machine_class`; recorded that C7 normalises `machine_class` to the four legacy classes while legacy mDNS keeps any value. plugins gets `settings` and `share-backend-keys` leases; input gets no secret lease (IN-SEAL-HANDLE: it seals only with the `sessions.get` handle, which the core does not issue yet). identity-services lists `identity.public_keys`; `users.authenticate` stays out (core allows remote-access and media only), conflict IDS-PORT-LOGIN. Media's `gpu_order` import is outside `ozma-media-probe`'s API, so media's generated manifest requires all of video-streams until media Codex extends the library. Unresolved 59 → 61.
- **GEN-8** **passed** against A4.7 (`2586ada`): optional browser session on identity-services' authorize/userinfo; remote-access, cameras, screens, home-iot (new admin grants routes), rpa-vision (`ocr.trigger` fields) and broadcast deltas taken into the contracts; each port's branch and commit recorded in the artifacts. Unresolved 59 → 59. Most ports now lag the contracts (GEN-6/7/8 fields), so every `R-x.cut` adds a port-refresh step: the port's manifest must equal the generated one apart from implementation fields. Was: remote-access `secrets.*` at core minor 4 and the `snapshot-media` lease; terminal `max_message_bytes` down to 1 MiB once the split ships; cameras `secrets.open/unseal/close` and the `media-dataplane` lease; screens `connect.authenticated` in mesh-connect and extra `execute_action` arguments in control-surfaces; A4.7 adoption.
- **GEN-7** **passed** (core minor 5): IDS-SESSION-OWNER applied (`/auth/login`, `/auth/logout`, `/auth/jwks` are core routes; `auth.browser_session` and `idp.validate_session` removed; `sessions.create`; sessions revoked before `user.deleted`), `oidc-id-token-v1` signing domain, `userView.email`, object-form settings keys, control-surfaces GPIO lease and OSC port range, ozma-drivers line-type issue. C1 must drop `/auth/userinfo` from its local login router. Unresolved 57 → 59. Snapshot `9786147ae`.
- **Precedence review** done in GEN-6: every capability checked; literal routes legacy never reached are declared dead by default with an owner issue each (VS-PRECEDENCE, RV-PRECEDENCE, CAM-PRECEDENCE, MSP-SAAS-PRECEDENCE); one cameras pair (`/cameras/whip/snapshot`) can't be declared dead and is proposed to follow A4 order.
- **GEN-6 / K-core.5** **passed** against A4.6 (`a7e1155`): `pass_typed` on nodes-proxy and video-streams forwards (NP-FORWARD-TYPED resolved), per-method fault codes (`scenario_node_offline`), core contract minor 4 (nodeView seat fields, `status.section` composition, `nodes.http` port selector, `nodes.update_audio_ports`, C4.1 methods, `sharing.peers`, `keys.backup_blob.*`), automation workflow-credential methods and node-agent principals, power-devices `go_to_preset` fix, mesh-connect `pairing.registration_response` and `submit_mic_measurement`. Decision C4-WIRE-NAMES: `secrets.*` use C4's names (`lease`, `sealed`); the one non-additive change, so callers need core minor 4 and the automation, observability and mesh-connect ports must switch names before their cut. Unresolved 54 → 57 (new precedence issues).
- **GEN-5 / K-core.4 (queued, A4.5 now landed):** nodes-proxy slow-route `timeout_ms` (40/65/85 s), `nodeView.last_seen_age_ms`, core `nodes.update_display_outputs`, nodes-proxy to ABI 1.2 with `forward` policies, `credential` on the four C1 routes, grid egress range, `set_cookie_insecure` for identity-services, contract minor 2 where used.
- Tiers 3 to 5: `K-x → L-x → S-x`, then `R-x.impl → R-x.cut` when staffed.
  `R-x.impl` may start at any time after `K-x`; the split is not a
  prerequisite for the port.

### Lane O: ozmad backend

| Node | Work | Depends on | Gate |
|---|---|---|---|
| O1 | `ozmad` workload backend in the capability host: submit process capabilities as service-dispatch records and observe them. | B4, A5, external: `ozmad` workload lifecycle qualified on the QEMU reference | Killed worker restarted by `ozmad`; `ozmad` restart re-adopts workers without duplicate start. |
| O2 | Map capability resources, settings, logs, seats and VM control to `ozmad` leases, settings broker, `ozma_log`, seat broker and hypervisor backend. | O1, C4 | Revoked lease stops the capability's access; controller never opens a QMP socket. |
| G-ozmad | ozmad integration gate. | O2, P3, at least one `S-x` or `R-x.cut` running as a process capability | Qualification items above pass on the QEMU reference. |

Lane O is independent of lanes C and D except for C4 and the final gate.

### Lane Z: retirement

| Node | Work | Depends on | Gate |
|---|---|---|---|
| Z1 | Remove the legacy controller from the default install. | G-core, `R-x.cut` for every capability | No route is served by the legacy capability. |
| Z2 | Delete `controller/`. The Python capability runtime (`ozma_capability`, B2) stays and remains covered by CI and the A4 vectors. | Z1, controller cutover audit equivalent to `phase4-cutover-audit.md` | Audit passes. |

### Graph

```mermaid
graph LR
  A1 --> A3
  A2 --> A3
  A3 --> K[K-x per capability]
  A4 --> K
  A4 --> B1
  A5 --> A6 --> B1
  A4 --> B2
  B1 --> B3
  B2 --> B3
  B1 --> B4
  A5 --> B4
  B1 --> B5
  A3 --> B5
  B3 --> C1
  B3 --> C2 --> C3
  B3 --> C4
  C1 --> C5
  C2 --> C5
  C4 --> C5
  C1 --> C6
  C3 --> C6
  C4 --> C6
  B5 --> C6
  C5 --> GC[G-core]
  C6 --> GC
  B4 --> GC
  K --> L[L-x]
  B5 --> L
  C6 --> L
  L --> S[S-x]
  B2 --> S
  B4 --> S
  K --> RI[R-x.impl]
  B1 --> RI
  RI --> RC[R-x.cut]
  GC --> RC
  B4 --> O1 --> O2 --> GO[G-ozmad]
  A3 --> P1
  B3 --> P1
  B4 --> P1
  P1 --> P2
  O1 --> P2
  P2 --> P3 --> GO
  P1 --> S
  P1 --> RC
  M0 --> KM[K-media]
  KV[K-video-streams] --> KM
  KM --> LMP[L-media-probe] --> RMC
  KM --> RMI[R-media.impl]
  B1 --> RMI
  RMI --> RMC[R-media.cut]
  GC --> RMC
  P1 --> RMC
  C4 --> O2
  RC --> Z1
  GC --> Z1
  Z1 --> Z2
```

### Critical path and parallelism

The original dependency chain was
`A4 → B1 → B3 → C2 → C3 → C6 → G-core → R-x.cut`.
Use the recorded gate results above before assigning work. C6 evidence alone
does not permit a capability cutover. The original parallel work split was:

- A1, A2, A4 and A5 could start together; B2 accompanied B1 and B4/B5 accompanied B3.
- Each contract needed A1, A2 and A4. Its isolated port also needed B1 and
  mocks for the declared dependencies. Check the [capability inventory](../capabilities/README.md)
  for the actual set instead of scheduling the original count of ports.
- Lane O depended on B4. C1, C2 and C4 could progress independently after B3.
  Reconcile outstanding state and ownership checks before `G-core`.

## Risks

| Risk | Mitigation |
|---|---|
| `api.py` handlers reach into many modules directly, so routes do not map cleanly to one capability. | A1 ownership map; resolve multi-owner paths into RPC calls before splitting. |
| Hidden coupling through `main.py` callbacks and shared module globals. | Turn each into a declared event or call; a capability that imports another capability's module fails its `S-x` gate. |
| State migration in lane C loses tokens or users. | Backup, reverse export, replay comparison; node tokens are re-registerable by design. |
| IPC overhead on hot routes (input, focus). | Input and focus are core or in-process Rust from the start; media never crosses capability IPC. |
| Two extension systems (`plugin_api.py`, `component_manager.py`) plus `ozma-component` plus ozmad portable apps. | One capability manifest (D2); adapters for old plugin manifests during transition. |
| Python controller is production during the whole migration. | Each DAG node is gated and reversible; default flips only after gates. |
| `ozmad` is not qualified when the controller needs it. | Share through the SDK; the core runs without `ozmad`. |

## Decisions

Decided:

- **D1** The Python capability runtime is kept after the port as a supported
  option for third-party capabilities. It is versioned with the capability
  contract and must pass the same conformance vectors as Rust.
- **D5** All capabilities are ported to Rust, Tiers 1 to 5 and in-tree
  plugins.

- **D2** Capability manifests extend the `ozma-component` manifest. Signing
  is crypto-agile: a manifest carries a signature set
  `[{algorithm, key_id, signature}]` using algorithm IDs from the SDK registry
  `org.ozma.crypto-suite/1`, and the verifier's `org.ozma.crypto-policy/1`
  decides which algorithms and how many signatures are required (any, all,
  threshold, hybrid-required). ML-DSA-65 is the default policy, not a fixed
  choice. The same agility applies to KEM, AEAD, hash, KDF and MAC use in
  shared SDK code.
  - **D2.1 (user decision, after checking NIST and NSA):** classical-only
    signature sets are deprecated now: accepted only with an explicit
    per-domain policy opt-in, with an audited warning; verifying old
    signatures is a separate `legacy_verify` setting. Classical is forbidden
    for code and firmware signing domains (component catalogs, OTA, plugin
    and capability artifacts) from 2031-01-01, following NSA CNSA 2.0
    (software and firmware signing exclusively CNSA 2.0 by 2030), and for all
    other domains from 2036-01-01, following NIST IR 8547 final (27 Oct 2026:
    deprecated after 2030, disallowed after 2035, every key size). Composite
    sets with an approved PQ part are not deprecated. Defaults stay ML-DSA-65
    and ChaCha20/XChaCha20-Poly1305. A `cnsa-2.0` profile (off by default)
    requires ML-DSA-87, LMS/XMSS or ML-DSA-87 for code and firmware,
    ML-KEM-1024, AES-256-GCM and SHA-384/512. Reason for "now": NSA's
    2 Dec 2026 advisory PP-26-4956 tells NSS owners to accelerate
    immediately, citing privately disclosed cryptanalytic discoveries as well
    as quantum risk. Spec in A4.8; crate implementation in A6.1.
- **D3** Shared contracts and crates live in the SDK (`sdk/rust`, `sdk/spec`).
- **D4** Licences are not a constraint; both repos have one owner.

No decisions are open.

**Integrated auth-time owner-to-edge proof (2026-12-18, local):** checkpoint `1d02e260c47d2ebe243850690cf145a86e4e2643` on `controller-migration/auth-time-integrated` advertises host ABI 1.5 and adds a core-to-edge regression. It creates a session through the real `ControllerCore` `sessions.create` dispatcher as `identity-services`, confirms stored auth time, then authenticates the returned cookie through `CoreSessions` and verifies ABI 1.5 context delivers the exact timestamp. It also checks a `viewer` caller is denied without increasing active-session count, a forged request header cannot alter the timestamp, and omitted evidence remains absent at the edge. Verification after the final edits: `CARGO_BUILD_JOBS=1 cargo check -p ozma-controller -p ozma-controller-auth`; `cargo test -p ozma-controller --test int2_edge_forward` (1); `cargo test -p ozma-controller --test c7_conformance` (1); `cargo test -p ozma-controller --test core_config` (2); `cargo test -p ozma-capability --test host_r5 abi_1_5_edge_features` (1); `cargo test -p ozma-capability --lib authenticated_at_tests` (1); and `git diff --check` all passed. The test's caller is a constructed `CoreCall`, not identity-services federation; real process callback to the core RPC, cookie path, reauthentication/refresh lifecycle and G-core remain open. No SDK pin, cutover, merge or release change.

**Auth API test-target repair (2026-12-18, local):** local checkpoint `a2be5fcb621796641026f4f28eb8e75be7495101` on `controller-migration/auth-time-integrated`. Removed stale auth-crate tests for routes now core-owned, retained current user lifecycle and login/session coverage, fixed a stale expiring timestamp fixture, and updated controller integration assertions to current state ownership, node-token persistence, and wire serialization. No production logic changed. `CARGO_BUILD_JOBS=1 cargo test -p ozma-controller-auth` passed (42 tests); `cargo test -p ozma-controller --test core_auth` (1) and `... --test int2_edge_forward` (1) passed; `git diff --check` passed. This resolves the auth crate test-target compile drift only; controller lib-test helper-boundary and identity ABI/federation runtime alignment remain separate. No cutover, release, merge, publish or pin change.

**Auth-time production-manifest admission comparison (2026-12-18, local only):** the unchanged identity production manifest (`identity-services`, ABI 1.4, requires core minor 7, route fields `credential` and optional `browser_session`) is admitted by the integrated candidate's `ozma-capability::ManifestDocument` parser. A direct parser probe against the identity branch's bundled ABI 1.1 crate rejects the same manifest at the `credential` route field; the test-only adapter had been hiding this concrete bundled-parser gap. In an isolated identity-services copy linked to the integrated capability crate, with test-only route-field stripping removed and fixture policy populated with `credential_routes` (`auth.token.public`, `auth.userinfo.public`) and `browser_session_optional` (`auth.authorize.public`, `auth.userinfo.public`), the signed-provider callback, verified-email link callback, and production-manifest contract test passed. These callbacks still use `MockCore`, not integrated `sessions.create`, cookie issuance/lookup or ABI context forwarding. The complete aligned-copy identity suite also retained 4 legacy behavior failures asserting removed `auth.browser_session` registration / in-capability login and validation (`session_ttl_and_settings_override`, `validate_session_contract`, `login_rate_limit_and_user_lookup`, `as_a_process`); 24 unit tests and 3 behavior tests passed. The identity candidate therefore is not aligned in the real branch and is not runtime-integrable: its branch starts from the ABI 1.1 B1-1 host ancestry while the integrated core's parser/auth-time ABI changes are candidate-local. The previously observed integrated startup compile drift has since been repaired and checkpointed locally at `474284bb51ccda32f0fa60a311a17040279f8b41`: the obsolete `CoreParts` field was removed, deployment `host_routes` parsing/forwarding restored, and stale C7 auth-state fixture fields removed. Production `cargo check -p ozma-controller -p ozma-controller-auth`, core-config (2), C7 conformance (1), node edge-forward (1), ABI 1.5 edge (1), auth-time context (1), and `git diff --check` passed. Auth crate lib tests still fail to compile on inherited stale `api.rs` fixtures/helpers; controller lib tests cannot access the auth dependency's `#[cfg(test)]` helpers. See `/var/tmp/controller-migration-auth-time-integration-20261218.md` for exact results and blockers. Port/rebase that ABI line and add the actual local-policy entries before process admission and core edge callback qualification. Evidence/checkpoint note: `/var/tmp/controller-migration-auth-time-integration-20261218.md`; integrated local SHA `fcec17b9cc6f56a18ba657c4c5f90fe96d424c99`, identity local SHA `c623481dcc3c3f5e3565ee0b58a1e84085af95a9`. No SDK pin, merge or cutover change.

**Authenticated-time callback and ABI alignment checkpoint (2026-12-18, local candidates):** the integrated host's ABI 1.5 session context path passes `CARGO_BUILD_JOBS=1 cargo test -p ozma-capability --lib authenticated_at_tests` (1) and `cargo test -p ozma-capability --test host_r5 abi_1_5_edge_features` (1), covering trusted session lookup, omitted evidence, spoofed timestamp header, and ABI 1.4 omission. `cargo check -p ozma-capability --lib` passes on the integrated capability source. On `controller-migration/auth-time-identity`, the bundled capability crate is an ABI 1.1 base; local auth-time context/wire support and tests were added. `cargo check` passes on the identity-services workspace. Its production manifest contains ABI 1.2 `credential` and ABI 1.4 `browser_session` route fields rejected by that parser, so callback tests use a legacy-only adapter stripping those fields and a mock host at ABI 1.5/core minor 7. Signed-provider callback, missing-provider-time callback, claim conversion, max-age policy and manifest assertions pass (each 1 test); these exercise only `MockCore::sessions.create`, not integrated core storage/edge. The full identity crate `cargo test` has 4 behaviour test failures asserting removed `auth.browser_session` registration and in-capability login/session validation; 3 behaviour tests pass. The integrated Rust auth/controller test builds also retain the previously recorded compile blockers. Production manifest admission, provider callback → integrated core session creation → cookie lookup → ABI context continuity, reauthentication/refresh/restore and cutover remain unqualified. SDK pin unchanged. No unrelated build repairs or G-core claim.

**Local password-login evidence regression (2026-12-18):** the Rust auth test now asserts a failed password login leaves the session store empty before a subsequent successful login. `CARGO_BUILD_JOBS=1 cargo test -p ozma-controller-auth local_login_sessions` passed after the change; `rustfmt --check --edition 2021 ozma-controller-auth/src/api.rs` and `git diff --check` passed. This confirms failed credential verification cannot create local session/auth-time evidence in the tested handler path; it does not qualify federated login lifecycle or G-core.

**Auth-time session owner qualification (2026-12-18):** the core rejects `sessions.create` from a non-allow-listed capability before creating a session; the regression checks both `denied` and unchanged active-session count. The focused core-edge integration confirms session evidence is forwarded unchanged, forged headers do not override it, and evidence-free/replacement sessions omit it. ABI 1.4 host projection compatibility also passes. Commands: `CARGO_BUILD_JOBS=1 cargo test -p ozma-controller --test int2_edge_forward`; `CARGO_BUILD_JOBS=1 cargo test -p ozma-controller-auth sessions_create_enforces_contract_and_single_authority`; `CARGO_BUILD_JOBS=1 cargo test -p ozma-capability --test host_r5 abi_1_4_edge_features` (all pass). The separate identity-services candidate has provider conversion and federated-session argument tests, but its bundled capability host is ABI 1.1 and the Rust port is not integrated with this core candidate; no end-to-end federation-to-edge or reauthentication/refresh/rotation qualification is claimed. Local work only; no cutover, publish, merge, tags or pin changes.
