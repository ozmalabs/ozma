# SDK reference migration ledger

This ledger tracks clause dispositions for the
[SDK migration plan](sdk-reference-standard-plan.md). An SDK draft extraction
is not a cutover: runtime draft clauses remain source material until review,
publication and downstream adoption. Runtime behavior is qualified separately.

## First review slice: routing intent, quality and switch behavior

Source baseline: runtime `6f9d9aed08abff8d2bbae0f453c0e2e7043962c7` and SDK
`12b8824809ab3fe3e131074da310d965d8ec1a06`. The reviewed runtime text includes
working-tree edits; the exact versions used for this pass are identified by
these Git blob hashes (`git hash-object <path>`):

| Source | Reviewed blob |
|---|---|
| `docs/routing/intents.md` | `a058cd85ee3f8b1751a2a4c37eeb8bafe224b10e` |
| `docs/routing/quality.md` | `d9c4a03004be2eb4a05efe0c9e9ae8011de68fc0` |
| `docs/routing/switches.md` | `7a2ceada84a811f1693567cc4dbd77e8fd3d87b2` |

These rows are dispositions for review, not an assertion that the destination already
covers every clause. The SDK is MIT; confirm rights before moving source text
or third-party examples. Use the linked SDK drafts as semantic destinations.

| Source clause | Disposition and compatibility gate | Review area |
|---|---|---|
| [Intents §3.1: intent structure](routing/intents.md#31-intent-structure) | Reconcile with the [SDK core](../sdk/spec/prose/core/reference.md): authored revision, native expression, resolution, admission and application. Preserve existing session messages and validate native determinism separately from external interpretation. | Core / protocol |
| [Intents §3.2: structured profile](routing/intents.md#32-structured-intent-profile) | Extract media constraints, units, and required vs optional streams into a routing profile. Existing scoring and inference are implementation policy unless an explicit policy revision pins them. | Routing |
| [Intents §3.3: built-ins](routing/intents.md#33-built-in-structured-profiles) | Inventory control, preview, observe, desktop, creative, gaming, broadcast and fidelity audio as named defaults. Preserve existing consumers' defaults during adoption; remove the universal requirement only from the new standard. Test supplied policy traces without requiring them of third parties. | Routing / compatibility |
| [Intents §3.4: composition](routing/intents.md#34-intent-composition) | Distinguish media stream constraint combination from temporal and institutional composition. Review conflicting constraints, partial admission and priority before extraction. | Core / routing |
| [Intents §3.5: degradation](routing/intents.md#35-degradation-policy) | Extract deterministic fallback as policy; never waive an explicit requirement or enforced aperture. Keep command uncertainty and changes in authority separate from choosing a different path. | Core / routing |
| [Intents §3.6: extensions](routing/intents.md#36-custom-intents) | Preserve namespaced extensions and declare criticality before adding a wire shape. Unsupported critical semantics cannot be treated as an open choice. | Core / protocol |
| [Quality: levels and metadata](routing/quality.md#quality-levels) | Extract immutable provenance, scope, timestamp and coverage. Do not apply a global ordering that turns stale or cached data into current state. Preserve existing tags in compatibility projections. | Evidence |
| [Quality: refresh and decay](routing/quality.md#standard-refresh-classes) | Move freshness and admissibility invariants into the evidence profile. Standard refresh schedules and adaptive tuning remain replaceable defaults. Aged evidence keeps its provenance. | Evidence / runtime |
| [Quality: use in route choice](routing/quality.md#quality-in-routing-decisions) | Separate qualification required by the intent from optional ranking and margins. Record which policy chose the path. | Routing |
| [Switches: controllability and matrix](routing/switches.md#controllability) | Carry read/write, feedback and route-state evidence separately. Map write-only to command provenance, not an active route assertion. Preserve legacy shape until a reviewed compatibility mapping exists. | Device / routing |
| [Switches: behavior and bridge](routing/switches.md#router-behaviour-with-switches) | Extract admission, uncertain-effect retry and explicit mapping rules. Use the [lighting profile](../sdk/spec/prose/profiles/local-lighting.md) as a bounded fixture, not proof of switch hardware or a general topology encoding. | Routing / providers |

## Consumer reconciliation: first slice

Checked against the runtime tree after the recorded blob baseline. This is a
consumer inventory, not evidence that the SDK draft is stable or that every
draft `MUST` is implemented.

| Clause | Existing consumer / compatibility surface | Evidence and disposition |
|---|---|---|
| Intent expression and structured constraints | `controller/routing/intent.py` defines `Intent`, `StreamIntent`, hard `Constraints`, soft `Preferences`, `DegradationPolicy`, composition helpers and `BUILTIN_INTENTS`. `controller/api.py` serves the built-ins at `GET /api/v1/routing/intents` and `GET /api/v1/routing/intents/{name}`. | These are concrete Python contracts and public response shapes. Migrate by explicit projection/versioning; do not rename values, alter built-in defaults or change endpoint payloads as part of prose extraction. The runtime model is narrower than the draft's lifecycle, participant, interpretation, resolution and occurrence model. |
| Built-in profiles | `BUILTIN_INTENTS` is consumed by binding evaluation and routing API handlers. Tests in `tests/unit/test_routing/test_intent.py`, `test_binding.py`, and `test_routing_api.py` lock down names, composition and endpoints. | Preserve `control`, `preview`, `observe`, `desktop`, `creative`, `gaming`, `broadcast` and `fidelity_audio` as runtime compatibility defaults. They are not a requirement for independent implementations to expose Ozma's exact defaults. |
| Information-quality vocabulary | `controller/routing/model.py` defines ordered `InfoQuality` values `user`, `measured`, `inferred`, `reported`, `commanded`, `spec`, `assumed`; graph measurements serialize these enum strings. `controller/routing/router.py` has a separate `_TRUST_FACTOR` scoring table. | Enum wire/JSON values and ordering are existing consumer behavior; any new shared evidence model needs explicit mapping. The total trust order and numeric scoring are current policy, not universal cross-profile semantic order. |
| Freshness and decay | `controller/routing/measurement.py` defines `QualifiedValue`, `StalenessPolicy`, refresh classes, effective-quality decay and `MeasurementStore`; `measurement_engine.py` produces measured values. | Existing timing fields use runtime-specific epoch/monotonic representations and configurable thresholds. Preserve those adapters; SDK semantics should retain provenance while representing age, scope and assessment independently. Current tests cover this implementation, not portable SDK vectors. |
| External switches | `docs/routing/switches.md` specifies `Controllability`, feedback classes and `SwitchMatrix`, but search of `controller/routing/*.py` found no matching model or consumer. | Treat as draft/aspirational runtime behavior, not implemented interoperability. The SDK profile must specify command receipt versus confirmed state and safe retry semantics; a fixture can exercise the contract without claiming a live switch adapter. |

Verification for this reconciliation: `PYTHONDONTWRITEBYTECODE=1 pytest -q
tests/unit/test_routing/test_intent.py tests/unit/test_routing/test_model.py
tests/unit/test_routing/test_measurement.py
tests/unit/test_routing/test_routing_api.py` passed (180 tests). No consumer
or SDK source files were changed by this verification. Runtime pages remain
drafts and are not redirected pending reviewed profile semantics, schema or
projection decisions, and compatibility fixtures.

### Consumer checks and extraction status

The [SDK routing draft](../sdk/spec/prose/profiles/routing.md) extracts the
portable Device/Port/Link/Pipeline roles, required and optional streams,
constraint composition, and command-versus-effect semantics. The following
consumer decisions are compatibility gates, not implementation claims:

| Boundary | Observed consumer | Disposition |
|---|---|---|
| Presets (§3.2–3.5) | [`controller/routing/intent.py`](../controller/routing/intent.py) serializes `Intent`, and binding/API consumers select from `BUILTIN_INTENTS`. The runtime `control` priority/latency are 80/20 ms, versus 90/5 ms in the draft. | Keep existing preset values and serialization; the SDK defines which distinctions must survive, not these preset values. No composition or API encoding change. |
| Quality and freshness | [`model.py`](../controller/routing/model.py) ranks provenance; [`router.py`](../controller/routing/router.py) weights it; [`measurement.py`](../controller/routing/measurement.py) retains a non-decaying `commanded` tag. | Retain legacy ranking and tags as policy; do not map a legacy rank to proof of currency. Project command history separately from observed active state. |
| Physical switch | Routing source has the draft model and shared evidence vocabulary; the lighting oracle exercises an abstract binding. | Do not qualify a hardware integration or retire the switch draft until the matrix and graph contract are reconciled. |
| New authoring encoding | [`controller/ozma_apps.py`](../controller/ozma_apps.py) uses `widgets_ir`, `fabric_bindings` and runtime endpoints; SDK authoring manifests use Widget IR plus logical interface bindings. | Retain both as distinct encodings with different owners. Runtime translation and installation are unqualified. |
| Runtime SDK pin versus SDK upstream | Runtime index pins `12b8824809ab3fe3e131074da310d965d8ec1a06`; SDK remote `main` was `e4a58b595c0a2b791b7772e88da74d62ddb3d979`. The upstream delta allows `rx_length: 0` in Device IR; runtime already models a `u32` and emits write-only SPI operations. | Carry the upstream schema fix when preparing the release branch; do not overwrite the pin or use these draft changes to roll it back. |

Verification: 528 runtime routing unit tests, nine SDK Python core tests, ten
standalone JavaScript lighting vectors, five SDK authoring tests, and both
authoring examples. The two lighting implementations consume the same vectors
but do not prove routing-profile conformance or wire compatibility. Open gates:
review clause destinations and source rights, validate the remaining profiles,
and preserve runtime paths until a reviewed, pinned SDK release can replace
the superseded text. The existing transport compilation failure recorded in
the hardware continuation still needs a clean runtime qualification baseline.

## Second review slice: graph, formats, routes, and transport

These dispositions identify contract units for extraction. The routing profile
defines common roles and requirements; the encodings and domain-specific
procedures named here still need separate review before any redirect.

| Source clause | Disposition and compatibility gate | Review area |
|---|---|---|
| [Graph: Device](routing/graph-primitives.md#device) | Extract logical resource, physical asset and incarnation distinctions. Keep hardware identifiers as sourced claims. Reconcile `DeviceType` and catalog matches with the open profile registry; do not remove serialized runtime enum values. | Core / hardware |
| [Graph: Port](routing/graph-primitives.md#port) | Extract scoped port references, direction and capability boundaries; map connectors and compound attachments explicitly. Audit `PortRef` and C1 before choosing a schema. | Core / transport |
| [Graph: Link](routing/graph-primitives.md#link) | Extract directed carriage and measurement scope. Keep transport-specific metrics, state and budget units in profiles. Preserve observed versus advertised link quality. | Transport / evidence |
| [Graph: Pipeline](routing/graph-primitives.md#pipeline) | Model a selected or candidate sequence, not another resource identity format. Separate resolution, activation, effective path and audit. Keep current pipeline cache/lifecycle projections until consumers migrate. | Routing |
| [Formats: structure](routing/formats.md#format-structure) and [advertisement](routing/formats.md#formatset----capability-advertisement) | Reconcile format identity, units and advertised constraints with existing session negotiation. Preserve codec enum/field numbers and reject new interpretations of legacy absence. | Media / protocol |
| [Formats: negotiation](routing/formats.md#format-negotiation) and [bandwidth](routing/formats.md#bandwidth-calculation) | Extract compatibility and effective-format evidence; classify format ranking and bandwidth estimates as named policies unless required by a wire profile. Keep negotiated versus modeled rates distinct. | Media |
| [Routing §§1–3: cost, constraints, computation](routing/routing.md#1-cost-model) | Mandatory constraints bound eligibility. Costs, traversal algorithm and ranking belong to deterministic policy. Preserve existing Python behavior; neither the example weights nor heuristic path search become universal. | Routing |
| [Routing §§4–6: re-evaluation, switching, remediation](routing/routing.md#4-re-evaluation-triggers) | Extract invalidation, admission and effect boundaries. Audit resource ownership, input-release invariant, uncertain effect and policy-controlled rebind separately. Trigger timing and scheduling are policy. | Routing / sessions |
| [Routing §7: intent bindings](routing/routing.md#7-intent-bindings) | Distinguish a reusable interaction binding, an installed resolution and a per-invocation record. Compare existing `IntentBinding` state and events before exposing any new binding contract. | Core / routing |
| [Transport: plugin and multiplexing](routing/transports.md#transport-plugin-interface) | Extract capability and operation boundaries independent of ABI. Keep session connection and stream encoding with the existing SDK wire contracts. Do not require stream operations for transactional or observation-only profiles. | Transport / protocol |
| [Transport: characteristics](routing/transports.md#transport-characteristics) | Specify measurement scope, units and evidence versus nominal limits; distinguish offered capabilities from active policy and permissions. Add explicit mapping semantics rather than assuming protocol adjacency proves conversion. | Transport / evidence |
| [Transport: Bluetooth, Wi-Fi, serial and constrained/exotic links](routing/transports.md#bluetooth-connection-model) | Split portable profile semantics and examples from platform setup recipes, plugins and historical support tables. Validate against actual versions and preserve vendor attribution before publishing fixtures. | Transport / providers |

## Remaining routing contract inventory

The table records disposition by contract or adjacent clauses sharing the same
decision. **Extract** refers to draft semantics or an extraction candidate;
**retain** leaves material with its present owner. Neither authorizes retiring
the source chapter. Version and ownership evidence must accompany actual moves.

Unmodified routing sources are from runtime commit
`6f9d9aed08abff8d2bbae0f453c0e2e7043962c7`; the first table above pins the
reviewed intent, quality and switch blobs. Other reviewed worktree overrides:

| Source | Reviewed blob |
|---|---|
| `routing/README.md` | `960a017e8c93ada93046f4a3a2c1e99defd096e9` |
| `routing/device-database.md` | `67d0f20d08bf68f95b8f5913cd44f8fd175aa8a7` |
| `routing/environment.md` | `07afa3a1b5b655ccd8910c9c83a6f9e5db657be1` |
| `routing/monitoring.md` | `5438422f91a1550e673c0c49b0c91ce27b049ee3` |
| `routing/security.md` | `54cdacc45f4c82c0060bfc3c8725a3a935eba459` |
| `routing/transports.md` | `5466b08e7f1d174fd66c17baaada52fba132eb8c` |

| Source and clauses | Disposition and qualification limit |
|---|---|
| [Index](routing/README.md): scope, scale, distributed decisions, extensibility, changelog | Retain navigation and history; optional profiles govern participation. No scale or scheduling guarantee from the index. |
| [Activation](routing/activation.md): timing; warmth and decision ownership; component and KVM warming | Extract preparation versus actual activation and measured versus estimated duration to routing; retain thresholds, warm-up procedures and cache policy with implementation. |
| [Control path](routing/control-path.md) §§1–4, 6: model, control type, reachability, graph joins | Extract control-plane versus data-plane reachability into routing and network. Keep schema proposals until existing bindings and management providers are audited. |
| Control path §§5, 7–8 and activation feedback: remediation, redundant paths, cloud, events | Extract preconditions and application evidence; retain retries, cloud risk analysis and event payloads as policy, design rationale and API surfaces. |
| [Plugins](routing/plugins.md): registration/lifecycle; transport, device, codec, converter and switch | Extract operation support, authorization and the input/output/feedback boundary to routing and transport. Keep lifecycle, dependency lookup, registries and Python loading ABI with runtime. Do not claim codecs or converters are implemented from draft interface definitions. |
| [Media](routing/media.md) §§1–3: item/receiver selection, media intent, sessions | Intent must identify the item or acceptable selector and requested effect separately from signal delivery. A discovered or selected session is not evidence of playback. Item/source/receiver encoding needs a media profile review. Ranking and disambiguation are policy. |
| Media §§4–8: source/receiver adapter functions, execution, Ocelot, plugin registration, open issues | Reuse qualified provider operations and evidence boundaries. Retain Python API, optional cognition, configuration and unresolved work. No Ocelot or casting qualification. |
| [Clock](routing/clock.md) §§1–4: domains, synchronization, drift, video timing | Extract domains and explicit time mappings into routing; synchronization algorithms, pacing and tolerances need profile/consumer review. |
| [Audio](routing/audio.md) §§1–2: Plumbs, groups, locality, chains and adapters | Extract scoped logical endpoint versus active binding. Keep Plumb encoding, processing inventory and Windows/PipeWire runtime mappings pending audio review. |
| Audio §§3–7: channel maps, mix, monitor, cues, inserts | Candidate audio profile contracts; preserve order, units and direction. Current control endpoint labels and processing implementations remain runtime material. |
| Audio §§8–15: compensation, metering, gains, dither, professional transports, redundancy, sample synchronization, spatial arrangement/acoustics | Extract time, evidence, qualified carriage and explicit physical frames. Leave DSP, failover method and room-model policies with profile review. No sample or acoustic target is qualified. |
| [Endpoints](routing/endpoints.md): displays, representation tiers, compound screens/connection/capacity, RGB, control surfaces, pipeline management | Map presentation to existing Display IR boundaries and representational intent; preserve compound attachments, known capacity and interaction support independently. RGB topology/power and feature encodings await device review. Activation strategy stays policy. |
| [Devices](routing/devices.md): cameras, phones, motion, sensors, audio processors, virtual targets, DDC, services and telemetry | Treat each as an optional set of operations and sourced observations, not mandatory core device enum values. Profile capability schemas and vendor mappings need separate evidence and review. |
| Devices: casting/receivers/sessions, routers, macros and clipboard | Route through media, network, and interaction profiles. Preserve permission and data direction; no ambient access or inference that discovery supports playback, injection, forwarding or clipboard reads. |
| [Discovery](routing/discovery.md) §§1–4: layers, opaque devices, decomposition, calibration | Extract discovered claim versus scoped identity, declared coverage, and unknown capability. Retain discovery order, scanner implementations, calibration heuristics and runtime payloads. |
| [Node definition](routing/node-definition.md) §§1–6: composition, platform, target, LOM, USB gadget, physical buses, services | Map definition to infrastructure and firmware/HAL; preserve the permanent target binding and local connector/operation scope. Keep Linux gadget setup, component defaults and per-platform limits with runtime. |
| Node definition §§7–10: membership, enrollment, lifecycle and worked example | Extract identity/incarnation versus locator, separate trust bootstrap and placement. Keep enrollment procedures and example informative until a mesh profile is qualified. |
| [Device database](routing/device-database.md) §§1–5: principles, entry, inheritance, category blocks and models | Candidate catalog profile: distinguish template, resolved attributes and actual device facts. Retain categories, supplier data, 3D assets and vendor terms pending rights and compatibility review. |
| Device database §§6–13: distribution, private entries, matching, provenance, existing database/API, pinouts and fitment | Extract sourced mappings and evidence, retain Connect API and matching policy. Physical pinout and fitment require transport/physical review and source clearance before moving data. |
| [Capacity](routing/capacity.md): capacities, operation costs, pressure, courtesy/budgets, adaptation, peaks, shared pipelines and discovery | Extract scoped budgets/units, estimates versus measurements, and enforced versus advisory bounds. Keep allocator, thresholds, and sample values replaceable. Shared-resource accounting remains unqualified. |
| [Power](routing/power.md): rails and proxies, port/link budgets, USB/PoE, device/RGB profiles, discovery/database, distribution/UPS, telemetry | Separate connectivity from energization; name rail/effect, declared limit, measured value, and sensor scope. Project power/thermal observations via host hardware. Keep formulas, device data and platform integrations outside shared contracts until reviewed. |
| [Thermal](routing/thermal.md) §§1–6: fans, intent and power profiles, routing, observation and events | Extract bounds and observations; defaults such as curves and fan profiles stay policy. Actuation is a provider qualification, and measurements do not confer write access. |
| [Environment](routing/environment.md): furniture/state, racks, spaces, floor plans, structural elements, import/accuracy, building operations, progressive disclosure | Candidate physical/comfort profiles; map containment and coordinate scope separately from geometry and authority. Retain examples and site/operator procedures. Unreviewed categories and vendor mappings have no encoded contract. |
| [Monitoring](routing/monitoring.md): graph, monitoring and diagnostic queries; retention/export; events; journal; trends | Extract scope, time, evidence provenance and coverage. Keep query/API syntax, event transport, thresholds and storage engines with runtime until observation profile review. |
| [Security](routing/security.md): encryption, identities/credentials, evidence/MFA, graph bindings, preferences, considerations/posture | Existing wire crypto and endpoints retain their own definitions. Extract scoped authority and attributable authentication evidence; preferences never grant access. Factor policies, TTLs, posture enforcement and live trust are not qualified here. |
| [Versioning](routing/versioning.md) §§1–6: versions, coverage, fwupd, routing, observation, graph | Use firmware and Device IR artifact boundaries; observed firmware version and claimed compatibility are distinct. Retain collectors and runtime graph payloads. |
| Versioning §§7–10: sources, flows, classes, orchestration, observations and negotiation | Preserve signed bytes and staged update evidence under existing protocols. Keep deployment algorithms and staged rollout with runtime. An artifact version is not a negotiated protocol version. |
| [Compatibility](routing/compatibility.md) §§1–3: current protocols, additional protocols, routing role | Preserve existing SDK protocol packages, numbers and JSON envelopes. Model declared carriage and mapping from transport; model coverage does not claim provider support. |
| [Implementation](routing/implementation.md) §§1–4: adoption, performance, PipeWire mappings and responsibilities | Retain runtime behavior, measurements and platform integration. Treat source-to-profile projection as an adapter; do not copy native PipeWire handles into portable IDs. |
| [AIDA64](routing/aida64.md) and [hardware](routing/hardware.md): enablement, metrics, widget, optional bridges, API/coverage/platform support | Retain runtime API and vendor support claims; map state and measurements to host hardware by source and scope. No vendor permission or Windows qualification implied. |
| [Intent preview](routing/intent-entry-preview.md), [worked appendices](routing/appendices.md) A–C | Retain tooling and worked examples as informative. Any migrated fixtures must pin inputs, policy and expected result; examples do not mandate presets. |
| [Windows audio evaluation](routing/windows-audio-driver-evaluation.md), [implementation plan](routing/windows-audio-implementation-plan.md), [default policy audit](routing/windows-default-policy-audit.md) | Retain vendor checks, platform implementation, installer rollback and default-device policy. Potential control contract belongs to a reviewed audio profile; no third-party driver redistributability or platform support inferred. |

## Proposals and existing IRs

Proposal snapshot for this inventory (Git blob IDs; untracked proposals do
not yet have a reviewed source commit):

| Source under `docs/` | Reviewed blob |
|---|---|
| `infrastructure-graph-ir-proposal.md` | `1e5b2016f996ff28969ec7d5db22e61389e6c209` |
| `network-ir.md` | `3bca11cb3b6c6d22361e71952a3d5bb26c457a0e` |
| `temporal-intents.md` | `65d0aab78ddf19f2912767bcb9d0b51ac1e8a7f9` |
| `infrastructure-interoperability.md` | `4726176bb95ce0b63ddfc5962e971aafd8a9a540` |
| `aperture-policy.md` | `95c103ae0142f60e7a2d6fb78675bce8fa7f3872` |
| `mqtt-io.md` | `3d6b3851b4cd9959724e45297b9bf6ed1530d232` |
| `mesh-observation-store.md` | `bbb837fe01f35a57a93dbc8496dad9f7e7ec8de7` |
| `device-state-evidence.md` | `f2e09178dacc407ce681835da196813ddfa776ef` |
| `physical-ir.md` | `8e2aecadc641ff65d1d9d1c6a5cc04aed7b0357b` |
| `person-ir.md` | `0ec3be175c26b13a405de31786e775bd26c2c00f` |
| `organization-and-rules-ir.md` | `7c6083d8ad408112000905c787b233bc7f32c43f` |
| `core-plan-contract-c1.md` | `9269952e495a2ee3f98a98f3343abc16af6f107a` |

| Source or clause group | Reconciliation and remaining review |
|---|---|
| [Infrastructure](infrastructure-graph-ir-proposal.md): mesh identity/storage/placement, graph and bindings, plans and assurance | Extracted as an SDK [infrastructure profile](../sdk/spec/prose/profiles/infrastructure.md). C1 remains an experiment in identity, JSON and evidence; a C1 reference is not a new SDK encoding. |
| Infrastructure: external comparisons, action/fallback/aperture, transport, Network subset, worked delivery | Reference core owns deterministic native intent, admission and residuals; transport and network own carriage and policy. Keep framework comparisons and delivery proofs as rationale. |
| [Network IR](network-ir.md): purpose/model, protocol extensibility, observation/change, cutover | Extracted selector scope, uncertainty, ownership and intermediate-state gates. Vendor encodings, live forwarding and rule lowering unqualified. |
| [Temporal intent](temporal-intents.md): lifetimes, preferences, deadlines, execution evidence | Extracted temporal semantics; no scheduler or calendaring adapter approved. |
| [Interoperability](infrastructure-interoperability.md): borrowed dimensions, attention, effect-to-profile, tests | Setup and invocation authority in core; attention and prompting effort are policy inputs. Keep ecosystem assessment and delivery examples with design review. |
| [Aperture](aperture-policy.md): model, security policy, policy data, integrations and rollout | Separate intent specificity, permissions, disclosure and build reduction. Keep runtime policy expressions and rollout; never project empty disclosure to the wire's unconstrained `Aperture` map. |
| [MQTT](mqtt-io.md): two-way mappings, variable aperture, delivery/loops, acceptance | Synthetic lighting reporting only. Dedicated mapping, loop suppression, ownership and durability contract remains open; no broker compatibility claim. |
| [Observation store](mesh-observation-store.md) and [device-state evidence](device-state-evidence.md): role and significance, transfer/recovery, coverage and reconciliation | Core preserves historical observations and qualifying present evidence; store engine, transfer and persistence semantics remain unqualified. |
| [Physical IR](physical-ir.md): spatial frames, environments/fields, twins, interop, examples | Coverage and sufficient grain are shared. Earth/local transforms, accuracy/provenance, digital twins and cross-frame proofs still need a profile. Physical Scene is local display geometry. |
| [Person IR](person-ir.md): profiles, local private computation, bounded disclosure | Core separates authority to read from authority to disclose. Synthetic personalization case exercises a bounded result; person references and profile schemas are unqualified. |
| [Organization and rules](organization-and-rules-ir.md): loose institutions, stated/observed/inferred practices, scoped rules, examples | Core separates observation and authority, and preserves decision-time inputs. Establish role/authority references, rule provenance and human-discretion boundaries before stabilizing an institutional profile. |
| [Architecture review](infrastructure-architecture-review.md), [concept catalog](infrastructure-concept-catalog.md), [Ocelot](infrastructure-ocelot-review.md), [ambient assistance](ambient-assistance-review.md), [comfort](comfort-and-building-operations-review.md), [authentication](authentication-provenance-review.md), [institutional review](institutional-model-review.md), [grid](day-scale-grid-model.md) | Retain comparisons, outcomes and unresolved design; extract reviewed invariants via core/profile work. Do not promote catalogs, recommendations, policy examples or provider comparisons to requirements. |
| Device program, partial import, firmware, HAL | [SDK IR map](../sdk/spec/prose/ir-boundaries.md) assigns definition, deployment, execution and evidence to separate boundaries. Rust `ozma-device-ir` decodes, validates and executes; the SDK schemas own document shape. Schema acceptance is not execution validation. |
| Widget, source, report, asset, font/vibe; App Graph, Physical Scene, Remote UI | Existing SDK IDs, fields and runtime envelopes are preserved. Rust `ozma-display-ir` and Python `controller/display_ir.py` consume these shapes; Rust schema-conformance tests cover Physical Scene and Remote UI. Existing app APIs still require a migration adapter for the new package. |
| Protobuf, SDK baseline, generated bindings, public HTTP | Rust `ozma-protocol-proto/build.rs`, Python `scripts/gen_proto_python.sh` and the SDK TypeScript generator consume SDK proto. Runtime `buf` compares to the SDK descriptor baseline. The SDK integration draft projects reviewed public HTTP operations from the controller's generated export, with an upstream commit and digest recorded for drift verification. The full controller export and existing mobile consumer remain separate. |

### Qualification checkpoint

- SDK [PR #1](https://github.com/ozmalabs/ozma-sdk/pull/1) merged after the
  Python, Node and TypeScript CI jobs passed. SDK
  [`v0.1.0-dev.10`](https://github.com/ozmalabs/ozma-sdk/releases/tag/v0.1.0-dev.10)
  publishes the MIT reference at `589528ec1361b9fd5c185c2b0daed87d3a410570`.
  No language-package version or stable profile promotion is attached.
- Adoption with this pin passes the node compile check, Buf descriptor
  compatibility, 545 Python routing/display tests and 170 Rust IR tests
  (two ignored). The artifact compatibility fix covers the original signed
  fixture and rejects adding real firmware provenance to those old signed
  bytes. The routing intent, quality and switch pages redirect superseded
  portable semantics while preserving legacy paths, headings and encodings.
- Wider runtime CI is not all green. On the unchanged runtime base `40abf9d5a`,
  OpenAPI drift, the crypto job's missing `libpam`, formatting/Clippy, and a
  scene reconnect `PeerClosed` were already observed. The signed Device IR
  failure on that base is the one addressed in this change.

- The runtime index still pins `12b8824809ab3fe3e131074da310d965d8ec1a06`.
  SDK `main` advanced to `75659d3bd5bc363fc0cfb20c95d3c3545dad9972`:
  the write-only SPI fix plus firmware provenance/partial-import changes.
  A release candidate must incorporate and retest that upstream work, not
  restore older Device IR schemas. Registry states remain unchanged except
  for the new draft authoring package.
- Rust `cargo test --locked -p ozma-display-ir -p ozma-device-ir --tests` on
  the current pin passed 155 tests with 2 ignored. This is a focused consumer
  baseline, not qualification against a new SDK pin. On clean runtime upstream
  `46d107d7317ed59254ab117fce2ebad5d7d7169f`, with its existing SDK pin
  `75659d3`, `cargo check --locked -p ozma-node`, Buf descriptor compatibility
  and 545 Python routing/display tests passed. Focused Rust tests there had
  169 passes, two ignored and one failure: `pinned_ml_dsa_fixture_verifies_and_rejects_tampering`
  returned `DigestMismatch` while decoding the pinned signed Device IR
  artifact, before applying any reference changes. The older
  `TurnRelay.permission_ips` compile failure does not reproduce on this base.
  Runtime adoption needs a green signed-artifact compatibility baseline;
  regenerating the existing fixture alone would not demonstrate compatibility.
- Python and TypeScript (Ajv) agreed on all 13 package vectors. Python's
  representation checks use synthetic assessments; no renderer or runtime
  app installation was verified. The independent consumers are repository
  fixtures; no external adopter sign-off has been recorded.
- The SDK-only qualification checkout based on `75659d3` passed ten Python
  core tests, six Python authoring tests, eleven JavaScript lighting and routing cases and
  sixteen TypeScript tests, TypeScript build and Buf 1.47.2 binding drift
  check. Neither the released Protobuf descriptors nor
  existing schemas are modified by the draft relative to that base. The new
  routing vector verifies that permission and aperture both constrain the
  candidate set before ranking, with independent latency/disruption defaults.
- The remaining proposal and runtime chapters stay in scope for later profile
  qualification. The prerelease does not qualify an external adopter, physical
  provider, renderer, MQTT broker, or controller app installation.
