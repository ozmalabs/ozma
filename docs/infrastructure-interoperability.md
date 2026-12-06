# Interoperability profiles for deterministic fulfillment

**Status: SDK proposal.** Ozma should make an interoperable setup easy to
describe, install, and verify without writing automation for each installation.
A protocol offering direct binding is not the same as a deployment having a
usable binding. For example, Zigbee supports direct device or group binding,
but the presence of a switch and bulbs in a Home Assistant installation does
not by itself provision or select that path. An Ozma profile should discover
eligible alternatives, propose any setup needed, and produce an explicit,
deterministic dispatch policy for the installation.

The same model applies to any system that can expose a typed effect, a way to
invoke it, and a statement of what its evidence proves. Unsupported systems
can still be represented as opaque or observation-only. The SDK contract is
for describing differences between backends, including those that cannot
provide the same guarantees.

Home Assistant is an explicit mesh-coverage target. See the
[coverage plan](home-assistant-mesh-coverage.md) and the
[SDK profile](../sdk/spec/prose/profiles/home-assistant.md) for inventory,
provider and standalone acceptance boundaries.

## Dimensions borrowed from other projects

| Precedent | Proposed Ozma contract dimension |
|---|---|
| [W3C WoT Thing Description 1.1](https://www.w3.org/TR/wot-thing-description11/) | **Affordance and binding:** distinguish properties, actions and events; allow multiple bindings for one typed affordance. Each declares direction, operations (such as read, observe, invoke or subscribe), payload/schema, endpoint and security prerequisites. Read, observe and command support are independent. |
| [openHAB Semantic Model](https://www.openhab.org/docs/tutorial/model.html) and [Home Assistant entity model](https://contributors.home-assistant.io/core/entities/entity-class/) | **Semantic and physical grouping:** map familiar equipment, points, spaces and optional features to named roles. Keep logical group membership separate from provider groups and electrical circuits. A relay's circuit membership cannot be inferred from a room name. |
| [Silicon Labs Zigbee binding](https://docs.silabs.com/zigbee/latest/zigbee-concepts-network/binding), [Matter](https://csa-iot.org/all-solutions/matter/) and [Thread](https://www.threadgroup.org/What-is-Thread/Thread-Benefits) | **Deployment prerequisites:** distinguish advertised support, commissioned reachability, installed binding, and verified effect. Model direct unicast, native group and mediated interaction separately. Declaring a supported direct path does not imply it has been installed. |
| [Eclipse Ditto connections](https://eclipse.dev/ditto/basic-connections.html) and [Home Assistant MQTT](https://www.home-assistant.io/integrations/mqtt/) | **Directional mappings:** identify source and sink separately, including transformation, fidelity, trust scope, response correlation, and state/command separation. Model connectivity and availability independently of device state. |
| [Crossplane managed resources](https://docs.crossplane.io/latest/managed-resources/managed-resources/) and [Kubernetes Server-Side Apply](https://kubernetes.io/docs/reference/using-api/server-side-apply/) | **Management scope:** observe, adopt, create, update, delete and relinquish are separate capabilities and authorizations. Retain provider ownership and setup receipts; an existing external owner may constrain what an automatic setup can do. |
| [KubeEdge](https://kubeedge.io/docs/) and [EdgeX Foundry](https://docs.edgexfoundry.org/4.0/) | **Execution locality:** declare where a binding can execute, which dependencies must be online, and which policy and mappings can be provisioned locally. A collector or cloud coordinator can be optional for dispatch and still matter for reporting. |
| [ROS deadline, liveliness and lifespan](https://design.ros2.org/articles/qos_deadline_liveliness_lifespan.html) | **Delivery and timing:** distinguish path health, command deadline, data freshness, and the deadline for confirmation. Record whether a claim is configured, generally supported, or qualified for this instance. Latency preferences do not substitute for correctness, authority or verification. |

These are dimensions of the existing intent, transport, binding, evidence and
authority records. They do not introduce a parallel lifecycle or require full
implementation of any referenced standard.

## Attention is a resource

**Easy things automatic, hard things easy, amazing things possible.** Routine
qualified setup runs under existing authority; exceptional decisions get a
clear explanation and a small set of choices; advanced users can still pin
paths, compose providers and inspect the evidence.

Model attention explicitly alongside latency, reliability, storage and power.
Installation work and ongoing interruptions consume attention even when the
network and devices can do the job. Estimates can be coarse: who must act,
number and kind of manual steps, whether the task interrupts something now,
and likely maintenance or approval frequency. Keep uncertainty visible. Use
per-person or per-role preferences and budgets; do not treat one person's
willingness to do the work as another person's consent.

**Implement the intent in default setup.** When someone binds a switch to
lights and leaves the method open, Ozma selects and installs a qualified
implementation within the authority already granted for that setup. If a
direct Zigbee binding qualifies and is preferred, Ozma installs it without
asking the user to configure Zigbee or choose between a coordinator and a
direct path. Install independent reporting where supported. When the user
presses the switch, execute the intent; path selection is an implementation
detail unless the user chooses to control it. Keep the plan and receipts
inspectable without making them another step.

Compare keeping the current path with changing it, including effect quality,
disruption and actual user effort. Do not charge manual setup effort to an
alternative Ozma can provision itself. If a candidate needs authority or human
input the setup does not already supply, use another admissible realization
or report the unmet requirement and ask only for the decision that matters.
An optional change that needs user work can remain inspectable without a
prompt. Group necessary prompts and avoid repeating them unless circumstances
change. Attention cost cannot waive a hard requirement or grant new powers.

## From a named effect to an installed profile

1. **Describe.** Bind an interaction to a typed effect on a named role or
   selector. Declare command semantics, including absolute versus relative
   operation, group aggregation, expected effects and proof requirements.
   Select inherited defaults or explicitly pin, reorder, narrow or disable
   alternatives.
2. **Discover and explain.** Bind logically identical endpoints through explicit
   scoped mappings. Enumerate direct, bridged, automation, MQTT and local
   actuator paths where relevant. Compare effect scope, outcome fidelity,
   observability, timing, permissions and prerequisites. Explain why a path is
   ready, needs setup, or is unsupported. Never equate the same port, topic or
   vendor feature name with an equivalent effect.
3. **Plan and install.** Produce an inspectable setup plan and apply routine
   steps covered by setup authority: for example,
   install a qualified direct group binding and a separate observation mapping,
   or retain existing mediated control if direct setup is unavailable. Check
   owner authorization for each actual mutation, including device commissioning
   or changes to external configuration. Preserve setup and removal receipts.
   Compile a locally usable profile from pinned inputs; do not require a
   custom script or a live resolver for routine authorized operations.
   Distinguish the setup grant from the later grant to actuate. Publish an
   installed binding only after qualifying setup evidence; keep its installed
   revision, dependencies, and replacement or removal policy. If setup is
   uncertain, reconcile or keep using an admissible existing binding.
4. **Dispatch and observe.** At invocation, use the pinned scope, required facts,
   stable ordering and cutoff to choose a candidate. A path with ambiguous or
   partial execution is not automatically safe to replace with another toggle.
   Observe independently, preserve the evidence basis, and publish an authorized
   projection. Revalidate or replace stale bindings on commissioning or policy
   changes; a compiled profile does not enlarge runtime grants.
   Routine invocation does not implicitly install new control paths. If no
   installed path meets a required effect or evidence condition, return a
   residual for the occurrence and let setup policy decide what to install next.

For a hall switch, this is the difference between “these devices support
Zigbee” and “this press can send directly to this installed group, Home
Assistant can learn the state separately, and these are the conditions under
which the bridge or relay may be used instead.” An equivalent installation can
use Matter, MQTT or another provider through the same setup and execution
contract. Different device guarantees remain visible.

## Deterministic conformance

Use provider doubles, scripted evidence, fixed inputs and virtual time. No
Home Assistant instance, broker, radio or physical installation is a fixture
dependency. For the same outcome, exercise these cases:

| Fixture | Required result |
|---|---|
| Provider advertises direct binding but it is not installed | Identify the setup action and execute it under existing setup authority if qualified. Select the path only after installation is confirmed; otherwise use an admissible alternative or report the residual. |
| Several installed paths implement the same effect | The same pinned inputs select the same path regardless of adapter listing order. An override can pin a mediator or disable fallback. |
| Native group, gateway group and relay scopes differ | Only use a candidate that meets the effect scope and policy. Explicitly reject a relay that would switch unrelated loads, and distinguish group delivery from verification of individual members. |
| Direct actuation with delayed or duplicate reporting | One issued action. The reporting path contributes evidence without affecting dispatch, double-counting a known duplicate, or commanding the actuator. |
| Partial effect or lost response across protocol boundaries | Preserve affected-target uncertainty. Do not blindly toggle elsewhere. Only issue a compatible absolute action under the applicable policy. |
| Constrained build or stale setup receipt | A reduced profile preserves its claimed decisions, rejects omitted operations, and cannot use a binding past its applicability. |
| Switch-to-light intent leaves method open and direct setup is qualified and authorized | Default setup installs the preferred direct binding and independent reporting without an extra user decision. One press reaches the selected path. The result remains inspectable; no new authority is inferred. |
| Preferred setup requires an extra grant or manual step | Use an admissible alternate path if it fulfills the intent. Only interrupt when a material decision or unresolved requirement needs the user. |

Compare normalized setup plans, reduced artifacts, dispatch traces, residuals
and receipts. Measure actual protocol compatibility and physical latency later,
separately from the semantic gate.
