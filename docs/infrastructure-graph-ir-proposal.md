# Infrastructure Graph IR: intent, implementation, and evidence

**Status: core architecture proposal.** Examples describe candidate contracts,
not released SDK APIs or existing infrastructure executors.

See the [cross-proposal architecture review](infrastructure-architecture-review.md)
for comparisons, unresolved contracts and release gates.
The [Ocelot review](infrastructure-ocelot-review.md) covers aperture provenance,
bounded evidence gathering and evaluation isolation.
The [interoperability profile](infrastructure-interoperability.md) specifies
how to discover and install reusable local fulfillment policies across providers.

## Decision

Make Infrastructure IR a core Ozma and SDK contract. **Every Ozma mesh
represents itself as an infrastructure graph** and uses that model to manage
its own identity, storage, connectivity and service placement. External IaC
and infrastructure join through the same contracts. Keep an
immutable **intent revision** and link it to each **resolution**, each
**application record**, and successive **observations**. Evaluate the same
requirements against the expected outcome, the result observed around apply,
and the evidence available now. A change in topology, policy, backend health,
or demand can produce a different realization without changing the intent.
If none is admissible, the intent remains and the graph records what is unmet.

Any IaC artifact can enter as intent at the specificity its author chose. A
pinned Terraform module or Kubernetes manifest is a concrete instruction to a
particular engine; importing it does not make it portable or recover an unstated
business goal. Ozma can carry such an artifact intact, expose selected contracts
around it, and delegate its implementation. A deployment can also be entirely
graph-native, or combine native and delegated components in one resolution.

The payoff is a query Terraform-style drift alone cannot answer: **“Why was
this chosen, what did we actually put in place, what serves this intent now,
and does it still meet the original requirements?”**

## The mesh describes and manages itself

A mesh's graph includes its enrolled peers and principals, credential bindings
and scopes of authority, network attachments, service instances, and the
datasets, replicas and stores that hold its state. The graph's own durable
journal and artifact stores are resources in that graph. A node can inspect
the authorized graph view to answer which peer owns a service, which key binds
that peer today, and where a dataset can be recovered. Mesh membership is a
separate fact from reachability, authority to publish graph facts, and any
grant to act on a resource.

Keep the shared identity, authority, revision, binding and evidence vocabulary
in the SDK. Define typed mesh profiles for **Identity and Trust**, **Data and
Storage**, **Transport**, **Network**, and **Workload**. Identity and storage need native
profiles from the start because Ozma uses them to run itself. An application
can also use the shared types without being a mesh node. Native and external
providers can implement the same scoped interfaces where their semantics match.

### Identity and authority

- Give each mesh and principal a stable, scoped identity. Distinguish a peer
  principal, its running incarnation, endpoint addresses, and key or certificate
  bindings. Routine rotation preserves principal identity through an authorized
  binding change; re-enrollment after loss follows explicit recovery policy.
  Do not infer identity from a network address, display name or key fingerprint.
- Represent enrollment, trust roots, credential bindings, delegation,
  expiration and revocation as attributable, versioned records. Private keys
  and secret values stay in local protected storage. Consumers validate the
  issuer, scope, current authority and applicable freshness policy before using
  a record. A graph edge cannot grant the authority needed to validate itself.
- Keep distinct authorities for enrollment and revocation, data ownership,
  peer observations, and application admission. Reuse the [mesh identity and
  transport](security.md) and target-local admission paths; authenticated
  transport identifies a correspondent but does not validate its claims or
  enlarge its grants. Under partition, cached facts may be shown with their age;
  actions requiring fresh revocation or policy evidence stop when that evidence
  is unavailable. Define any bounded offline permissions explicitly per scope.

### Storage and replication

- Persist accepted intent revisions, authority changes, application receipts
  and observations as durable records or attributable references. A local
  materialized graph view and its indexes are rebuildable from retained
  authority records and snapshots. Store immutable payloads separately by
  digest with scoped access, and keep mutable dataset identity and version
  independent of any replica location or content digest.
- Model a dataset's owner, durability and placement policy, store/replica
  bindings, and evidence of the versions each replica holds. Distinguish bytes
  received, content verified, durable acknowledgement and verified recovery.
  When placement changes, preserve the dataset ID; retire an old replica only
  after the new one meets the declared durability and recovery requirements.
- Use a [distributed observation store](mesh-observation-store.md) for time
  series and change evidence. Record capture and retention apertures and
  collection assignments in the mesh graph. Nodes may retain detailed local
  history, forward a bounded WAL to a durable collector, or keep no history.
- Replicate authorized records and payloads according to policy. Borrow the
  content-addressed storage and reconciliation primitives from
  [Mesh Sync](mesh-sync-plan.md) where appropriate. Keep each writer's causal
  order; do not use file conflict resolution or last-write-wins for revocation,
  ownership, or authoritative state. Serialize exclusive decisions at the
  owning authority; distributed ownership requires a separately specified
  agreement protocol. Observations may converge eventually and disagree; retain
  provenance and report unresolved conflicts. Retain revocation and deletion
  records or authoritative checkpoints so stale replicas cannot revive them.

When policy enables authority failover for an exclusive mutation, qualify the
handover where writes are accepted: the new authority epoch must fence the old
writer, or the old writer must be proven isolated. Otherwise that candidate
handover is inadmissible; the effective policy can still choose another
fulfillment method that does not require transferring authority.

### Bootstrap and recovery

Each node starts from a minimal local bootstrap: its identity credential and
protected key reference, trusted enrollment/recovery roots, an initial peer
or local provisioning path, and a way to open or recover a graph replica.
Use that trust and connectivity to verify and load graph records. The mesh
graph can then describe those same foundations and coordinate changes to them;
it does not authorize its own genesis or require querying a remote graph to find
the only copy of its trust roots or storage locator. Rotate graph storage and
trust bindings using independently recoverable paths and verify the replacement
before retiring the old binding. A single-node mesh uses this same model with
local authority and storage; quorum is a choice for replicated authority, not
a prerequisite for a graph.

## What to borrow

| Project or standard | Pattern to adopt | Ozma design consequence |
|---|---|---|
| [Terraform dependency graph](https://developer.hashicorp.com/terraform/internals/graph), [JSON plan](https://developer.hashicorp.com/terraform/internals/json-format), [refactoring](https://developer.hashicorp.com/terraform/language/modules/develop/refactoring), [OpenTofu plan](https://opentofu.org/docs/cli/commands/plan/) | Reference-derived dependencies, reviewable change sets, explicit unknowns, native identity/state mappings and declared moves | Import native plans as attributed evidence. Keep a separate action DAG and preserve replacement/destruction semantics. Don't make a Terraform state address the graph identity or make a saved plan portable across engines. |
| [Pulumi inputs and outputs](https://www.pulumi.com/docs/iac/concepts/inputs-outputs/) | Outputs carry value dependencies across components | Join systems through typed inputs and outputs. Pending outputs defer dependent actions. Arbitrary source programs stay with their runners. |
| [Kubernetes Server-Side Apply](https://kubernetes.io/docs/reference/using-api/server-side-apply/) and [API conventions for reads and watches](https://kubernetes.io/docs/reference/using-api/api-concepts/) | Field ownership and conflicts, server dry-run, versioned observations and relisting after a watch gap | Preserve ownership where supported and treat provider revisions as opaque tokens. A watch gap means coverage is uncertain until refreshed; an accepted object is not evidence of service readiness. |
| [Crossplane compositions](https://docs.crossplane.io/latest/composition/compositions/) and [KubeVela's OAM model](https://kubevela.io/docs/v1.7/getting-started/core-concept/) | Versioned composition converts observed inputs and desired contracts into resources; operational traits can vary independently of workloads | Publish domain resolvers and target profiles with explicit versions. Delegate a composite as a unit when its control plane owns its internals. |
| [OpenGitOps](https://opengitops.dev/) and [Flux Kustomizations](https://fluxcd.io/flux/components/kustomize/kustomizations/) | Immutable desired revisions, pull reconciliation, dependency readiness, and applied-revision reporting | Treat a GitOps controller as an executor. Track artifact delivery, controller acceptance, and verified outcome separately. A Git commit is not a deployment receipt. |
| [OASIS TOSCA 1.3](https://docs.oasis-open.org/tosca/TOSCA-Simple-Profile-YAML/v1.3/os/TOSCA-Simple-Profile-YAML-v1.3-os.html) and [CUE](https://cuelang.org/docs/concept/the-logic-of-cue/) | Topology requirements/capabilities and substitution boundaries; composable value constraints and explicit conflicts | Let different subgraphs implement a common interface. Intersect admissible values, then evaluate cross-resource predicates. Start with typed predicates rather than adopting a new general-purpose language. |
| [IRTF RFC 9315](https://www.rfc-editor.org/rfc/rfc9315.html) and [W3C PROV-DM](https://www.w3.org/TR/prov-dm/) | Intent assurance as a continuing loop; provenance through entities, activities, and agents | Trace requirements to decisions, actions, agents and evidence. A graph can answer who asserted a fact, when, and from which inputs without requiring RDF. |

## Fit with the SDK and existing IRs

- [Routing intents](routing/intents.md) already separate interpretation,
  resolution and execution. Reuse that lifecycle and open intent kinds. Keep
  infrastructure resources and effect semantics in their domain; do not model
  a cloud database as a media device or a provisioning dependency as a link.
- The [C1 experimental plan](core-plan-contract-c1.md) gives us scoped resource
  identity, candidate admission, source/coverage/freshness checks, and
  requirement-level effect evidence. Align those concepts; C1's session
  records and grants do not authorize infrastructure changes.
- [Network IR](network-ir.md) **is the networking subset of Infrastructure
  IR**. It specializes shared resources, requirements, bindings, actions and
  evidence with topology, protocol, forwarding and policy semantics. A network
  deployment is infrastructure in its own right, including when it carries no
  Ozma traffic. See the [shared contract](#network-ir-as-a-subset).
- **Transport** provides the underlying vocabulary for data carriage across
  physical and logical links, including buses, media links and routed networks.
  Network IR composes transport bindings and adds network policy and forwarding.
- [Device IR](../sdk/spec/prose/device-firmware-core.md) retains its own
  firmware and HAL semantics. Infrastructure intent can consume a Device IR
  capability or artifact reference and record which facts it relied on.
- [Display IR](../sdk/spec/prose/display-widget-library-research.md) provides
  the precedent for stable logical meaning, lowering to a target, and
  reporting exact, partial, or opaque mappings. Carry the original source when
  the graph understands only a subset. Infrastructure adds write ownership,
  staged application and evidence of live effects.
- Put any released JSON Schema, schema IDs, conformance fixtures and generated
  bindings under the [SDK contract and registry rules](../sdk/spec/README.md).
  Keep planning, persistence and executors in the runtime. Validate experimental
  artifacts before registering them; use JSON for documents and the routing
  intent proposal's Protobuf convention for negotiated lifecycle exchange when
  that exchange is specified. Start local rather than requiring a new mesh
  protocol to validate the model.

## Graph and identity

[Person IR](person-ir.md) makes people first-class graph entities with
optional, private, extensible profiles. Identities, preferences, physical fit,
context and permission are separate. A local evaluator can compute a
device-specific setting without exporting the underlying person data.
[Organizations and rules IR](organization-and-rules-ir.md) uses the same graph
for organizations, delegated roles, cases, governing instruments and decisions.
It supports partial models and emergent practices, distinguishing stated rules
from revealed behavior at an observer's aperture without treating an inferred
practice as authority.

[Physical IR](physical-ir.md) supplies Earth-to-device frames, spatial entities,
geometry and physical connectivity. A mesh can refer to a bounded world model
without loading or claiming coverage beyond its aperture.
Across domains, use evidence and representation [sufficient for the question](physical-ir.md#sufficient-for-the-question):
a coarser grain can settle one decision without qualifying a finer claim.

The [concept catalog](infrastructure-concept-catalog.md) gives resources and
intents recognizable names and roles across devices, networks and compute.
Concepts supply overridable defaults; named roles can outlive or precede their
realization. A classification supplies neither evidence nor authority.

[Temporal intents](temporal-intents.md) add lifetime, activation, effect and
continuation semantics to the immutable intent revision. A scheduled or
event-driven application record identifies its occurrence separately from the
definition and resolution. The graph records who owns scheduling and what
evidence qualifies a trigger, guard or outcome.
Standing intents can express [identity-scoped preferences](temporal-intents.md#standing-preferences-belong-to-a-principal),
including units by context. They change the user's interpretation or view
without changing source observations or already accepted quantities.

Use a directed, typed multigraph. The logical view joins authoritative records
by reference; neither physically copying every domain's inventory nor a
particular graph database is a prerequisite.

| Record | Minimum shape and meaning |
|---|---|
| `IntentRevision` | Stable scoped intent ID, immutable revision and digest, author, source references, stable requirement IDs, typed predicates or delegated artifact contracts, preferences and specificity choices. Explicit edits create a revision; changed observations don't. |
| `Resource` / `Interface` | Scoped logical resource, namespaced kind/schema, typed inputs/outputs and their owners. A binding identifies an executor domain, native address, and incarnation when the source supports it. A replacement changes the binding, even when the logical ID or native name stays. |
| `Artifact` | Format/schema, immutable locator and digest, argument/lockfile references where needed; accessible only under the applicable sharing policy. May be native, projected or opaque. |
| `Resolution` | Intent revision, graph inputs used (including selector result revisions), policy frames, resolver/adapter versions, candidates, selected bindings, artifact digests, planned actions, requirements-to-evidence map, validity and approval scope. |
| `ApplicationRecord` | Append-only evidence for an attempt: approved resolution, actor, idempotency keys, preconditions, requested and accepted payload references, actual bindings, per-action receipts and statuses, unresolved work, and references to verification observations. |
| `Observation` | Source and authority scope, subject/incarnation, source revision or cursor, observation and ingestion times, coverage, freshness, and typed facts. The current graph is a projection of these records; contested or missing evidence is visible. |
| `Assessment` | For each requirement: verdict `satisfied`, `violated`, or `unknown`; evidence basis `predicted`, `inferred`, or `verified`; evidence references and residuals. Record the evaluator version and evidence profile that determine what qualifies. |

Core relations: `requires` (consumer → typed interface), `binds_to` (logical
interface → realization), `derived_from` (projection or resolution → source),
`owns` (authority → mutation scope), `realizes` (application → resolution),
and `observes` (evidence → subject). Each relation documents its type and
origin. Only explicit order dependencies, including those induced by required
outputs, constrain the **action DAG for a particular plan**. The overall graph
can contain cycles and shared resources. Split a genuine dependency cycle into
bootstrap/ready phases if the interfaces allow it; otherwise explain the cycle
and block the plan. Sharing a resource does not confer ownership or deletion
rights.

Align logical IDs with `(scope, resource_id)`. Keep provider identities scoped
by their authority boundary (e.g. cluster + Kubernetes UID, or backend/workspace
+ Terraform address with provider resource identity when available). A Terraform
address alone is a locator that can move or be reused. Use explicit aliases or
reviewed binding migrations for known moves. Never merge objects by display
name, DNS name, IP address, tags, or similar-looking native IDs alone.

## User actions and graceful degradation

**User attention is a first-class resource.** If a user says a switch operates
a light, default setup implements that relationship. Ozma selects and
provisions the method within the setup's authority; the user need not choose a
protocol or configure a qualified direct binding as an extra step. On a press,
fulfill the intent through the effective policy. Keep the path inspectable and
overridable. The [interoperability profile](infrastructure-interoperability.md#attention-is-a-resource)
specifies when an unresolved requirement actually needs the user's attention.

**Every user action enters as intent**, including a physical button press,
keyboard shortcut, app control or API request. The action can name only an
outcome (“toggle hallway lights”) or pin how it should be fulfilled (“use the
hallway relay”). An interaction binding maps input directly to a typed intent;
it needs no text interpretation. A node can resolve it from an installed local
profile without contacting a planner. Internal provider operations are steps of
fulfillment, not separate user requests.
Continuous interaction can be intent-bound at session or stream admission;
individual HID reports or media samples stay on the admitted data path.
Separate a setup grant to install or replace bindings from authority to invoke
an installed path. Setup can apply covered operations automatically and record
the installed revision. Invocation uses that revision and does not silently
commission devices or widen the target scope.

**Fallback behavior is an overridable default.** Task and role profiles can
suggest candidate order, timeouts, allowed degradation, and what to do if no
candidate qualifies. Override, remove or replace inherited behavior at the
interaction, installation, intent or occurrence scope. For example, choose
mesh-first, relay-first, a pinned method, or no fallback. Resolve and record the
effective policy and its provenance. Overrides do not confer authority or waive
a hard requirement. Distinguish fulfillment fallback (choose another method)
from authority failover (transfer who may write). Both are policy choices;
when exclusive writes are required, the chosen policy must preserve them.

### Example: direct lights, a bridge, Home Assistant, and a local relay

Bind the touch button to `toggle(hallway_lights)`. The same logical bulbs may
be reachable directly from the switch, through a bridge, or through Home
Assistant. These are separate control paths to explicitly bound bulb identities,
not three copies of the group or one mandatory controller. Model each path's
transport and control capabilities, authority, health, latency and evidence,
plus the relay's electrical downstream scope. For example, a qualified Matter
switch can control a Matter bulb over Thread while Home Assistant observes
the bulb over Matter; a Zigbee switch can use a supported direct binding and
an authorized coordinator can observe reports where the device supports them.
If a bridge exposes the same Zigbee bulb as a Matter endpoint, link the two
representations explicitly rather than creating another bulb or inferring
equivalence from their names. The press creates one one-shot
occurrence. A reusable lighting profile can declare ordered alternatives in
data without custom automation code for the installation:

1. **Choose a qualified control path.** If direct control meets the effect,
   scope and authority requirements, a low-latency profile can prefer it over
   the bridge and Home Assistant even when both are online. Another context
   can prefer or pin either intermediary. Where state evidence allows, resolve
   the group toggle once to an absolute on/off target using the configured
   mixed-state rule. Record that decision before dispatch. Path ranking does
   not mean sending the same command over every path.
2. **Local relay fallback.** If the eligible control paths are unavailable
   before dispatch or known to have had no effect, consider the relay. It
   qualifies only when its circuit scope and operation provide the allowed
   effect. Cutting power can
   extinguish the lights; restoring power only turns them on if their startup
   behavior supports it. The fallback must account for other loads and for
   lost dimming, color or individual control where relevant.
3. **Uncertain result.** If a command may already have acted, do not blindly
   toggle through another path or the relay. Reconcile, or apply a permitted
   absolute action safe across the remaining possible states. Otherwise report
   uncertainty.

Pin the group scope and allowable target resolution for that occurrence. Use
deterministic tie-breaking and a decision deadline in the local profile.
Record which targets each attempted path might have affected; a partial group
timeout is not a failure of every member. Rebinding or recommissioning a bulb
invalidates a stale mapping rather than authorizing a different device.

Separate the **command path** from the **observation path**. The switch can
send directly to the bulb without waiting for a bridge, Home Assistant or a
collector. The switch can publish a command receipt, and the bulb or another
qualified observer can publish the state change. Home Assistant and other
authorized consumers can subscribe or reconcile by readback; correlate records
where supported by logical target, occurrence and source, preserving independent
changes and uncertain attribution. A receipt must not be presented as a state
change. If reporting is temporarily unavailable, the local action can still
complete; other views remain stale or unknown until observations catch up.
Observers and bridges must not reissue a command merely because they receive
its receipt or observe the resulting change.

The node can evaluate that policy locally while disconnected. Record one
occurrence ID, the selected path and rejected alternatives, and the evidence
available for the outcome. Relay acknowledgment is not independent proof of
each bulb's state. In a deterministic specification fixture, model direct,
bridge and external automation paths with test doubles. Assert that an external
subscriber receives a state projection independently of the selected direct
command. Also test a pinned intermediary, offline relay fallback, no fallback,
delayed reporting, and an ambiguous response that must not double-toggle the
group. Use a virtual clock to check deadlines and independence from reporting.
Home Assistant is an example participant, not a fixture dependency. Physical
press-to-effect and press-to-reported-state latency are separate qualification.

## Transport across infrastructure domains

[MQTT I/O](mqtt-io.md) is a first-class bidirectional mesh bridge with
independent ingress and egress apertures. Represent MQTT as brokered messaging
over its actual carrier, and model topic/payload mappings to observations and
intents separately. Any eligible node can host an assigned bridge scope.

Transport here means any defined way to carry data or signals between
endpoints, regardless of protocol layer. Use it for I²C, Thunderbolt,
DisplayPort, Ethernet, IP networks, tunnels, local IPC, and smart-home stacks
such as Matter, Thread, Zigbee, Z-Wave, and Bluetooth LE. A transport may
carry frames, transactions, streams, media, or other typed units; carrying one
kind does not imply general byte-stream or IP connectivity. The SDK should
define a common graph contract and an open registry of namespaced, versioned
transport profiles. A new protocol such as a proposed `IPv8` can declare its
own addressing, units, operations, and semantics without a core enum change.
Until a provider implements those semantics, preserve its descriptor and
observations and leave unsupported planning or execution claims unknown.

| Record | Meaning |
|---|---|
| `TransportProfile` | Defines the carried units, roles and addressing (if any), direction and topology, and typed constraints and capabilities. Profiles can describe transaction semantics, delivery or timing guarantees, capacity, framing, multiplexing, security, and payload visibility where applicable. |
| `TransportAttachment` | Binds a device or service endpoint to a profile and instance: for example a bus controller/target, a DisplayPort source/sink, or an IP interface. It can refer to a Resource Graph port or share its connector with other attachments. |
| `TransportLink` | A scoped data-carrying relationship between attachments, with declared, negotiated and observed characteristics kept distinct. Represent shared media through a bus/segment resource and its attachments; do not imply pairwise paths between every participant. |
| `TransportMapping` | A typed, directed relationship at a real provider boundary: carriage/encapsulation, demultiplexing, bridging or translation. Declare supported input/output units, direction, conditions, information preserved or lost, authority and evidence. Represent multi-input mappings through a mapping resource with explicit ports. |

Enumerate links and mappings separately. Equal connectors, co-located
protocols, and common payload types do not establish a usable edge. For
example, Ethernet can carry a supported IP profile; a dock can expose a
DisplayPort path through a qualified Thunderbolt tunnel; a gateway can map an
authorized network request to an I²C transaction. The last case is a bounded
operation mapping, not arbitrary network reachability to the bus. A main
DisplayPort link and its AUX sideband can share hardware while advertising
different roles and capabilities. A path query follows only explicit compatible
edges and returns its limiting capabilities, unsupported transitions and
evidence gaps. Preserve unknown critical profile semantics rather than
assuming defaults; a known profile without a capable provider is still useful
for description.

Represent these stacks at their actual layers. **Matter** supplies application
interactions (such as On/Off and attribute subscriptions) over IP, for example
over Thread, Wi‑Fi, or Ethernet. **Thread** supplies IPv6 mesh connectivity;
a Thread border router routes IP between networks and does not translate Matter
device commands. **Zigbee** has its own network and application stack, including
direct device or group bindings where supported. Sharing IEEE 802.15.4 radio
technology does not make Zigbee and Thread interchangeable. A Matter-to-Zigbee
bridge maps supported device functions and reports; it is a semantic mapping,
with explicit coverage and evidence, rather than a transparent transport link.
Record commissioning, membership, and interaction authority separately from
mere reachability, including which Matter fabric or Zigbee network is in scope.

**Worked path: Thunderbolt → DisplayPort → audio.** A qualified dock
terminates a Thunderbolt tunnel and exposes a DisplayPort link. That link
carries video and an embedded digital audio stream, which a compatible sink
extracts and exposes at a typed audio output. The graph can follow the audio
end to end while distinguishing its carrier from the signal it carries:

```text
Thunderbolt link
  └─ tunnel termination at dock → DisplayPort link
       └─ embedded audio → sink demultiplexer → digital audio output
                                                └─ DAC → analog audio output (if present)
```

Record the tunnel, embedded stream and extraction as distinct typed mappings.
The audio path can be queried for constraints such as channel count, sample
rate and format. Its feasibility depends on the actual tunnel, the negotiated
DisplayPort link, and the sink's audio capabilities. A video-capable path does
not prove audio availability, and an analog output requires a bound converter.
If the user asks to play audio at that sink, the intent need not name any of
these carriers; the resolution can explain exactly how the selected chain
delivers it and report missing evidence at the relevant stage.

Apply aperture at both the link and the path. An intent can pin the protocol,
connector or gateway, or specify the required carried unit and end-to-end
effects while leaving the carrier open. Resolve per-link capabilities against
policy and measured facts, then compose according to each mapping's semantics.
For example, bandwidth can be bottlenecked by a link or shared segment, and
encryption of one leg does not imply end-to-end confidentiality. Keep data and
management paths distinct. Tie evidence to the actual attachments, mapping
revisions and observations, both at application and now.

Network IR uses this model for the data plane and adds domain semantics: traffic
selectors, forwarding, enforcement and reachability across hops. It can apply
to a non-IP network where a qualified profile supplies those semantics. Device
IR can bind an I²C program to a transport attachment without handing control of
bus operations to Network IR. The media router can project `Port`/`Link` edges
and assemble pipelines over compatible paths. The existing stream-plugin
interface remains useful for media but is not required of transports that can
only transact, observe, or carry opaque data.

### Full protocol models and reduced node profiles

Ozma should maintain a **full, versioned source model for each protocol it can
describe**, as part of the Ozma catalog and SDK contract. Capture behavior as
accurately and completely as available specifications, measurements and rights
permit: units and encodings, roles, state transitions, timing, negotiation,
errors, security, variants and mappings to other protocols. Record sources,
tested coverage, implementation deviations and unknowns. A complete available
description is independent of whether Ozma has a provider that can execute it.

The default node ships a **deterministically reduced profile** for its use
case, generated from the full models rather than maintained as a separate
description. An aperture can select by target, protocol and version, role,
operation, fidelity, and the guarantees needed for its intents. A display node
may need to decide whether a dock can carry a particular audio stream and
whether the sink can extract it, without carrying the tunnel's full framing,
state machine or diagnostic vocabulary. An SDK analyzer or qualification node
can use a wider aperture from the same catalog. Build profiles can narrow what
a node can understand or execute; runtime policy and negotiated capability can
narrow what it may do further.

Make reduction a reproducible build step:

1. Pin the source model digests, aperture revision, target facts used for the
   build, and reducer version. Select the exposed operations, predicates and
   guarantees; take the dependency closure across profiles and mappings.
2. Keep the semantics needed to decide those predicates and perform those
   operations, including applicable defaults, limits, rejection conditions
   and required evidence. A derived summary is valid only for the decisions it
   preserves. If that cannot be shown, retain the relevant detail or mark the
   affected decision unsupported. Omitted detail never expands capability or
   becomes permission, a wildcard, or proof of absence.
3. Emit canonically ordered artifacts with stable references to the full model,
   plus a manifest of source and output digests, aperture, retained coverage and
   residuals. The same pinned inputs yield the same bytes. Check that a reduced
   profile agrees with the full model on every conformance decision it claims
   to cover, and makes no additional positive capability claims. Fixtures
   demonstrate specific cases; document the reduction rule and its assumptions
   before claiming agreement across a broader input domain.

Keep the full descriptions available through the catalog; provision broader
profiles explicitly when needed. Record the exact reduced artifact and its
source versions on resolutions and receipts so that “as applied” remains
explainable after a node or catalog upgrade. Present observations use the
currently bound profile and its declared aperture.

## Network IR as a subset

Use the same lifecycle for a standalone network intent and a network component
inside a broader deployment. Infrastructure IR owns the shared record shapes,
identity, coordination, approval and history; Network IR defines the typed
payloads and evaluates their meaning. Network adapters can retain their local
storage and native operations. Expose or reference their records by the same
IDs rather than issuing a second intent or keeping a competing history.

| Shared Infrastructure IR record | Network specialization |
|---|---|
| `IntentRevision` / requirement | Scoped traffic contract: permit or prevent initiation for a defined selector, direction, endpoints, protocol and connection state. Retain any rules, VLANs or enforcement points pinned by the author; pin the profile revisions and evaluation semantics. |
| `Resource` / `Interface` / binding | Network devices, interfaces, segments, forwarding domains and enforcement points. Relate interfaces to Resource Graph connectors/ports and compute attachments by explicit, observed bindings. Scope identifiers such as ifindex or VLAN ID to the applicable domain and track instance lifetime separately. |
| `Resolution` | Network IR lowers the contract against topology and target capabilities. Retain the evaluated path, stage order, defaults and transformations where relevant. Return candidate operations, dependencies, mapping fidelity, residuals and evidence needed for each effect. A compute or endpoint rebind changes these derived facts while the authored traffic contract stays fixed. |
| `ApplicationRecord` | An approved network action references the same intent and resolution as the rest of the deployment. The owner records acceptance, persistence/readback and recovery separately. An external controller can supply receipts for its own scope; a read-only projection has no apply receipt. |
| `Observation` / `Assessment` | Retain distinct configuration, operational forwarding and probe facts. `permitted` / `denied` / `indeterminate` describes traffic; `satisfied` / `violated` / `unknown` describes the authored requirement. Preserve both. |

For an allow requirement, sufficiently evidenced permission supports
`satisfied`; for isolation, sufficiently evidenced denial for the full declared
selector supports `satisfied`. A qualifying counterexample supports `violated`.
An indeterminate result, stale evidence, or evidence too narrow for the claim
gives `unknown`. Preserve `predicted`, `inferred` and `verified` as the evidence
basis and apply the requirement's evidence profile. An exact mapping can leave
forwarding unknown; a measured result for one flow cannot establish denial for
a broader selector. Use the same requirement ID and evidence profile to assess
the application window and current graph.

Reconcile network changes through the owner of each field or operation. If a
Kubernetes controller owns cluster policy, a network adapter can project or
assess it; changes go through the authorized cluster writer. If a Terraform
workspace owns a firewall rule, send an approved change through that workspace
or report the ownership residual. A workload grant, a network observation, or
a route chosen for Ozma traffic cannot authorize a network write.

Represent both data and management paths in the plan. If a step depends on a
path it may change—including the path used to send its own request or receive
its receipt—verify continued management reachability or require qualified
recovery, such as an independent management path or confirmed commit. Gate
actions on required intermediate effects: create a replacement privately,
verify its policy, switch traffic under its own authority, then verify the
stable endpoint. Block if the adapter cannot preserve required isolation during
the transition; checking the final topology alone is insufficient.

## Aperture: specificity is per dimension

An author can commit to a provider in one dimension, leave placement open in
another, and keep the contents of a third opaque. For each dimension, carry a
typed constraint (exact, allowed set/range, or open) and optional ranked
preferences. Distinguish **open by choice** from **unknown because the source
cannot be inspected**. Track fidelity per mapped fact: `exact`, `semantic`
(equivalent for a named contract), `partial`, or `opaque`. These are independent
of whether a fact is fresh and of who has the authority to act on it.

| Dimension | More abstract | More specific |
|---|---|---|
| Workload | Serve a versioned HTTPS contract | Pin an image and command, a Kubernetes object spec, or an IaC bundle digest |
| Placement | Any site meeting location and policy constraints | Cluster, namespace, availability zone, node selector, or host identity |
| Topology and data | Depend on a typed storage or connectivity contract | Pin an existing volume, failure domain relationship, VLAN, or Network IR policy |
| Network forwarding | Require scoped reachability and isolation | Pin a protocol/profile, enforcement point, ordered rule set, or native policy artifact |
| Implementation detail | Expose only contract inputs/outputs | Project recognized native properties, or represent the full supported subgraph natively |

Compute the feasible aperture from hard intent constraints, executor/target
capability and applicable chosen, forced and negotiated frames, retaining the
[provenance, residual and recourse model](aperture-policy.md). Then evaluate
relational constraints such as distinct failure domains, or storage reachable
from every eligible workload location. Independent per-dimension intersections
are necessary but may admit invalid combinations. Rank only admissible
candidates; keep the current valid binding by default unless policy provides a
reason to move. Unsatisfiable or unknown critical facts produce residuals;
preference changes, provider defaults and graph updates cannot relax an intent
requirement. A policy frame can narrow what is feasible, but changing a hard
requirement needs a new intent revision.

Keep **specificity**, **visibility**, and **authority** separate. A reader may
see only a coarse view of a precise deployment; redaction must not turn a
constraint into a wildcard or imply absent state. Carry unknown extensions and
opaque payloads by digest without interpreting them. Unknown critical semantics
block Ozma's own decisions that depend on them. A capable authorized executor
may still handle an opaque payload under a declared contract; Ozma can only claim
the effects for which it has evidence. An opaque artifact's original bytes and
its normalized projection have distinct digests. The projection never silently
rewrites the source.

## Mapping, execution, and assurance

1. **Interpret/import.** Record what is authored, what is extracted from
   source, and what is a suggested interpretation. Pin the original artifact
   and any render inputs. Turning a suggestion into a hard requirement is an
   explicit author decision. An inventory snapshot alone cannot reconstruct
   intent.
2. **Resolve.** Evaluate against the relevant graph read set and policy, lower
   through versioned adapters, and retain why candidates were accepted or
   rejected. Map each requirement to expected bindings and checks or to a stated
   residual. A plan's admission prerequisites must be established before writes;
   expected postconditions can only be verified after application. Declare any
   pending output as a dependency and gate actions that use it.
3. **Admit.** Bind approval to a candidate and its meaningful effects: executor
   and scope, artifact digest, mutations, authority, destructive effects and
   validity. Recheck permissions, ownership, applicable policy and relevant
   observations immediately before committing, using native preconditions where
   available. Include the relevant selection scopes so adding an eligible
   resource or an ownership conflict can invalidate a resolution when it matters.
   Unrelated graph edits should not invalidate it. Changed actions or authority
   require re-resolution and approval unless explicitly covered by a bounded
   reconciliation policy. Mark plans with weaker execution guarantees as such.
4. **Apply and record.** Write the attempt ID before dispatch; use native
   idempotency or deterministic identities where possible and serialize mutations
   at the owning scope. Journal individual actions as dispatched, accepted,
   rejected, skipped or uncertain. Preserve the backend's accepted configuration
   or report its readback coverage. On timeout or crash, reconcile by correlation
   or native readback before retrying. Partial application is a durable result;
   resume or compensate only with authorization and revalidation. Executors in
   different systems do not share a transaction. Preserve data-retention and
   teardown obligations independently of rollback of an application attempt.
   An observed resource is not automatically adopted. Declare what is retained,
   deleted or transferred on replacement or relinquishment, including shared
   dependencies and data. Never infer deletion from incomplete inventory.
5. **Observe and reassess.** Bind observations to the correct incarnation and
   required evidence scope. Evaluate intent and record what the evidence shows.
   Re-resolve on relevant graph changes; use explicit observe-only, propose, or
   bounded auto-apply policy. Debounce transient churn; enforce move budgets
   and require separate approval for destructive changes or ownership transfer
   unless expressly covered by the applicable policy.

Adapters may independently support import/project, plan/validate, apply or
delegate, and observe/verify. Advertise supported kinds and schema versions,
coverage, ownership granularity, and execution guarantees. A native executor
consumes typed graph operations. A Kubernetes delegate consumes an immutable
manifest or bundle (generated or original) and yields native receipts, status
and observations. In direct mode use a scoped field manager without automatic
conflict takeover. In GitOps mode send the artifact/reference to the owning
controller and observe its applied revision; avoid a competing direct writer.
For Terraform/OpenTofu, use read-only plan/state projection first. If execution
is added, use the same native runner, workspace, provider locks and state
authority for plan and apply. The graph never becomes a second state writer.

For a remote delegate, route a request referencing the intent, resolution,
artifact digest, destination scope and attempt ID to a participant advertising
the required executor profile. That participant verifies and admits it locally,
fetches or receives the artifact, and publishes correlated receipts and typed
outputs. Delivery, acceptance and outcome verification are separate events.
Exports from an independently managed graph can use the same interface: publish
the contract, binding, provenance and evidence the consumer may see, with no
requirement to publish the provider's internal graph or give the consumer
control. A consumer can pin an exported binding or explicitly accept rebinding
within stated bounds.

Treat artifacts, runner identities, and output channels as separate trust
boundaries. Use scoped credentials, restrict artifact access at both ends, and
attest which executor applied which digest. Native plans and state can contain
sensitive values: keep them in restricted stores and publish references and
authorized projections. A secret output is a scoped secret reference or a
brokered binding, not a value in the general graph. Evidence from another system
authorizes no writes by itself.

### “As at application” and “as at now”

Use the [device state evidence model](device-state-evidence.md) for unobservable,
cached, actively polled, and independently changed properties. Presence,
command delivery, and confidence in current state are separate; an estimate can
retain plausible or last-known values even when no outcome is verified.

Keep the exact approved resolution, the per-action accepted state, and the first
qualifying verification window as distinct records. Record both the bounded
window and its coverage: there may be no consistent global snapshot during a
multi-system apply. Pending or failed verification stays visible; evidence
first obtained hours later may assess the live state but cannot backfill what
was known at application. Late-arriving evidence about that window can be
recorded as a separate assessment with its own ingestion time. Never overwrite
prior receipts or assessments. At minimum, retain the original assessment and
create a new one if re-evaluating historical evidence with a newer evaluator.

“Now” means **latest admissible evidence for this requirement**. Expose source,
age, coverage and consistency bounds; require an explicit allowed skew where a
claim relies on observations from multiple systems. Incremental watch streams
are useful but insufficient after gaps or resets until refreshed. Report
inaccessible, stale, conflicting, and verified-absent observations separately;
missing observations do not prove deletion. Evaluate each comparison at the
level where the domain defines equality:

| Compare | Question it answers |
|---|---|
| Intent revision → intent revision | Did what the author asked for change? |
| Resolution → accepted implementation | What defaults, substitutions, conflicts, failed or skipped actions occurred at application? |
| Last applicable receipt → current implementation | Which owned fields, bindings, unmanaged parts or runtime dependencies changed? Is replacement expected under a delegate's contract? |
| Intent → outcomes at application and now | Did it ever meet the requirement, does it meet it now, and what supports either answer? |
| Current implementation → newly resolved candidate | What should change next, why, and under whose authority? |

One event can have different answers across comparisons. An autoscaler changing
a replica count within its assigned range can be a legitimate implementation
change. A stable manifest with a broken service endpoint is an outcome failure
without a manifest diff. An observation gap may make either verdict unknown.
Retain a time-ordered lineage per intent so that a later apply can supersede an
earlier one without erasing its explanation or partial effects.

Record whether supporting evidence can still be retrieved. An assessment can
retain its dated conclusion, provenance and evidence digest after raw evidence
expires; mark that limit rather than claiming the check is still replayable.

## Worked example: one service across three systems

An operator wants `inventory-api` available over private HTTPS at a stable
service name. They fix the image digest, require an EU site, and leave compute
backend and replica topology open. They prefer the existing site. The declared
checks are an authorized private success probe and a network-policy evidence
profile for isolation; a green workload status alone satisfies neither.

| Stable requirement | Resolved obligation | Evidence used at application and now |
|---|---|---|
| `workload.image` | The selected executor runs the pinned image digest. | Runtime image identity for the bound service, distinct from the submitted manifest's image field. |
| `placement.eu` | Bind the workload to an eligible EU location. | Trusted location facts for the bound host or eligible cluster placement, with scope and freshness. |
| `endpoint.private` | Serve HTTPS at the stable name; limit reachability to the approved network scope. | A correlated private success probe plus scoped Network IR isolation evidence. A failed public probe alone cannot establish isolation. |
| `database.contract` | Consume a compatible database binding under the allowed authority. | The OpenTofu output's scoped identity and version, the consumer binding, and an authorized compatibility/readiness check. |

```text
inventory-api@r7
  requires private_https@1 and database_connection@1
  ├─ workload: Ozma native service or Kubernetes manifest delegate
  ├─ database_connection: OpenTofu-managed DB output + scoped secret reference
  └─ private_https: Network IR policy subgraph + endpoint probe
```

OpenTofu supplies the database contract; its provider-specific internals remain
outside the workload graph. The workload adapter consumes that output only
after its identity, locality, grant and interface version are validated. Network
IR verifies reachability for the selected binding. Contracts compose even
though none of these systems needs to parse the others' configuration. If a
site can't reach the same database, the resolver reports a residual; it does not
infer permission to copy data or create a public route.

- **Application A1:** the graph selects a native participant. The journal
  records the service binding, accepted image and endpoint. Fresh network and
  endpoint checks verify the declared requirements during A1's window.
- **Graph change:** the native host becomes unavailable. New evidence shows the
  endpoint is failing; `r7` and A1 are unchanged. The resolver finds an eligible
  EU Kubernetes namespace and emits a new candidate with the same typed inputs.
- **Application A2:** after admission, the graph sends the pinned Kubernetes
  bundle to its delegate. Acceptance and readiness arrive separately. After
  verifying the replacement, change the stable endpoint binding under its own
  authority and verify again. The history explains any outage during the change.
- **Now:** the cluster replaces individual pods under its own controller. The
  observed realization changes with no intent edit; current evidence can still
  verify `r7`. If network evidence expires, isolation becomes unknown even if
  the private probe stays green. If the author pins this particular cluster or
  manifest digest, that is a new, narrower intent revision.

## Proposed delivery and acceptance

| Slice | Deliverable and gate |
|---|---|
| **0. Native mesh foundation** | Project and persist a single-node mesh's own principal, credential binding, graph journal and dataset/store binding using existing local bootstrap inputs. Restart and rebuild the view from durable records. Extend to two peers: authorized key rotation preserves principal identity, replica relocation preserves dataset identity, fresh revocation gates mutation during partition, and reconnect cannot revive revoked or deleted state. Keep bootstrap and recovery available while rotating credentials or relocating a replica. |
| **1. Replayable model** | Local fixtures for one intent, a native candidate, a Kubernetes delegate, a pre-existing OpenTofu output and Network IR evidence. Resolve twice over different graph inputs with identical intent bytes; obtain different bindings and the same requirement IDs. Replay both timelines and query historical vs current verdicts. Include unknown/redacted/pending output, unrelated graph edit, native identity replacement, and unsatisfiable constraint cases. Preserve the digest of an opaque artifact through a round trip. |
| **2. Read-only adapters and explain** | Project a native fixture, Kubernetes objects/watch data and a sanitized OpenTofu plan. Show source/projection fidelity, dependencies, scope and current/applied differences. Demonstrate a stale or conflicting observation, missed watch history, an outcome failure without configuration drift, and a change that preserves satisfaction. No runner needs to acquire infrastructure write access for this slice. |
| **3. Controlled native and delegated apply** | In an isolated lab, run the same workload contract through a narrow native executor and a Kubernetes deployment delegate. Demonstrate field conflicts without takeover, expired approval, stale preconditions, acknowledgement without verification, a timeout/partial apply with a convergent retry, and a verified rebind with the same intent revision. Keep the DB contract read-only. Publish the SDK contract only once a domain consumer and both implementations agree on the fixtures. |
| **4. Wider federation** | Add GitOps and reviewed Terraform/OpenTofu execution only after verifying per-executor ownership, evidence, and retry guarantees. Add packaged resolvers and policy-bounded automation once provenance and per-domain failure behavior are qualified. |

Share the [Network IR conformance fixture](network-ir.md#first-acceptance-slice)
across the standalone network and workload views. Assert that an attachment
rebind preserves requirement IDs but invalidates evidence tied to the old
attachment; missing enforcement evidence leaves isolation unknown. Before
enabling coordinated writes, reject a planned cutover with forbidden exposure
or loss of the management path without qualified recovery, and test that an
externally owned policy can only be changed through its authorized writer.

Add a transport fixture with an Ethernet/IP stack, a Thunderbolt/DisplayPort
tunnel with audio extraction, and a network-to-I²C gateway. Enumerate the
typed edges, distinguish video-only from audio-capable sinks, reject a
nonexistent bridge and an unsupported reverse direction, and round-trip an
unknown transport profile without claiming an executable path. Rebind one
logical endpoint and verify that the intent stays fixed while the selected
transport path, effective capabilities and evidence change.

Generate a default-node profile and a wider diagnostic profile from the same
Thunderbolt/DisplayPort/audio source models. Rebuild each from identical pinned
inputs and compare artifact digests. Both must agree on supported audio paths
and reject the video-only sink; the default profile must report an omitted
tunnel diagnostic as unsupported rather than guessing. A retained constraint
whose prerequisite was excluded must pull that prerequisite into the profile
or leave the affected decision unsupported.

Start with the native mesh's identity and storage profiles and a versioned
local journal. Use the workload contract and a bounded set of predicates to
exercise cross-domain composition. The initial SDK review should settle
identity authority and incarnation handling, durable record and replication
semantics, minimum evidence for negative assertions, and which actions can be
approved for unattended re-resolution. Prove the same lineage for Ozma's own
resources and a delegated workload: **requirement → resolution → applied
binding → current evidence**, including a second binding for the same intent.
