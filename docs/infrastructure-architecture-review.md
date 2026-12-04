# Infrastructure IR architecture review

**Finding:** the proposals form a coherent architecture around stable intent,
replaceable realizations, and evidence. They are ready for a deterministic
conformance prototype, but not a stable SDK release. The smart-switch example
now tests the architecture from **setup** through **use**: the user names the
effect, Ozma installs an admissible path, a press executes locally, and state
reports independently. The main gaps are the scope of setup authority,
replacement of an installed path, and the distinction between an eligible path,
an installed path, and an effect verified for the current occurrence.

The [Ocelot follow-up](infrastructure-ocelot-review.md) adds concrete tests for
observer-relative evidence, residual-driven probes and isolated plan evaluation.
The [interoperability profile](infrastructure-interoperability.md) turns the
framework comparisons into proposed adapter dimensions and a cross-provider
conformance matrix. Ozma's contribution is reusable, deterministic setup and
execution across different systems, including ones that already offer direct
paths but do not select or provision them in a typical setup.
The [SDK migration plan](sdk-reference-standard-plan.md) defines how these
decisions become part of the same reference as the existing routing and IR work.
The [ambient assistance review](ambient-assistance-review.md) uses fictional
computers as a product test for context, proportionate answers, memory and
cross-domain follow-through.
The [comfort and building operations review](comfort-and-building-operations-review.md)
adds standards-backed profile dimensions and deterministic gates for occupants,
indoor environmental quality, controller handover and energy verification.
The [institutional model review](institutional-model-review.md) checks loose
organization models against rules-in-use research and process mining, including
multi-object events, partial trace coverage and decision-time information.

## What belongs together

Use a single set of scoped identities, intent revisions, resolutions, attempts,
observations and assessments. The graph is a logical view over these records:
it does not require a graph database, a globally consistent snapshot, or a
universal executor. The mesh is its first consumer, including identity, storage
and bootstrap. Network specializes Infrastructure IR and uses Transport edges;
Transport describes carriage and mappings, not every network policy. The
concept catalog provides human meaning and defaults; it neither verifies
instances nor grants authority. Temporal intent supplies occurrence semantics;
the observation store supplies the evidence by which occurrences and effects
are assessed. None needs an independent copy of the shared lifecycle.

| Boundary | Decision |
|---|---|
| State and time | Keep desired intent, resolved configuration, dispatch/acceptance, realized state and observed outcome distinct. Track subject incarnation, event time and when evidence became available. Expose `unknown` and its reason. |
| Four uses of aperture | Authoring specificity says what can vary; feasibility intersects qualified capabilities and policy; build reduction defines supported decisions; visibility and retention govern which evidence a consumer receives. Keep their receipts and failure reasons distinct. A redacted fact is not an unconstrained property. |
| Ownership and replication | An authoritative publisher commits decisions in a defined scope. Other replicas store or observe those decisions. A collector, another planner, or a valid mesh identity cannot take ownership by writing newer data. |
| Composition | Typed interfaces and semantic mappings bridge domains. A deployment DAG orders actions and checks for one resolution. A standing rule is a durable definition that produces occurrences and action DAGs, not a permanently running apply. |
| User interactions | Discrete actions map to typed intent; continuous input uses an admitted session or stream. A light switch evaluates preloaded local policy on the command path. Mesh reporting, collectors, text interpretation and global graph queries stay off that path unless the author requires them for the effect. |
| Multiple control paths | A direct, bridged or MQTT command can target the same logical effect. Select a path per effect target; distinguish an attempted path from the independently selected observation path. More than one view or receipt does not mean more than one bulb or more than one effect. |
| Attention | Default setup implements the selected intent using qualified paths within its authority. An open method does not create a user choice between transports. Keep implementation inspectable and ask only for material decisions the setup cannot resolve. |

## Whole-system review after Physical, Person, and Organization IR

**The architecture still composes.** Physical IR describes the world at the
needed grain; Person IR supplies optional private context and preferences;
Organization IR describes roles, cases, and stated or revealed practices.
All three use the same core. None needs a complete world model, universal
person profile, formal process for every activity, or its own execution engine.

The biggest remaining risk is a handoff between profiles silently treating
one kind of fact as another. The SDK needs shared boundaries more urgently
than more domain types:

| Boundary to prove | What must survive a projection or handoff |
|---|---|
| **Reference versus identity link** | An account, badge, occupancy signal, employer role, and person are not synonyms. A local binding can relate them only in an authorized scope. A device recommission or role expiry invalidates the relevant link without rewriting past observations. |
| **Different kinds of state** | An intended state, accepted command, device report, modeled estimate, case event, and verified effect are separately attributed. A shared event can refer to several objects without being counted several times. Coarser projections retain coverage and cannot turn missing evidence into absence. |
| **What was known when** | Preserve effective time, observation/event time, ingestion time, and when the actual decision-maker could use the evidence. A replay with later evidence is a new assessment, even if it examines the same historical interval. Do not assume data visible to today's auditor was available to the original actor. |
| **Private inputs versus shareable results** | Authorize reading, use, derivation, disclosure and actuation separately. A seat preset, time-series rollup, or cross-case aggregate can reveal private inputs when joined with other data. Applying a visibility aperture to source fields alone is insufficient; enforce policy on derived results and document retention limits once disclosed. |
| **Defaults versus governing authority** | An identity preference, building profile, observed convention, and protocol default are not mandatory rules. Resolve conflicts by scoped policy and provenance. A process discovered from behavior does not obtain authority to sanction, approve, or amend a rule. |
| **Answer versus command** | “Will it be hot?” can be answered from a forecast at a sufficient grain. “Keep the room comfortable” is a standing intent only if accepted as such, and actual window/HVAC control requires the relevant admission. A simulated or advisory result cannot become an actuator command by being published. |
| **Composition versus guarantees** | Physical, environmental and infrastructure forecasts can inform joined plans. A lower-level effect still needs its own coverage: a site saving is not a verified comfort outcome, a person-reported preference is not a shared-space grant, and a rules-in-use model is not the formally adopted policy. |

### Readiness and ordering

Keep profile breadth **representable** without treating it as a launch
requirement. The smallest coherent contract is scoped identities and bindings,
native intent plus declared evaluation policy, authority and disclosure,
application records, and evidence with explicit time and coverage. It must work
with partial, opaque and unobserved subjects. A simple record envelope and
several profile examples are preferable to encoding the full catalog first.

Use the switch fixture below to exercise setup, local dispatch, fallback and
reporting. Then add three small **cross-profile** fixtures, rather than one
huge digital twin:

1. **Person + Physical + advice:** answer “hot this afternoon” using a forecast
   in the viewer's preferred unit; compute a bounded desk or seat setting
   locally without disclosing profile inputs. Verify an advisory result never
   actuates a device and that different visibility produces no shared identity
   or inferred preference.
2. **Physical + energy + evidence:** use a fixed forecast and an occupant
   comfort intent to select a permitted intervention under a simulated feeder
   constraint. Compare a modeled outcome with later observations and retain
   evidence gaps. A grid request cannot waive indoor constraints or local
   interlocks. This can be a single site with synthetic profiles; no full grid
   simulator is required.
3. **Organization + security + temporal intent:** replay a case involving a
   scoped role, multiple objects, one informal handoff and a late record. Show
   stated policy, observed behavior and inferred practice separately under two
   apertures. A late record cannot authorize a historical action, and adoption
   of a practice is a separate authorized event.

Conformance passes when identical pinned native semantics and policy give
repeatable results and mandatory boundaries hold across different admissible
policies. Natural-language interpretation, comfort solvers, process discovery
and provider internals are not prescribed. Live hardware, institutional
integration, real-world model accuracy and performance are separate gates.

## Review against the product principle

| Principle | Architecture test |
|---|---|
| **Easy things automatic** | Bind the switch to the light group once. Default setup discovers, qualifies and installs a preferred path under the granted scope. Leaving the method open must not create a second approval step for routine setup or a prompt each time the action runs. Prefer the existing path if changing it offers no relevant gain, not because the user would have to configure an alternative Ozma can install itself. |
| **Hard things easy** | When a requirement cannot be met under existing scope, show the smallest material choice: e.g. use only the named bulbs or explicitly include the relay's larger circuit. Explain what changes for the user, including reduced verification or loss of dimming. Keep the existing authorized path usable if one qualifies. |
| **Amazing things possible** | Allow explicit path pinning, custom typed mappings, bounded fallback policies and cross-provider workflows. Interpret them through the same lifecycle and evidence rules. Extension can add ways to achieve an outcome; it cannot silently widen authority. |

One recurring risk is using “automatic” as a single phase. The spec needs
three distinct decisions even though a user can see one action:

1. **Understand the outcome.** Store the logical target, temporal behavior and
   any constraints on method. Defaults can select a method; they cannot edit
   the requested outcome. Keep name resolution separate from physical identity.
2. **Install the binding.** Under a scoped setup grant, resolve, apply and verify
   the path configuration and record where it is installed, what it depends on,
   and how to replace or remove it. Retain an existing admissible path during
   replacement when policy and the provider allow it. An authorization for
   ordinary use of the switch is not permission to enroll new devices or widen
   the target group. A missing setup acknowledgement requires reconciliation;
   it cannot justify publishing a profile as installed. A setup plan and its
   receipt can exist without the user reviewing each action.
3. **Execute the occurrence.** Run against the installed policy and scoped
   authority. A press should not perform commissioning or wait for a global
   planner as an implicit fallback. The switch may use another already-installed
   path. Report per-target effects, level of verification, and delayed evidence
   independently. An installed binding proves neither continued reachability
   nor that this occurrence succeeded.

Treat the observation/reporting goal separately from the actuation goal. In the
normal light-switch profile, reporting is asynchronous; a different intent can
make an observable outcome or a verified audit trail a hard requirement. In
that case a no-feedback path may be inadmissible, rather than silently being
treated as equivalent. A low-latency default must not redefine what a user
actually asked to verify.

## Comparison with comparable systems

| Primary source | What the comparison adds to Ozma |
|---|---|
| [Terraform JSON plans](https://developer.hashicorp.com/terraform/internals/json-format), [Crossplane managed resources](https://docs.crossplane.io/latest/managed-resources/managed-resources/), [Kubernetes Server-Side Apply](https://kubernetes.io/docs/reference/using-api/server-side-apply/) | Preserve unknown planned values, distinguish observation/adoption from mutation, and make deletion, retention and management ownership explicit. Support adapter-specific granularity: Kubernetes field ownership does not imply every backend can manage fields independently. |
| [YANG Network Management Datastore Architecture, RFC 8342](https://www.rfc-editor.org/rfc/rfc8342.html), [AWS IoT Device Shadows](https://docs.aws.amazon.com/iot/latest/developerguide/device-shadow-document.html) | Preserve intended versus operational state and origin. A shadow's version orders updates to the shadow; it does not establish when a device sampled the real state. Older or cached reports can remain useful without taking precedence. |
| [Temporal workflow definition and replay](https://docs.temporal.io/workflow-definition), [Home Assistant automation modes](https://www.home-assistant.io/docs/automation/modes/), [iCalendar, RFC 5545](https://www.rfc-editor.org/rfc/rfc5545.html), [CloudEvents](https://github.com/cloudevents/spec/blob/v1.0.2/cloudevents/spec.md) | Replay persisted decisions and recorded activity results, rather than running past side effects again. Specify overlap (`drop`, `restart`, `queue`, `parallel`), capacity, recurrence exceptions and occurrence identity. Qualify event IDs by source; an event ID by itself says nothing about completeness. |
| [Prometheus remote-write tuning](https://prometheus.io/docs/practices/remote_write/), [OpenTelemetry metrics data model](https://opentelemetry.io/docs/specs/otel/metrics/data-model/), [Thanos compactor](https://thanos.io/tip/components/compact.md/) | A finite WAL can lose unsent ranges. Define counter resets, delta versus cumulative semantics and compatible aggregation. Retain raw and rollup resolutions independently; deduplicate replicas before counting and keep reporting budgets explicit. |
| [SPIFFE concepts](https://spiffe.io/docs/latest/spiffe-about/spiffe-concepts/), [Raft](https://raft.github.io/raft.pdf), [OPA decision logs](https://www.openpolicyagent.org/docs/management-decision-logs) | Distinguish a trust domain and workload credential from mesh resource ownership. If replicated authority is needed, use a qualified coordination protocol. Audit policy decision IDs and revisions while masking sensitive fields in decision logs. |
| [MLIR dialect conversion](https://mlir.llvm.org/docs/DialectConversion/), [SLSA provenance](https://slsa.dev/spec/v1.0/provenance), [YANG Library, RFC 8525](https://www.rfc-editor.org/rfc/rfc8525.html) | Specify conversion targets and legal/unsupported operations, record reproducible build inputs and build provenance, and negotiate exact schema/profile capabilities. A catalog revision or passing fixture alone is not proof of semantic equivalence. |
| [SKOS](https://www.w3.org/TR/skos-reference/), [TOSCA](https://docs.oasis-open.org/tosca/TOSCA-Simple-Profile-YAML/v1.3/os/TOSCA-Simple-Profile-YAML-v1.3-os.html), [Home Assistant fan](https://contributors.home-assistant.io/core/entities/fan/) | Keep labels and mappings independent of concrete implementation and optional features. Make type/default conflicts and portable substitution requirements explicit without requiring a general-purpose reasoner. |
| [ROS 2 deadline, liveliness and lifespan](https://design.ros2.org/articles/qos_deadline_liveliness_lifespan.html) | Distinguish what a publisher offers, what a consumer needs, and when delivered data expires. A live connection does not imply fresh property observations or an admissible end-to-end path. |
| [OASIS MQTT 5.0](https://docs.oasis-open.org/mqtt/mqtt/v5.0/os/mqtt-v5.0-os.html), [Home Assistant MQTT](https://www.home-assistant.io/integrations/mqtt/) | Respect retained-message and session behavior; distinguish discovery, state, commands and availability. MQTT packet IDs and bare Home Assistant payloads are not stable intent IDs or user identities. Provide a compatibility profile with weaker, explicit attribution and retry guarantees. |
| [CSA Matter](https://csa-iot.org/all-solutions/matter/), [Thread Group](https://www.threadgroup.org/What-is-Thread/Thread-Benefits), [Silicon Labs Zigbee binding](https://docs.silabs.com/zigbee/latest/zigbee-concepts-network/binding) | Keep application interactions, network connectivity, direct endpoint/group bindings, and semantic bridges distinct. Support local direct execution without assuming every product supports binding, complete state reporting, or identical behavior through a bridge. |

## Gaps and release gates

### Blocking before a writable mesh prototype

1. **Authority under partition.** Declare the authority model per mutable
   scope, the authority epoch/fencing contract, and mutation behavior when
   freshness cannot be established. A disconnected old executor can still
   issue writes after a scheduler or replica takes over. Validate fencing at
   the actual write boundary; when a device cannot validate it, keep one
   non-failover writer or require proven isolation before handover. Test two
   peers, old-owner replay, credential rotation, partition, and recovery. Losing
   connection or extending a local timer is not proof of relinquishment.
   Whether and when to attempt failover is an overridable task or context
   policy. Exclusive-write guarantees constrain only operations that require
   them. Selecting another already-authorized fulfillment path is separate
   from transferring authority.
2. **External lifecycle and deletion.** Adopt, observe, manage and relinquish
   are separate decisions. Declare retain, delete and transfer behavior per
   binding, including children, shared dependencies and data. Require
   preconditions and explicit authority for deletion; disappearance from a
   partial inventory is not a delete signal. A replacement plan must account
   for the old object and data even when the new object passed readiness.
3. **Receipt and evidence survival.** Define the minimum durable application
   record separately from hot telemetry. An assessment can survive the expiry
   of its source detail with a retained evidence summary and digest, but it
   cannot claim it can still replay the test. Specify retention and access for
   both. Test expired evidence, late ingestion, partial observation, and an
   evidence demand beyond the viewer's aperture.
4. **Cross-path fallback and group effects.** Pin the selected group scope,
   effect and fallback policy for the occurrence. Record attempted targets and
   what each path could have affected. A group timeout does not mean no bulb
   acted; a circuit relay can affect more than the failed targets. Retry an
   idempotent absolute action only where permitted and safe, or reconcile and
   report partial/uncertain results. A physical button's latency budget cannot
   wait indefinitely for uncertainty to clear. Under the same pinned inputs,
   the local resolver needs deterministic ordering and a defined cutoff.
5. **Identity and competing observations across adapters.** Authorize explicit
   aliases that join direct, bridge, Matter fabric, Home Assistant and MQTT
   representations, and version or revoke them when commissioning changes.
   Keep per-source ordering, freshness and subject incarnation. Deduplicate
   only records known to represent the same event. When an observer cannot
   correlate a change to Ozma's occurrence, preserve it as an observation with
   unknown cause. A stale retained message must not override a qualified live
   report. Intent deduplication and observation reconciliation are separate.

### Blocking before publishing stable SDK contracts

6. **Make negative states interoperable.** Preserve the difference among
   unsupported operation, not collected, stale, conflicting, redacted,
   pending and verified absent. Do not require a closed cross-domain enum
   covering every diagnostic; specify shared cases and namespaced reasons.
   Define when a predicate can be evaluated over incomplete evidence. A
   missing event or filtered resource cannot prove nonexistence; an explicit
   coverage boundary can support a narrowly scoped negative claim.
7. **Compatibility and migration.** Version the envelope, domain payloads,
   semantics and evaluator independently. Define unknown-critical behavior for
   planning versus preservation, distinguish artifact byte identity from a
   projected/canonical semantic digest, and specify exactly what is signed.
   Add golden fixtures for old/new readers, unknown extensions, schema
   migration, reboot/incarnation and a profile downgrade. An edge validated
   against one protocol revision need not be valid against another.
8. **Reduction has a proof boundary.** Conformance can show agreement for
   specific cases; broader equivalence needs a documented semantics-preserving
   rule and its preconditions. Require an explicit coverage matrix for each
   reduced artifact: retained decisions, assumed inputs, dependencies,
   unsupported cases, determinism, and authorization boundaries. Test negative
   and boundary cases through the whole path, including contention or shared
   capacity. Keep descriptive protocol models declarative in the first release;
   processing arbitrary extensions must not activate provider code.
9. **Temporal failure semantics.** Define version-pinned occurrence replay,
   recurrence exceptions and event/ingest cutoffs, overlap and cancellation
   per rule. Include self-trigger loops (e.g. a light rule causing its own
   observed trigger), late evidence, duplicate delivery, and a non-idempotent
   device that has no readback. Record causes and bound recursive activation.
   Prefer a small trigger/guard model and named effects over a workflow DSL.
10. **Observation budgets and tenancy.** Add high-cardinality limits, per-scope
   capture/export/storage quotas and backpressure, counter types and reset
   semantics, and coverage-aware aggregation. Define retention/deletion and
   query authorization for raw data, rollups, indexes, WAL and backups; a
   rollup or cross-domain join can also reveal sensitive information. Choose
   audit retention explicitly and separate it from best-effort metrics.
11. **MQTT wire-to-intent boundary.** Qualify retained-message handling for each
    broker/version and subscription mode; rejecting only packets with a RETAIN
    flag is insufficient where the broker clears it for live delivery. Define
    which bindings require application identity, expiry and correlation, and
    what a legacy adapter can still do. Exercise reconnect, duplicate command,
    state echo, stale discovery, and topic authorization both ways. Keep
    retained and replayable actuator topics out of the default command profile.

## Recommended next proof

The first gate is **deterministic specification conformance**. Model two mesh
peers in a replayable fixture. Give the switch a reduced policy for a named
group with direct, bridge, automation-provider, and relay candidates. Model an
MQTT bridge, collector, and authorized external subscriber on the other side.
Use test doubles for all providers, a virtual clock, explicit starting facts,
scripted outcomes and faults, and fixed IDs. No Home Assistant installation,
live broker, radio stack, hardware, or production runtime is required.

For the pinned fixture policy, assert the exact selected bindings, ordered
decisions, issued effects, receipts, residuals and projected state. Replay
identical inputs and require identical normalized output, including when
equivalent candidate inputs are presented in a different order. Timing
assertions are about virtual deadlines
and causal dependencies, not physical latency. Exercise these cases:

| Scenario | Required result |
|---|---|
| Direct, bridge and external automation paths available | One selected control path. The subscriber receives the state projection independently; delaying its event cannot delay the dispatch decision or issue a second command. |
| Mesh or broker down | Local policy still works within its admissible scope; relay is used only when the configured effect and policy allow it. A failed report does not block control. |
| Lost response or partial group effect | No second blind toggle via bridge, MQTT or relay. Record affected targets and retain uncertainty where needed. |
| Broker reconnect, stale alias or duplicated event | No retained actuation or state echo. A stale alias cannot command a newly commissioned device. Coverage gaps and late observations remain visible. |
| Same hardware, different profile | Pinned bridge, relay-first, no fallback, and MQTT reporting-only are valid overrides or narrower builds. Fixtures prove retained decisions still agree at their stated aperture. |
| Direct binding supported and not installed | Default setup installs and verifies it under the setup grant without a transport prompt. If installation times out or requires authority outside that scope, do not advertise it as installed; retain an admissible existing path or return the material residual. |
| Binding replacement or revocation | A new profile invalidates obsolete or out-of-scope bindings. No silent transfer of authority, new target, or duplicate dispatch. On restart, recover the installed revision from its receipt rather than reconstructing it from catalog defaults. |

Keep the authoritative journal single-writer per mutable scope until a
failover mechanism is qualified. Add a second fixture using native and
Kubernetes provider doubles to prove safe Network IR cutover. These fixtures
test the specification. Live provider compatibility, actual latency and
physical effects are separate qualification steps for later implementations.

Keep the first SDK deliverable limited to the envelope, identity, authority
and evidence semantics, plus fixtures for the few exercised domain profiles.
The design does not yet justify a custom distributed database, a universal
protocol interpreter, mesh-wide consensus for telemetry, or an automation
language. Revisit each only when the fixtures or measured workloads establish
the need.
