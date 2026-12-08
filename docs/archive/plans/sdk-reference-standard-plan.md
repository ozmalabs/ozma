# Plan: one Ozma reference standard in the SDK

**Status: first reference prerelease published.** The target is one versioned reference
standard published from [`ozmalabs/ozma-sdk`](https://github.com/ozmalabs/ozma-sdk).
One release must tell an implementer what the model means, how to exchange it,
which profiles are mandatory or optional, and how to prove conformance. The
runtime and its documentation consume that release. This plan does not move
source files, change a wire format, or claim current implementation support.

## Published reference

The [SDK implementation completion plan](sdk-implementation-completion-plan.md)
tracks current adoption and the implementation slices that still need draft
contracts or qualification. The checkpoint below records the first published
reference.

[Ozma SDK `v0.1.0-dev.10`](https://github.com/ozmalabs/ozma-sdk/releases/tag/v0.1.0-dev.10)
publishes the [reference index](https://github.com/ozmalabs/ozma-sdk/blob/v0.1.0-dev.10/spec/README.md)
at SDK commit `589528ec1361b9fd5c185c2b0daed87d3a410570`, the gitlink in this
change. Draft profile status is independent of the reference release. The
runtime retains the legacy app encoding and existing wire/schema versions.

**Execution checkpoint:** the SDK checkout contains the
[draft core](../../../sdk/spec/prose/core/reference.md), a lighting profile, and
[runnable fixture oracles](../../../sdk/conformance/suites/core/README.md) for the
first setup/dispatch slice and four cross-profile boundaries. The SDK index
identifies the draft infrastructure,
routing, transport, network and temporal-intent profiles and maps the existing
IR encodings. The clause ledger records dispositions across the routing
chapters and related proposals. Python and JavaScript consumers pass the
same lighting and signal routing vectors; Python and TypeScript agree on the
authoring package vectors. Routing fixtures exercise two replaceable rankings
under the same permission and aperture bounds. These suites supply no live provider
or renderer evidence. The runtime chapters keep their paths and anchors and
link portable semantics to the release, while retaining runtime policy and
unmigrated proposals. Remaining profile qualification is tracked in the ledger.

The runtime adoption includes the fix from [Ozma #139](https://github.com/ozmalabs/ozma/pull/139)
for the pre-firmware Device IR artifact digest. The older signed fixture is
verified unchanged. See the [qualification checkpoint](../../sdk-reference-migration-ledger.md#qualification-checkpoint).

The merged [host hardware plan](host-hardware-capability-plan.md) is a first
domain extraction: see its [standards review](../../host-hardware-standards-review.md)
and [SDK hardware profile](../../../sdk/spec/prose/profiles/host-hardware.md). Reuse
common graph identities and temporal relations; qualify collectors and thermal
actuation separately from SDK fixtures.
The SDK also provides a draft [app and widget authoring profile](../../../sdk/spec/prose/profiles/app-authoring.md),
manifest schema, validator and examples. It links existing Widget IR and
Application Graph contracts while keeping controller manifests and runtime
installation compatibility distinct.

## Starting point

**Active goal:** complete the SDK reference migration through the exit gates
below. Use the [clause ledger](../../sdk-reference-migration-ledger.md) to record
source versions, compatibility decisions, and verification. Completion requires
an independently validated, published SDK reference and reviewed runtime
adoption; draft fixtures alone do not satisfy the goal.

- The [SDK charter](../../../sdk/GOVERNANCE.md) already makes the MIT-licensed SDK
  authoritative for schemas, Protobuf, generated bindings and conformance
  vectors, with a one-way dependency from the AGPL runtime. Its current
  [specification index](../../../sdk/spec/README.md) covers Device and Display IR,
  application graph, remote UI and wire protocols. The SDK already has a
  registry, descriptor baseline and TypeScript generation check.
- The [routing specification](../../routing/README.md) is the other major contract
  collection. It contains requirements and examples for the resource graph,
  intent, formats, discovery, negotiation, physical infrastructure, security
  and observability. Some chapters also assume particular Python plugins,
  controller endpoints, PipeWire, or Windows integrations. These have
  different compatibility promises.
- The [Infrastructure IR](../../infrastructure-graph-ir-proposal.md), its linked
  [architecture review](../../infrastructure-architecture-review.md), Network IR and
  companion proposals extend that same model. They are design inputs, not a
  second standard. [C1](../../core-plan-contract-c1.md) supplies an experimental
  identity, candidate admission and evidence fixture. Its names and exact
  wire shape need not become a stable contract unreviewed.
- Runtime checkouts already validate the SDK's protobuf descriptor baseline
  and consume SDK schemas. Some shared fixtures still live under runtime
  `tests/fixtures/`, and OpenAPI publication in the SDK is still planned.
  Verify generators, producers and consumers in the migration inventory; do
  not infer implementation from a prose `MUST` or a schema registry entry.

## Target structure

Publish a **versioned reference index** at SDK `spec/README.md`. One standard
can have independently qualified profiles; it does not need one schema or a
mandatory general-purpose router on every device.

| SDK area | Owns |
|---|---|
| `spec/prose/core/` | Terminology; scoped identity and graph references; typed roles and defaults; intent lifecycle including occurrences; authority, scoped setup and admission; aperture, provenance, evidence and compatibility rules. |
| `spec/prose/profiles/` | Domain contracts: infrastructure and mesh self-description, transport/network, signal routing and sessions, device and HAL, application and display, workload, data and storage, observation, and integration profiles such as MQTT. Define what each profile requires and how it composes with others. Existing published prose can retain its path while the index maps it into this structure. |
| `spec/proto/`, `spec/schemas/`, `spec/openapi/` | Authoritative encodings for their respective boundaries. Protobuf for negotiated wire messages, schemas for documents and artifacts, OpenAPI for public HTTP interfaces. Specify any cross-encoding projection explicitly; avoid independently editable definitions for the same fields. |
| `spec/registry.json` and a reference index | Schema identities, owners and lifecycle status; map profile revisions to prose, dependent schema/wire revisions, conformance suites and replacement notes. Keep concept and transport registries as versioned profile data rather than closed core enums. |
| `conformance/`, `examples/`, `tools/` | Shared vectors, deterministic expected outcomes, worked examples, validators and codegen. Keep portable test oracles independent of a production runtime; do not require real MQTT brokers, Home Assistant or hardware for reference tests. |

Keep runtime architecture, adapters, internal APIs, design history, rollout
plans, product support matrices and live qualification in the runtime
repository. Link them from the reference when useful, without making them
prerequisites for understanding or implementing it. Keep independently
licensed catalog source material out until redistribution is cleared; the
SDK can standardize its identifiers and mappings without bundling every source.

### Intent-to-graph boundary

**Graph-native intent.** The SDK defines the native language's validation and
required evaluation semantics. A native intent is already expressed in graph
terms; no interpreter may substitute a different meaning. Each implementation
must evaluate deterministically for the same native intent, language revision,
graph facts, effective policy and other declared inputs (including time or
events). Conforming implementations must agree on what the language mandates.
Where it delegates a choice, implementations can use different deterministic
policies. Identify the policy actually used and define tie semantics where it
selects a result. Determinism does not require one universal ranking, fallback,
or route.

**Requirements, defaults, and examples.** Make permissions, enforced apertures,
explicit intent constraints, and other required safety or interoperability
invariants normative wherever applicable. Ozma ships sensible defaults for
delegated choices; they are replaceable within those bounds. Label reference
policies and examples separately from mandatory conformance conditions. An
exact reference trace demonstrates what a particular policy does, not what
every implementation must choose. A hard constraint cannot be relaxed by
selecting another default.

**Non-native input.** For free text, imported instructions and other external
expressions, the SDK requires a graph-representable proposal linked to the
authored revision, or explicit feedback when no valid translation is available.
The proposal preserves scope, requirements, method constraints and temporal
semantics. The SDK does not prescribe the interpreter or translation method.
Different interpreters may propose different admissible native expressions.
Once accepted as native graph intent, the result follows native evaluation
semantics. Neither interpretation nor evaluation authorizes application.

Use golden vectors to compare required native semantic results across
implementations, and to reproduce specific example policies with pinned inputs.
Include two different admissible deterministic policies, plus a policy rejected
for exceeding a permission or enforced aperture.
For external interpretation, test preservation and traceability, not identical
translations. A fixture can assert exact dispatch where a pinned native policy
determines the path; it must not impose that policy on an open choice.

## Routing and proposal disposition

| Current material | Canonical destination and migration decision |
|---|---|
| `routing/graph-primitives.md`, `devices.md`, `endpoints.md`, `node-definition.md`, `device-database.md`, `discovery.md` | Core reference/graph vocabulary and device/catalog/discovery profiles. Identify devices, ports and connector bindings once; map discovery observations to scoped resources. Preserve logical roles apart from product templates and observed instances. |
| `routing/intents.md`, `routing.md`, `activation.md`, `control-path.md`, `switches.md`, `temporal-intents.md`, `infrastructure-interoperability.md` | Core intent, scoped setup, admission, and temporal occurrence semantics; signal routing and switching as profiles. Standardize deterministic graph-native evaluation and the external interpretation boundary; leave external translation and internal execution methods to implementers. |
| `routing/transports.md`, `formats.md`, `clock.md`, `audio.md`, `media.md`, `network-ir.md`, `mqtt-io.md` | Common Transport profile for layered carriage and mappings, Network profile for forwarding and policy, signal/media/audio profiles for specialized units and clocks, MQTT integration profile for bidirectional mappings. Wire layouts remain with existing protocol documents. |
| `routing/environment.md`, `power.md`, `capacity.md`, `thermal.md`, `hardware.md`, `aida64.md`, `physical-ir.md` | Physical IR, power and capacity profiles over shared graph and evidence records. Physical IR joins Earth-referenced and local frames; preserve geometry and topology as optional representations with explicit coverage. Move any vendor-facing AIDA64 contract only if supported as a public integration. Keep vendor assessment and implementation recipes outside the reference. |
| `routing/quality.md`, `monitoring.md`, `security.md`, `versioning.md`; `device-state-evidence.md`, `mesh-observation-store.md`, `aperture-policy.md` | Common evidence, aperture, identity and authority semantics; observation, firmware lifecycle and transport/security profiles. Keep runtime metric endpoints, storage engines, operating procedures and crypto rollout history outside the model. |
| `routing/plugins.md`, `compatibility.md`, `implementation.md`, `intent-entry-preview.md`, `appendices.md`, Windows audio documents | Extract language-neutral provider capabilities, lifecycle and compatibility requirements; move reusable examples to SDK examples. Keep Python ABI, platform evaluations, existing API migration and runtime implementation guide with the runtime. |
| `infrastructure-graph-ir-proposal.md`, `infrastructure-concept-catalog.md`, NetworkDeviceSpec, design reviews and execution plans | Extract normative decisions into core and profiles. Keep Ocelot/framework comparisons, unresolved research, live rollout plans and product status as rationale. A proposal is not promoted just because its text has moved. |
| Existing SDK Device, Firmware/HAL, Display, Application Graph and wire contracts | Preserve existing IDs, proto packages/field numbers, paths and released semantics. Link profile concepts to them; add explicit mappings or new revisions where needed. Separate any authoring guidance, build plans or reports already under `spec/prose/` from normative references in the index. |

## Reconcile before publishing

Use the [authentication provenance review](../../authentication-provenance-review.md)
to reconcile security clauses. Standardize evidence, context, admission and
translation semantics without rewriting existing endpoint policies. Preserve
the differences between bypass, device authentication, human authentication
and a resource owner's delegated scope.
Include [security intents](../../authentication-provenance-review.md#security-as-intent)
in the same lifecycle: desired protection, resolved controls, admitted policy
changes, and historical and current assurance.

The [comfort and building operations review](../../comfort-and-building-operations-review.md)
defines a candidate indoor environmental quality profile over those same
records. Standardize measurement scope, method applicability and supervisory
handover; leave the choice of solver and optional comfort standards to the
applicable profile and policy. Keep building commissioning distinct from SDK
conformance.

Include [Person IR](../../person-ir.md) as an optional profile around first-class
person references. Separate person, account bindings, preference, fit facts
and scoped disclosure. Conformance should include local computation that
exports a bounded device preset without exporting the private inputs.

Include [organization and rule profiles](../../organization-and-rules-ir.md) for
business and governmental roles, delegated authority, cases and governing
instruments. Use synthetic conformance rules. Preserve source and approved
interpretation separately, and keep judgments requiring human discretion
outside automatic rule evaluation.
Support loose institutional descriptions and compare stated, observed and
inferred processes without requiring a formal workflow. Keep enforcement
strictness, capacity and decision-time information separate.

Use the [whole-system review](../../infrastructure-architecture-review.md#whole-system-review-after-physical-person-and-organization-ir)
to order cross-profile conformance after the core switch fixture. Keep
reference/identity joins, evidence time, derived disclosure, and role-scoped
authority in the common model before stabilizing broader domain schemas.

Maintain a [migration ledger](../../sdk-reference-migration-ledger.md) by clause or
contract, not just by filename: source
path and commit, disposition, destination, normative status, implementation
evidence, compatibility impact, licensing, and owning review. Highlight these
known collisions first:

1. **Graph vocabularies.** The routing draft calls Device, Port, Link and
   Pipeline the core primitives; Infrastructure IR names resources,
   interfaces, bindings and relationship types, and the display graph has
   application/window identities. Make scoped references and graph relations
   shared; map device ports, transport attachments, pipeline plans and
   windows into profiles with explicit identity and lifecycle. Do not make
   every graph edge a media link or give portable graph types runtime handles.
2. **Intent versus protocol.** Routing media defaults, one-shot interactions,
   scheduled workflows and standing deployment intent use the same lifecycle
   but have different profile semantics. Keep requests, setup grants, installed
   bindings, occurrences, execution receipts and observations distinct. Separate
   transient session streams from durable intent documents. Check SDK `action`,
   `session`, `capability` and `ids` wire types before adding overlapping fields.
3. **Aperture and unknowns.** The existing wire `Aperture` describes admissible
   values; its empty map means unconstrained. An empty disclosure or capability
   scope must not reuse that meaning. Specify absent, explicitly empty,
   unsupported, withheld and invalid cases for each authorized projection.
   Distinguish policy intersection, authoring specificity, build reduction,
   and evidence coverage. Keep evidence provenance immutable as freshness
   changes; no ages or defaults turn an issued command into confirmed state.
4. **Provider semantics versus ABI.** Remove the routing draft's universal
   Python ABI requirement from the language-neutral reference. Document
   implementation-specific extension interfaces as such. Model support by
   operation and version, including observation-only implementations. Plan
   admission, write fencing and retries depend on the guarantees the provider
   actually offers.
5. **Versions and bytes.** Snapshot the published contracts before migration.
   Preserve stable IDs and field semantics. Specify independent revisions for
   schema, profile and policy where their semantics evolve separately. Define
   the bytes covered by signatures, artifact hashes and semantic comparison;
   only normalize where the contract defines equivalent ordering and values.

For each migrated clause, identify the authority for each concern: prose owns
behavior and invariants; schema/proto/OpenAPI own their encoded shape; profiles
own optionality and operation guarantees; fixtures exercise those contracts.
Resolve a contradiction before publication rather than declaring a blanket
precedence rule that would silently change existing wire or runtime behavior.

## Migration sequence and exit gates

| Phase | Work | Exit gate |
|---|---|---|
| **0. Inventory and baseline** | Make the clause ledger, compare the runtime's pinned SDK with the release intended for migration, and inventory consumers, generated outputs, external links and licenses. Record which claims are implemented, experimental or aspirational. | Every routing chapter and linked proposal has an owner and disposition; baseline checks and release identities are recorded. |
| **1. Establish the reference spine** | SDK PR for governance scope, index, terminology, profile and conformance conventions, and source/version attribution. Extract agreed common semantics as draft prose. Add the collision decisions without renaming published schemas or requiring a wire change. | The SDK alone explains the common model; draft, normative and informative material are distinguishable. No model has two editable authorities. |
| **2. Prove the core with deterministic vectors** | Move or adapt portable C1 vectors with stable reference and observation semantics. Add a local smart-switch setup/dispatch fixture (direct, bridge, MQTT reporting, relay), plus a native/delegated workload and Network IR cutover fixture. Use pinned graph facts and native policies, test doubles and a virtual clock. | Accept different admissible external translations and deterministic policies. Compare required native results and the exact trace of each pinned example policy separately. Check permissions and enforced apertures, no second toggle after timeout, independent reporting, evidence freshness and incarnation safety. No HA, Kubernetes cluster, live broker or hardware needed. |
| **3. Register and publish exercised drafts** | Add schemas, wire fields or HTTP snapshots only for exercised boundaries. Pin profiles to compatible revisions and golden examples. Put schema/proto checks, generator drift, local links, and cross-language normalization tests in SDK CI. Keep staged/draft status distinct from runtime support. | Independent validators/consumers reproduce the fixtures; preserved encodings pass compatibility checks. SDK builds and runs conformance without fetching runtime code. |
| **4. Runtime adoption by chapter/profile** | Tag the SDK release, bump the runtime's pinned submodule in a reviewed PR, point adapters and generators at the canonical inputs, and run Rust, Python and TypeScript consumer regressions where relevant. Replace superseded runtime spec pages with links or thin navigation that preserves old paths and published anchors where in use. | Runtime and documentation links resolve to the pinned reference; no competing editable copies remain for migrated clauses. Product checks and legacy entry points still pass. |
| **5. Expand and stabilize** | Repeat for unexercised audio/physical/lifecycle profiles and later public integration surfaces. Maintain a compatibility matrix and deprecation transitions. Publish real hardware and provider interoperability results separately from SDK fixture conformance. | Stabilize only exercised contracts with compatibility, ownership and evidence semantics reviewed; catalog-only or experimental profiles remain labeled accordingly. |

An SDK merge defines the draft source of truth for a migrated clause. A tag
defines the published reference; a downstream submodule bump defines which
release a runtime build consumes. Keep those three states visible. Model
breaking changes as explicit version upgrades with migrations; do not require
simultaneous replacement of existing consumers. For the first reviewable SDK
change, start with the reference index, profile conventions and common glossary,
then move one vertical fixture rather than bulk-copying the routing tree.
