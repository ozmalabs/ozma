# MQTT I/O for the Ozma mesh

**Status: core SDK and runtime proposal.** MQTT I/O is a first-class,
bidirectional mesh capability. Any eligible node can host a bridge for an
assigned scope without requiring a controller or Connect. Start with a bridge
client connecting to a configured broker. A broker may itself run on a mesh
node under a separate assignment. Represent brokers, connections, bridges and
mapped interfaces in the [Infrastructure Graph IR](infrastructure-graph-ir-proposal.md).

## Two-way mappings

A binding pins the broker and account scope, MQTT version, topic or filter,
payload codec and schema, graph selector and interface, direction and meaning.
Validate mappings before activation. Topic and discovery names can locate a
binding; they do not prove graph identity.

| Direction | Supported uses |
|---|---|
| **MQTT → Ozma** | Import measurements or device reports as attributed evidence. Translate authorized command messages into typed intent requests for admission by the resource owner. |
| **Ozma → MQTT** | Publish selected state, observations, availability and correlated receipts. Lower an admitted intent to a mapped MQTT actuator command and observe the result separately where possible. |

A switch can control a bulb directly while the bridge publishes qualified
state to Home Assistant, off the command path. In the other direction, an
authorized Home Assistant command can become an Ozma lighting intent, or an
Ozma intent can drive an MQTT-only actuator. Home Assistant MQTT Discovery can
project approved capabilities; receiving a discovery message does not establish
control authority or automatically bind a device identity.

## Variable aperture

Select **ingress and egress independently** by topic, tenant, graph subject,
property, event or intent kind, operation, payload fidelity, rate, queue budget
and retention. A small node might export one state value and accept one absolute
command; a gateway might bridge many devices. Read-only and write-only mappings
are valid within a bidirectional service. Unmapped fields do not become defaults
or wildcards.

Use [deterministically reduced profiles](infrastructure-graph-ir-proposal.md#full-protocol-models-and-reduced-node-profiles)
to ship just the roles and mappings a node needs. At runtime, intersect that
support with broker ACLs, bridge grants and resource-owner policy. A broker
subscription is not permission to execute the payload. MQTT delivery does not
generally identify the individual publisher to subscribers; where attribution
matters, use broker-enforced publisher scopes or authenticated application
envelopes. Keep provenance and correlation where the mapping supports them.

## Delivery, loops, and placement

- Separate broker acceptance, bridge processing, device acknowledgement and
  verified effect. MQTT QoS does not guarantee exactly-once physical effects.
  Use stable request IDs, expiry and scoped deduplication for retriable commands
  where supported. After uncertain delivery, do not blindly replay a legacy
  relative command such as a toggle.
- Retained state is last-known evidence unless freshness is independently
  established. Reject retained commands by default and bound queued replay,
  including on brokers without MQTT 5 message expiry. A Last Will indicates
  client connectivity, not the physical state of a device.
- Enforce no-retain command semantics through qualified broker policy or
  subscription behavior. In MQTT 5, Retain Handling can suppress retained
  messages at subscription and Retain As Published can preserve the flag on
  live messages. Checking an incoming RETAIN flag alone is insufficient when
  the broker clears it. If a binding cannot establish freshness or distinguish
  replay, narrow it to observation or to an explicitly qualified command
  profile, not implicit legacy toggle replay.
- Prevent echo loops with separate command and state bindings, mapped origin
  and correlation where supported, and deduplication. A state report or
  receipt is never mirrored as a new actuator command.
- Assign placement, topic scope and write ownership in the mesh graph.
  Multiple observers can coexist; redundant command consumers require
  qualified claim and deduplication behavior before taking over writes.
  Bound subscriptions, payloads, rates and offline queues. Report gaps and
  stale state when the broker or mesh is unavailable.

## First acceptance slice

Model a bridge assigned to an ordinary mesh peer using deterministic broker,
publisher, subscriber and device test doubles. Given fixed messages and
scripted timing, assert the exact imported observation, admitted intent,
exported state and correlated receipt. A generic subscriber must receive the
projection of a direct light action without relaying it. Reduce the same
profile to reporting only. Exercise duplicate delivery, retained state and
commands on reconnect, unauthorized ingress, loop prevention and delayed
device responses. A broker acknowledgement alone must leave the effect
unverified. Replay the fixture and compare normalized outputs. Home Assistant
and live broker interoperability are separate from specification conformance.

Protocol and interoperability references: [OASIS MQTT 5.0](https://docs.oasis-open.org/mqtt/mqtt/v5.0/os/mqtt-v5.0-os.html)
and [Home Assistant MQTT](https://www.home-assistant.io/integrations/mqtt/).
