# Ozma project plan

**Using this plan:** work-package identifiers below remain the scheduling reference. The dated release and integration rows describe different source trees. Read the SDK gitlink at the revision being built, then use the [alpha checklist](alpha-integration-review.md) and [execution record](plan-execution-status.md). The Python controller remains the normal entry point. The [controller migration](controller-capability-migration-plan.md) has separate acceptance criteria.

**Planning baseline: 2026-12-08.** This is the active implementation roadmap for
Ozma. Use the [work packages](#work-packages) to choose and sequence work, the
[SDK adoption map](#sdk-adoption-map) to find contracts that still lack a runtime
consumer, and the [plan archive](archive/plans/README.md) for detailed prior
requirements and decisions. The [architecture](architecture.md), specifications,
provider matrices, and acceptance reports remain reference material.

## December 12 implementation priorities

Use the [alpha integration checklist](alpha-integration-review.md) to scope
changes within the existing milestones. At `1d7665c`, #161 had merged and
the runtime selected SDK `549db9b`. The December 8 table below records the
earlier baseline. See [local evidence](plan-execution-status.md#december-12-integration-review).

1. **R1/M0** — distinguish the checked-out SDK commit from its VERSION and
   put active routing, browser and provider discovery tests in required CI.
2. **F1/F2/M1** — prove a normal Setup session through receiver and target
   effects. Exercise retry across controller restart and worker boundaries.
3. **S3/P4** — test scoped catalog and receiver format selection independently
   before joining them. Fix FFmpeg inventory compatibility and bound catalog
   scans and searches. Keep the existing S1 and presentation prerequisites.
4. **W2/D2/I1** — run the two-host Dashboard and one scoped provider
   observation as independent demonstrations. Preserve per-provider gates.

## Starting point and rules

| Baseline | What to count |
|---|---|
| [Ozma `main` at `3969e988a`](https://github.com/ozmalabs/ozma/tree/3969e988afc4b21a97ff15249486edd9006317f7) | Released-reference baseline uses SDK `v0.1.0-dev.11`. Rust is the node runtime; the Python controller still serves the normal product paths. Use the [parity matrix](parity-matrix.md) and [cutover audit](phase4-cutover-audit.md) for release-specific evidence. |
| [Ozma integration #161](https://github.com/ozmalabs/ozma/pull/161) | Tested against SDK `v0.1.0-dev.12`: Setup sink acknowledgement, offline and presentation checks, experimental flow evidence, scoped Home Assistant output, local incident store, BeagleBone preflight, and CAN compatibility. This is the execution baseline once merged; check the PR for current merge/CI state. |
| [SDK `main` at `5a99252`](https://github.com/ozmalabs/ozma-sdk/tree/5a99252da31e8d0be9aaa2a19b164635be9a4349/spec) | SDK #41 is merged. Latest tag at this baseline is `v0.1.0-dev.12`; the `dev.13` snapshot is unreleased. Main contains additional contracts and test oracles, including OzmaFS, repository context, BPF frame mapping, Setup/app identity, HTTP, Control, HA, incident, MQTT, Network flow evidence, and spatial sampling. |

- Keep hardware target wiring permanent: switching changes routing and focus,
  never USB attachment. Preserve application instance state across presentation
  moves. Workload migration is a separate admitted operation.
- Keep desired state, observations, admission, acknowledgements, and verified
  effects separate. Missing, stale, denied, and unsupported are distinct. The
  resource owner controls admission; an observed route or inferred plan grants
  nothing. Guard each disclosure, actuator and transfer independently.
- SDK owns portable semantics and encodings. Ozma owns runtime integration;
  platform and hosted teams own their providers (including OzmaOS, TinyNode,
  Connect/cloud-controller, Ozagia and the sites). Publish SDK changes through a
  reviewed tag and downstream pin; use unreleased commits in test worktrees.
- Evidence levels: **draft**, **fixture**, **isolated live**, **named target**,
  then **release-qualified**. Record exact revision, entry point, operation,
  authority, environment, expected result, and residual. A profile can have
  different levels by operation and provider; no inferred product-wide parity.

## Delivery milestones

Milestones are dependency gates, not dates. Advance independent features as soon
as their own prerequisites are met; a lab or partner dependency need not stall
fixture work or unrelated releases.

| Gate | Demonstrable outcome | Work that can start in parallel |
|---|---|---|
| **M0 — Clean baseline** | Land the runtime integration, record exact SDK/runtime refs, verify old documents and signed artifacts, and reproduce CI from a clean checkout. Establish runtime support/evidence ownership and identify lab targets. | Read-only provider inventory, SDK fixture adoption, device and render build preflights. |
| **M1 — Core alpha** | Normal desktop Setup carries a reviewed candidate through node consent to decoded picture and target-observed input; preview has no control. Show residuals on change or denial. Run bidirectional app-window handoff, scoped offline peer recovery and approved legacy clients. | Read-only Network IR, HA and device observations; public HTTP client generation; one isolated storage/provider proof. |
| **M2 — Deployable fabric slices** | Qualify named managed nodes and endpoints, a scoped provider/automation workflow with readback, one portable app on two hosts, and one end-to-end storage and media path. Ship only separately verified profiles. | Windows/Android/multiseat, device characterization, readers for network/storage/catalogs, release packaging. |
| **M3 — Managed operations** | Add approved, journaled and fenced changes: network cutover, device/host operations, service placement, storage writes, workload movement, and incident paging. Qualify restart, revocation, uncertain effects and recovery independently for each provider. | Cross-platform support, spatial calibration, protocol/provider interoperability, directory and vault interoperability. |
| **M4 — Breadth and parity** | Grow measured coverage across hardware, ecosystems, display types, storage/media models and optional domains. Report coverage against pinned inventories and workload matrices. | Further profiles can move independently from draft to qualified; no whole-fabric or vendor-wide claim from a single vertical slice. |

## Work packages

The [TV and smart display implementation plan](appliance-endpoints-plan.md)
joins D1, P1/P3/P4, F5 and W1 on two named endpoints. Its tests contribute
evidence to the packages below; each package retains its own prerequisites.

Use the IDs below in PRs and lab reports. Dependencies apply to the listed
acceptance outcome; scaffolding and fixture preparation can start earlier.
The archive cross-references prior task IDs such as C1–C7, N0–N6 and D0–D4.
The checks below each table link to proposed work in the individual plans.
Use the package dependencies here for sequencing. Keep observed results in
[execution status](plan-execution-status.md) or the named acceptance report.

### R — SDK adoption and releases

| ID | Delivery and verification | Depends on |
|---|---|---|
| **R1 Baseline and adoption** | Reconcile the merged #161 evidence and released `dev.12` baseline with the later `549db9b` gitlink and actual runtime CI, and inventory producers/consumers using SDK main. Prepare the next tag with full historical Protobuf checks, registry and schema resolution, round-trip fidelity, codegen/package checks (Rust, Python, TS and other shipped bindings), and signed-artifact tests. Test explicit/legacy HAL CAN, display sandbox, Git errors, bootstrap selector and peer compatibility before advancing the gitlink. | Entry work; delivers M0 |
| **R2 Public contracts** | Adopt the pinned controller OpenAPI projection in one external client first; keep FastAPI generation canonical and reconcile mobile DTO/codegen drift. Cover auth, errors, and response shapes before adding public operations. Preserve the node HTTP, JSON Hello and negotiated Protobuf compatibility paths. | R1 for released adoption |
| **R3 Ship and document** | Verify packages/install/upgrade/rollback, CI by OS/arch and supported providers, and migration notes. Publish the qualified scope to `ozma.sh` and the pinned SDK reference to `ozma.dev`; verify independent `connect.ozma.sh` routing and actual download links. Track runtime and SDK versions separately. | Applicable platform and feature gates |

#### Release and contract checks

[SDK consumers](sdk-implementation-completion-plan.md#r1r2--prove-each-consumer-against-two-sdk-revisions),
[reference inventory](sdk-reference-standard-plan.md#r1-f1-f4--publish-a-reproducible-contract-inventory),
[Protobuf compatibility](protobuf-core-plan.md#r1r2-n1-p1--test-the-negotiated-wire-boundary) and
[cutover](rust-reconciliation-plan.md#d4-p3-r3--qualify-cutover-per-operation).

For R3, rehearse a clean install, an upgrade from the last supported version and a
rollback using the same published artifacts. Check site download digests and
generated client versions. Preserve separate evidence for each OS and
architecture.

### F — Fabric graph, policy, routing and sessions

| ID | Delivery and verification | Depends on |
|---|---|---|
| **F1 Graph and evidence** | Unify scoped resources, incarnations, attachments and directional ports across discovery, device, host, network and storage providers. Add mesh observation ownership, timestamps, coverage, reconnect and revocation. Verify compound devices, conflicting model claims and stale authority; keep device templates, current bindings and measured capacity distinct. | M0; SDK reference/Infrastructure/Control |
| **F2 Setup and routing** | Join native Setup plan, current target/capability, consent, selected route and trusted effect observers. First verify direct KVMA including audio requirements where selected; then qualify one alternate route and failure recovery. Implement deterministic native intent, ranked admissible candidates, timing/clock/format constraints, pipeline warmth and explained residuals. Compare graph-native traces across implementations; treat external interpretation as a proposal. | F1; SDK C1 and signal routing |
| **F3 App handoff and peer authority** | Join app instance/window to native scene, browser/video and interaction bindings. Test two instances, preview, stale ownership, local consent, focus release, failed preparation, reconnect and partition with coordinator unavailable. Qualify timing and physical USB separately. Extend to distributed affinity, bounded offline authority, service and data composition without assuming global consistency. | F1, F2; P1 |
| **F4 Control and trust** | Use scoped access, boot integrity and security lifecycle for authorization, audience/retention, policy revisions, vault-backed grants and recovery. Start with existing local authorities. Prove stale decisions fail, authorized recovery stays possible, and a private share cannot fall back to an unauthorized sink. Bring signed operational and durable receipts through real node, controller, provider and offline paths. | F1; integrate named vaults after S2 |
| **F5 Intent, attention and automation** | Persist occurrences, timers, cancellation, retry and outcome reporting. Exercise one deadline-guarded workflow and one alert with recipient policy, expiry and recovery. Keep observation, delivery, consent, approval and action independent; qualify external proposals before any admission. | F1, F4; I1/I2 for providers |

#### Session and policy checks

[Core traces](core-build-integration-plan.md#f1f3--trace-one-session-through-the-real-entry-point),
[Setup UI](gui-configuration-alpha-plan.md#f2-p3--make-unresolved-effects-visible),
[scene transfer](remote-scene-integration.md#p1-and-f3-acceptance-for-browser-publication),
[trust changes](crypto-inventory.md#f4-and-r3-compatibility-exercise) and
[scheduled occurrences](temporal-intents.md#f5-occurrence-and-attention-exercise).

Replay one authority change across the graph, admitted session and a queued
action. Require each consumer to invalidate stale state independently. Record
propagation latency and any effect already committed.

### N — Transport, network and Connect

| ID | Delivery and verification | Depends on |
|---|---|---|
| **N1 Session transports and remote access** | Qualify userspace QUIC/WebTransport, TURN/relay, hybrid no-downgrade policy, rekey/rotation and local/remote fallback across supported clients. Complete Connect device/account flow, protected persistence, Linux onboarding, external station and gateway/relay qualification. Compare QUIC and HTTPS/2 fallback only where allowed. | M0, F4 for production grants |
| **N2 Network read-only** | Join Linux and RouterOS scoped inventories with real enforcement and flow evidence in the controller. Record known path and lab revisions, unknown fields, partial reads and management dependency. Expand read-only to UniFi, Windows, D-Link, OpenWrt and pfSense one named operation at a time; qualify NetworkDeviceSpec applicability and deviations. | F1, existing N3 replay and Linux lab |
| **N3 Network change control** | Finish provider journal and reconciliation using fakes, then qualify Linux and RouterOS separately with inspection, approval, management reachability, rollback, and readback. Retain operator recovery, no silent blind writes, and compatibility with existing IoT/router and DNS/DHCP/Wi-Fi paths. | N2, F4 |
| **N4 Transport graph and codecs** | Exercise carrier-independent mapping bootstrap on a named non-IP or alternate carrier, then one reference BPF codec with exact carrier-octet vectors, flow/resource bounds, descriptor provenance and rollback. Qualify kernel QUIC separately from the userspace default on supported OzmaOS hosts. | N1, F1; matching SDK selector, ABI and provider support |

#### Carrier and network checks

[Connect transitions](connect-remote-access-integration-plan.md#n1-r3--qualify-transitions-between-local-and-remote-access),
[network changes](network-build-integration-plan.md#n2n3--advance-from-inventory-to-one-reversible-change) and
[provider fixtures](network-provider-testability-plan.md#n2n3--reuse-the-same-provider-cases-at-three-evidence-levels).

For N4, replay the same mapping through a reference carrier and a second adapter.
Compare exact octets and decoded outcomes, reject unsupported selectors and verify
resource cleanup after interruption. Benchmark CPU, copies and memory per flow
before adopting another codec.

### D — Devices, firmware, and host management

| ID | Delivery and verification | Depends on |
|---|---|---|
| **D1 Device platform** | Extend catalog/device characterization, connector geometry, adoption paths, host inventory and graph projection. Qualify real standard keyboard/mouse, a compound dock and one Device IR peripheral. Cover model/revision uncertainty, storage and controllers, chassis, power/thermal and legacy telemetry such as AIDA64 only at measured coverage. | F1 |
| **D2 Device IR and firmware** | Maintain ESPHome compatibility, discovery/bridge and admitted actions. Execute named Device IR packages across applicable host buses (GPIO, I²C/SPI, UART, CAN, OneWire, ADC/IIO and platform control). Use native import/round-trip and hardware transcript evidence; complete the BeagleBone ADC board run, then MCU scheduling/budget, programming, OTA rollback and recovery per target. | D1, R1; authorized fixtures/boards for named evidence |
| **D3 Host software and management** | Read Steam, Microsoft Store, dpkg/winget and other native sources with provenance and no duplicate inventory. Qualify one provider update and one approval-targeted management operation, then tenant policy, capture, compliance and rollback. Keep licensed/vendor redistribution and management parity separate. | F1, F4; W1 for governed operations |
| **D4 Node distribution and cutover** | Qualify signed component delivery, activation, rollback, offline trust and recovery. Exercise installer/systemd/container, desktop, VM and hardware node equivalents on supported platforms. Keep Python node/softnode/agent rollback until the audit passes; handle Python controller replacement as a separate parity and migration program. | R1, D2, N1, P3; release audit |

#### Hardware and deployment checks

[Hardware inventory](host-hardware-capability-plan.md#d1-x1--qualify-hardware-inventory-by-field),
[Device IR](device-ir-build-plan.md#d1d2--bound-execution-from-descriptor-to-physical-observation),
[ESPHome](device-ir-esphome-execution-plan.md#d2-i1--preserve-identity-across-native-and-bridged-observations),
[software sources](software-source-management-plan.md#d3-w1--make-inventory-refresh-cheap-and-reversible) and
[component distribution](node-component-distribution-plan.md#d4-r3--exercise-interrupted-activation-and-rollback).

Carry board revision, package digest and provider identity from discovery through
activation. Repeat with an incompatible replacement and verify that cached
capabilities are discarded. Retain the last working deployment and test recovery
independently.

### P — Presentation, clients and peripherals

| ID | Delivery and verification | Depends on |
|---|---|---|
| **P1 Display and authoring** | Qualify lossless Widget/Display/Remote UI IR, delta/resource recovery, local package/library/assets/fonts and signed distribution, native and browser renderers, importers, scene/video fallback, and interactions. Cover SBC/e-ink, MCU, Stream Deck, MIDI/OSC and RGB as separate endpoints; verify same-window state, accessibility and action semantics. | F1; run alongside F2/F3 |
| **P2 Spatial and physical presentation** | Connect field and emitter geometry to a real renderer; qualify frame resolution, world evidence, calibration, discovery, device limits, sampling, distributed ownership and expiry. Use heterogeneous outputs (keyboard, strip, projector/display or spatial emitters) and record physical measurements. | D1, P1, F4; wider models follow in X1 |
| **P3 Platform and input breadth** | Integrate setup/tray and camera/media on desktop, native client/web, and Android/mobile. Qualify mobile enrollment/cert renewal, WireGuard, fleet controls/approvals, KVM and release packaging. Exercise Linux/Windows seats, per-seat audio/input, display/IDD/DRM and supported macOS paths; add USB display sink, UVC, raw link, UAC2 and USB/IP where supported. Prove seat separation and hardware USB permanence. | F2, N1; per-OS/device gates |
| **P4 Media and audio routing** | Qualify codec/display/media format selection and representation changes, AV clocks, audio Plumbs, playback/mic routing, Windows audio default behavior, multichannel/monitor/mix, spatial/room processing and independent protocol paths. Prove timing and effect at receiver, with consent and cleanup. | F2, P1; S3 for catalog playback |

#### Client and presentation checks

[Beauty, responsiveness and engagement across endpoints](interaction-design.md),
[Mesh interaction policy across surfaces](mesh-hci.md),
[Display authoring](display-platform-execution-plan.md#p1-p4-w2--compare-rendering-and-actions-across-clients),
[remote UI](remote-ui-ir-plan.md#p1-f3--restore-scenes-and-interaction-independently),
[spatial calibration](spatial-environment-execution-plan.md#p2-x1--measure-the-entire-calibration-chain),
[Android](android-app-plan.md#p3-n1--recover-a-mobile-session-across-lifecycle-changes),
[multi-seat](multi-seat-plan.md#p3-d4--recover-a-seat-without-disturbing-its-neighbor),
[Rust supervision](multiseat-rust.md#p3-supervision-and-reconciliation-exercise),
[USB video](usb-video-plan.md#p3p4--measure-each-usb-presentation-mode-separately),
[Windows audio](routing/windows-audio-implementation-plan.md#p4--validate-default-changes-and-process-identity) and
[node parity](node-hermes-parity.md#d4-p1-p3p4--compare-user-outcomes-by-target).

Use one synthetic scene, action and timestamped signal across the client matrix.
Compare observed effects, accessibility and recovery per target. Publish resource
costs and gaps independently for constrained displays, native clients and
browsers.

### S — Storage, data, documents and continuity

| ID | Delivery and verification | Depends on |
|---|---|---|
| **S1 OzmaFS and mesh storage** | Start with a read-only native filesystem/Git provider on an isolated host: immutable vs following open, stable locators, search/cursors, watch gaps and revocation. Qualify HTTP/S resources, then object/database and other native graph views. Reuse mesh sync where appropriate for causal versions, rename/move, Merkle inventory, hydration/CAS and local index; test real multi-peer durability and private metadata handling. | F1, F4; SDK OzmaFS/Storage IR/Storage Graph |
| **S2 Scoped writes, directory and vault** | Prove a real provider with explicit write authority, fencing, conflicts, interruption and recovery; test snapshot export, restore and disposal. Qualify pinned directory reads, Graph/LDIF fidelity and a named vault provider with lock/rotation, release modes and key advisories. Expand to optional corporate/tenant imports only with authority and fidelity evidence. | S1, F4 core decisions |
| **S3 Document and Media IR** | Start one lossless native structured document codec and one media provider; preserve native fields/anchors while exposing bounded semantic projections. Add scoped search for albums/libraries, previews, captured signals, now-playing and compatible format offers; qualify playback handoff without widening audience. Expand codecs, 2D/3D and site/asset bindings independently. | S1, P1; P4 for playback |

#### Storage and document checks

[Mesh synchronization](mesh-sync-plan.md#s1s2--avoid-full-tree-work-on-unchanged-folders),
[observation recovery](mesh-observation-store.md#s1-and-s2-bounded-recovery-exercise) and
[media delivery](media-fulfilment-plan.md).

For S2, restore a disposable directory snapshot with a revoked reader and rotated
vault key. Verify current scope on restore. For S3, edit one structured document
with an unknown field and anchored comment. Round-trip through the native codec,
compare untouched content and surface conflicting concurrent edits before
publication.

### W — Services, applications and terminals

**December 17 · W3/P2 companion:** the SDK review branch
`review/contract-coherence` carries `spec/prose/profiles/world-graph.md`,
`docs/world-workspace-plan.md` and `docs/world-workspace-research.md`.
Run TR1–TR3 against a conventional terminal first; join WG1–WG3 to
[Physical IR](physical-ir.md) and PW1–PW4 to [app continuity](apps-architecture.md).
Start with the Queen spare-memory scenario and the workshop desk terminal.
These are additional qualification targets, not a change to the SDK pin.

| ID | Delivery and verification | Depends on |
|---|---|---|
| **W1 Service contracts and dispatch** | Import one native service end-to-end (systemd socket activation first), prove round-trip and supported cross-binding operations; publish a scoped service catalog, dispatch, adoption and verified resource leasing. Then exercise GPU wake/thaw placement, partial effect and release; qualify managed workload movement with generation-safe handoff, rollback and no duplicate owner. | F1, F4, D1; S2 before moving persistent state |
| **W2 Portable apps** | Connect authoring/package validation to installation and execution on two hosts with isolated settings, quota, persistence, logs and capability grants. Test failure, retry, upgrades and cleanup at host boundaries; separate storage graph opens from private settings. | P1, W1, F4 |
| **W3 Terminal and repository-aware work** | Qualify one named terminal provider with independent logical session and presentation, resize/input/clipboard permissions and native round-trip. Add the pinned loopback Ozagia context client and scoped graph-only inference in a workflow that produces a reviewable proposal. Test deadline, repo identity, disclosure, stale grants and denial. | F3, F4; S1 for native Git data; F5 before automatic dispatch |

#### Services and application checks

[Dispatch lifetime](component-architecture.md#w1-dispatch-and-component-lifetime) and
[installation and terminal continuity](apps-architecture.md#w2-installation-and-w3-terminal-continuity).

Separate the service owner, app instance and terminal presentation in the same
fixture. Revoke only one presentation and prove the remaining session keeps its
authorized state. Measure time and bytes needed to reattach.

### I — Ecosystem integrations and operations

| ID | Delivery and verification | Depends on |
|---|---|---|
| **I1 Home Assistant, ESPHome and MQTT** | Ingest and persist scoped HA observations, qualify real registry identity/rename and denial, then admit one reversible action. Build the bounded MQTT lighting bridge with broker ACLs, retain/replay handling, independent reporting and effect readback. Qualify HA workflow migration, scenes/automations, restores and UI/history in named batches; keep the pinned resource inventory and per-provider coverage. | F1, F4, D2; F5 for automation |
| **I2 Incident and communication** | Attach the local direct-owner store to an authenticated observation and owner path; qualify one recipient-bound delivery adapter with restart and uncertain outcome handling. Add schedules, escalations, workflows, dashboards, incident history, communications and provider parity by named scenario; validate Teams/chat/voice/email or other adapters only on their qualified paths. | F4, F5; W1 for governed remediation |
| **I3 External integrations** | Track Connect, ecosystem plugins and provider-specific compatibility by supported revision rather than API presence. Expand media/library, cameras, power, local automation and external monitoring through the owning I/P/D work packages; record compatibility, packaging and rollback for each. | Corresponding provider work package |

#### Provider and operations checks

[Home Assistant coverage](home-assistant-mesh-coverage.md#i1-f5--prove-one-observation-and-one-reversible-scene),
[incident response](incident-response-parity.md#i2-f5--close-the-direct-owner-delivery-loop) and
[provider rollout](alpha-integration-review.md).

For I3, qualify one plugin revision against both the current and prior provider
versions. Interrupt an upgrade, restore the old adapter and verify subscription
cleanup and stable entity identity. Expand the compatibility matrix only for
combinations exercised.

### X — Optional domain expansion

| ID | Delivery and verification | Depends on |
|---|---|---|
| **X1 Physical, building and energy** | Version one scoped [physical/frame evidence](physical-ir.md) extension and qualify it with a measured layout. Add environment, [comfort/building](comfort-and-building-operations-review.md), thermal/power/capacity and [day-scale energy](day-scale-grid-model.md) constraints via bounded observations and named reversible scenarios. Establish evidence/authority before control. | F1, F4, D1, P2 for presentation |
| **X2 People and institutions** | Prototype optional [Person IR](person-ir.md) and [organization, authority and rule profiles](organization-and-rules-ir.md). Qualify local private computation and a bounded disclosure, distinguish observed and inferred practices, and preserve manual judgment. Extend to [ambient assistance](ambient-assistance-review.md) and cross-domain coordination only with explicit consent and traceable evidence. | F1, F4, F5; I2 where communication is needed |

#### Optional domain checks

[Measured spaces](physical-ir.md#x1-measured-layout-exercise),
[local disclosure](person-ir.md#x2-local-disclosure-exercise) and
[delegation](organization-and-rules-ir.md#x2-delegation-and-review-exercise).

Run synthetic fixtures first. Demonstrate graceful operation with every optional
profile disabled. Treat a disclosure decision, a recommendation and any physical
action as independent outcomes with separate authority.

## SDK adoption map

The [pinned SDK index](https://github.com/ozmalabs/ozma-sdk/blob/5a99252da31e8d0be9aaa2a19b164635be9a4349/spec/README.md)
is the complete list of indexed profiles, not a description of runtime support.
The table assigns the currently unattached or partially consumed contracts to
an implementation slice. Record the exact contract revision when adopting it.

| SDK contracts ahead of, or only partly consumed by, Ozma | First supported consumer/evidence required | Work |
|---|---|---|
| Reference/Infrastructure, Control/security lifecycle, Attention, Temporal intent, Fabric assurance | Existing Setup or one authorized peer workflow with scoped observations, recoverable controls, timers and independent effect receipts | F1–F5 |
| C1 plan/feedback, live app identity, signal routing | Normal controller/node and renderer consuming the shared draft semantics; legacy/v1 compatibility and end-to-end effect evidence | F2, F3, P1 |
| Controller OpenAPI v1 | One generated client exercising the reviewed operations, auth and errors against the named runtime | R2 |
| Scoped access, Directory IR, Vault Graph/advisories, Boot integrity | One named identity, directory, vault and appraisal provider; verify revocation and evidence under local policy | F4, S2 |
| Device characterization, resource adoption, firmware composition/HAL | Named device-to-binding mapping and physical board proof; distinguish model and executable operations | D1, D2 |
| Software inventory and device-management intent | Named read-only sources followed by one supervised update and one target-scoped management operation | D3 |
| Contract IR, native services, service catalog, dispatch, managed handoff | systemd native round trip plus one admitted dispatch, then named platform and workload recovery | W1 |
| App authoring, portable app runtime and Terminal Graph | Two hosts for package/settings semantics; one separately qualified terminal path | W2, W3 |
| Repository context, graph-only inference, Git Graph | Pinned authenticated provider and scoped read-only workflow; proposal and execution kept separate | S1, W3 |
| Object/storage search, Storage IR/Graph, OzmaFS, HTTP resources and generation management | Read-only provider, then a real write/fence/recovery path with interoperable locators and scoped search | S1, S2 |
| Document and Media IR, shared playback, media overlays | Tested native codecs and one renderer/player preserving anchors, source fidelity and audience | S3, P1, P4 |
| QUIC security, transport graph/bootstrap, BPF frame mapping and Network flow evidence | Named carrier, onboarding path and reference codec; independently measured network operations | N1–N4 |
| HA mesh, local and MQTT lighting, incident response and communications | Named providers through normal action/read paths, including effect/receipt and deliberate disconnection | I1, I2 |
| Spatial sampling and correlated host hardware | Runtime observation sources, authorized geometry and measured heterogeneous outputs | D1, P2 |

Proposals still owned by Ozma (including full NetworkDeviceSpec, physical/person/
institutional profiles and additional provider projections) need a small
exercised contract before SDK registration. Unexercised policy defaults and
implementation choices remain with the runtime.

## Execution and review

### 18 December coordination priorities

* Controller: finish verified authentication-time propagation. Reproduce the
  `credential` schema mismatch with exact SDK and host revisions; retest the
  federation callback, old ABI omission, spoofing and reauthentication. Keep
  cutover blocked until the affected path passes without weakening validation.
* Media: retain the fresh isolated A3 `31f7d07bf34d` baseline. Triage the 12
  K-media findings by owner, evidence and next check. Verify any fixes against
  a consistent snapshot. ABI 1.2 output cannot qualify ABI 1.6/A4.9 or stand
  in for independent signoff. Keep the observer separate from migration work.
* Coordination: prioritize a real eligible Ozagia task and the B2 journal to
  B3 host-lease handoff. OzmaOS owns renewal, fencing and reclamation; the SDK
  owns portable contract fixtures. Keep live dispatch gated.
* Operations: preserve Jellyfin attempt 8 until the final report is assessed
  (minimum window ends 13:50:39 AEDT on 18 December). Check full scan, gaps,
  failures and final verdict. Defer disruptive maintenance until then and
  separate operator approval. Keep the CUDA build paused pending headroom.

Apply Graphic Equalisation to each acceptance claim. In the existing work
record, identify who needs what consequence, by when, and where it can be
observed. Reuse evidence that answers that question. For a proposed change,
compare the current arrangement and a feasible substitute; include inquiry,
transition, ongoing cost and work displaced onto others. Distinguish delivery,
the contribution of the mechanism and the case for preferring it. If a new
recipient or constraint emerges, revisit the affected decision. Record the
smallest counterexample that would reverse a material conclusion.

For example, a controller acknowledgement cannot establish target input;
a continuous sender timeline cannot establish viewer playback; an idle reserve
cannot establish waste. Exercise receiver loss, upstream demand or a controlled
substitution as appropriate. Keep unavailable observations explicitly unknown.
The SDK draft `spec/prose/core/reference.md` and `docs/world-workspace-ge-review.md`
give the criteria and worked cases. Use existing gates and scoped fixtures.

Start with the following independent review units. Pick one operator-approved
topology, one board, and one scoped provider; record access as a dependency.

| First review unit | Deliverable that can be reviewed on its own |
|---|---|
| **R1 — Release/pin** | A reproducible adoption checklist with the archived SDK qualification results and the checks required to tag and test the candidate. Record known consumers and compatibility changes before switching the default pin. |
| **F1/F2 — Setup evidence** | Normal Setup delivers a correlated, authorized receiver picture observation and target-workload input observation. Use the established C4 fixture first, then the product entry point. Preserve explicit unknowns for receivers that cannot attest an effect. |
| **P1/F3 — Window continuity** | One application stays on its host while its window moves from desktop to browser and back. Verify identity, consent and retained state independently of route or focus outcomes. |
| **N2 — Read-only integration** | Keep existing Linux and RouterOS fixture replay green; join the named Linux measurements to controller graph observations. Prepare the same bounded read-only evidence case for RouterOS. |
| **D1/D2 — Lab proof** | Complete the read-only BeagleBone ADC board run using the checked-in preflight, and verify the catalog-to-provider binding independently of the firmware evidence. |
| **I1 — Mesh observation** | Persist one allowlisted HA entity observation through reconnect and rename; prove stale data is not acted on and unauthorized entities are not disclosed. |
| **S1 — First native provider** | Prove an immutable and a following open against a disposable local filesystem or Git repository, with explicit scope, stale cursor, and revocation tests. |

For each work package:

1. Assign a named owner and specify the target revision, environment, and
   entry point; track dependencies and tests alongside the PR.
2. Review contract changes with both producer and consumer owners. Keep SDK
   and runtime changes in separate review units so either side can preserve
   compatibility.
3. Exercise denial, unavailable dependencies, duplicate delivery, restart,
   revocation and rollback where relevant before release qualification. Run
   the actual integration path; fixture-level success does not replace it.
4. Update this plan when dependency or scope changes. Put detailed results in
   [execution status](plan-execution-status.md), [parity](parity-matrix.md), the
   provider matrix or a named acceptance report. Retain the old plans as an
   indexed source of requirements, limits and fixture history.
