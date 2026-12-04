# Ozma Network IR

**Status: design proposal.** This document defines the proposed boundary and
first acceptance slice. It does not define a released schema or claim support
for any router, switch, protocol profile, or management adapter.

See [NetworkDeviceSpec and the provider landscape](network-device-spec.md)
for reusable standards and tooling, the initial provider matrix, and how
hardware, firmware, API versions, limits and known deviations affect a plan.

## Purpose

**Network IR is a portable description of network topology, traffic semantics,
forwarding, and traffic policy.** It is the networking subset of
[Infrastructure IR](infrastructure-graph-ir-proposal.md#network-ir-as-a-subset).
It lets a planner ask what a network can
carry, what it currently allows, and what would need to change to meet a
requirement. A management adapter translates the supported part of that
description into a device's configuration model and reports what it cannot
represent.

The IR should be an **extensible superset of network concepts**, with a
well-defined subset for each target and firmware version. It cannot promise
that an arbitrary policy runs on an arbitrary device. A VLAN switch cannot
enforce an application identity it cannot observe, and a stateless filter
cannot faithfully implement a policy about established sessions.

The [Resource Graph](routing/graph-primitives.md) already models
[routers and switches](routing/devices.md). It should consume Network IR facts
and reachability results by reference to those graph identities. The Ozma
session router selects a path for an application or media stream; Network IR
describes the networks that path depends on. Ozma's own QUIC and WireGuard
connectivity is one consumer. Network management must also work for networks
that carry no Ozma traffic.

Network-only deployments and broader deployments use the same intent revisions,
resolutions, application records, observations and assessments. Network IR
defines their networking payloads and how to evaluate them. A standalone
adapter can use those same records without a separate orchestrator.

The [Transport model](infrastructure-graph-ir-proposal.md#transport-across-infrastructure-domains)
supplies attachments, links and typed mappings for carriage across layers.
Network IR uses those edges and adds selectors, forwarding, enforcement and
reachability. For example, Ethernet can carry a supported IP profile while a
gateway can expose a bounded I²C operation. The gateway mapping does not make
the I²C bus a routable network. Conversely, non-IP profiles can participate in
Network IR wherever they define the required network semantics.

Use the [concept catalog](infrastructure-concept-catalog.md) for functional
names such as router, gateway and bridge. A logical role can be named and
resolved before any provider is chosen; its inherited defaults do not establish
forwarding capabilities or verified reachability.

The [Physical IR Wi-Fi planning case](physical-ir.md#worked-example-import-a-building-plan-and-plan-wi-fi)
joins building geometry, RF evidence and candidate AP placement to Network IR
coverage, connectivity and policy requirements. Predicted radio coverage is
not proof of measured performance or isolation.

The [Device Specification](routing/device-database.md#2-entry-schema) can
describe a switch or router model's ports, capabilities, and internal
topology. Network IR describes how deployed instances are connected and what
they are configured to forward or permit. A model capability is useful when
planning, but an adapter still has to check the particular firmware, current
configuration, and management authority before a change.

Build on the existing routing drafts: [network device types](routing/devices.md#network-switches-and-routers)
describe VLAN support, NAT, firewall, DHCP, DNS, VPN, WAN and PoE capabilities;
[security posture](routing/security.md) already asks for management VLAN
separation and IoT isolation; [control paths](routing/control-path.md) model
dependencies on proxies, cloud services, and local management interfaces.
Network IR should make the relevant policy and forwarding facts explicit
enough to explain those requirements. Share interface and port identities
with the routing and power graphs; keep PoE budgets in the power model. DHCP
and DNS can initially be modelled as dependencies and observations without
requiring the first IR version to configure either service.

## Model

| Concept | What it represents |
|---|---|
| **Topology** | Stable administrative references for devices, physical and logical interfaces, adjacencies, segments, forwarding domains, and overlays. Addresses are scoped, changeable bindings, not device identities. The model distinguishes the management path from the traffic path. |
| **Protocol profile** | A versioned description of address types, encapsulation and demultiplexing, typed match fields, and operations with defined semantics for this protocol. Profiles also say what is visible at each enforcement point. |
| **Traffic selector** | Direction, scope, endpoint or group references, protocol/profile predicates, and optional state or service context. A selector describes a class of traffic even when no packets are flowing. |
| **Forwarding and transformation** | Bridging, route selection, next hops, filtering stages, address translation, and encapsulation. Evaluation records where each match happens and which header or address it sees, including before or after a transformation. |
| **Traffic policy** | Allow/deny and requirements such as separation or required traversal through an enforcement point. Define direction, rule precedence, connection-state semantics, and default disposition explicitly. An application grant does not imply that traffic is allowed, and traffic permission does not grant an application capability. |
| **Target capabilities** | Matches, actions, limits, readback coverage, and change guarantees available on a particular device/interface and firmware. Device-admin authority is an independent grant; a target capability does not confer it. |

An interface can refer to one physical connector while projecting into
multiple directional Resource Graph ports. A logical subinterface or tunnel
can share a physical connector's capacity without inheriting its identity.

Keep **desired policy**, **observed configuration/topology**, and **effective
forwarding evidence** separate. Observations need source, scope, revision or
timestamp, and freshness. A configuration readback can support an inference;
it is not proof that a path carried traffic. Reachability results distinguish
permitted, denied, and indeterminate, and state whether the result is inferred
or verified. A missing rule, unknown ordering, stale dependency, or invisible
hop cannot be treated as proof of isolation.

**Intent and bindings.** Express outcomes over scoped selectors: for example,
the viewer segment cannot initiate management traffic. Keep the selector's
meaning fixed while resolving its members, addresses, attachments and
enforcement points per plan. Track membership as a plan and evidence dependency.
If the intent pins an interface, VLAN, rule order or management provider, a new
realization must honor it. Preserve fidelity and opaque configuration when
importing a native policy.

## Protocol extensibility

Use namespaced, versioned profiles instead of IP-specific fields in the core.
For example, Ethernet can match EtherType and VLAN context; IPv4 and IPv6 use
distinct address types; a supported SocketCAN attachment could match a bus and
CAN identifier without pretending there are IP addresses or TCP ports. A
tunnel can expose outer and inner protocol stacks at different enforcement
points. An application protocol behind encryption is matchable only where a
trusted endpoint or enforcement component actually has the relevant context.

The core should preserve an unknown profile or extension for inventory and
round-tripping. Interpretation requires a known profile; observation and
enforcement also require support in the relevant adapter. Those are separate
levels of support. An unknown critical predicate must make the affected
analysis indeterminate or the proposed change unsupported. It must never be
dropped to yield a broader rule. This covers adding new, non-IP, and proprietary
protocols without claiming Ozma can infer the semantics of arbitrary wire data.

Management protocols are a separate axis. For example, Linux netlink and
nftables, or NETCONF/YANG and OpenConfig where supported, are candidate input
and output models for adapters. They are not the IR or a guarantee that every
device using them supports the same policies. Preserve vendor-specific details
as namespaced extensions or scoped opaque observations; do not turn them into
portable enforcement claims or overwrite them with a partial import.

## From observation to change

1. **Import and normalize.** Read authorised inventory and configuration.
   Report read coverage, preserve unmanaged facts, and map known objects to
   resource identities. Analysis and dry-run need no configuration write.
2. **Evaluate and lower.** Bind a desired policy to a revision of the observed
   topology. Explain the path, enforcement point, and target-specific diff.
   Classify each required operation as exact, unsupported, or indeterminate;
   refuse to apply plans containing either of the latter. If a weaker policy
   is acceptable, it must be submitted as a different explicit requirement.
3. **Admit and apply.** A separately authorised device manager rechecks the
   observed revision and management reachability. Restrict writes to owned
   configuration. Prefer atomic operations or confirmed commits where
   supported. For multi-device changes, state the order and intermediate
   effects; there is no universal distributed transaction. Decline changes
   whose required guarantees the target cannot provide. Coordinate network
   operations with compute, endpoint and other dependent actions in the shared
   action DAG. Keep the writer for each scope explicit. Gate traffic cutover on
   required forwarding and isolation checks, and maintain the management path
   or qualify independent recovery.
4. **Verify and reconcile.** Read back what the device accepted; verify agreed
   connectivity and isolation in a controlled test where available. Report
   drift, incomplete application, and recovery state. Link acceptance,
   persistence/readback and effect evidence separately to the shared attempt
   and its application window. Reassess the same requirements with current,
   scoped observations. Keep evidence of the input revision, adapter and target
   versions, plan and result without exposing credentials.

Feedback records what happened and the available evidence. A **residual**
explains which requirement remains unmet or unverified, why, and what recourse
is available. For example, a switch may acknowledge a change while an
unobserved downstream hop keeps end-to-end isolation indeterminate. Preserve
that network finding and report the infrastructure requirement as `unknown`.
With qualifying evidence, `denied` can support satisfaction for isolation or a
violation for a required reachable flow. Configuration readback, a single failed
probe, or stale facts do not prove isolation across a broader selector.

The analogy with [Device IR](device-ir-build-plan.md) is useful: both separate
portable descriptions from target bindings and limits. Their execution
contracts differ. Network adapters observe and reconcile managed configuration
across independently administered devices; the Ozma HAL executes local target
operations for Ozma Core and its modules.

## First acceptance slice

Start read-only, on an owned lab network. Model a workstation segment, a
display-node segment, and a management segment. Explain the path for one
declared display session and why its viewer segment cannot initiate management
traffic. Include Ethernet/VLAN and IP facts, an explicit default disposition,
an enforcement point, and an indeterminate case caused by a missing
observation. The planner should expose these results to the Resource Graph
without creating a rule merely because a session was requested.

Share one read-only conformance fixture with Infrastructure IR. Use a standalone
network subgraph in a workload deployment that rebinds from a native to a
Kubernetes attachment. Keep the intent revision and requirement IDs fixed.
Resolve new selector bindings and record the new evidence scope and owner;
the old receipt cannot verify the new attachment. Replay the application window
and current view. Missing enforcement evidence makes current isolation unknown
even if private traffic works. An offline cutover plan with forbidden
intermediate exposure or management-path loss without qualified recovery must
be rejected.

Use a Linux gateway/bridge fixture and a second management model (for example,
a NETCONF/YANG fixture for a specific switch). Require both to import the subset
they understand and dry-run the same policy. A documented unsupported result
is a pass if the second device cannot express the required restriction. Add a
non-IP selector fixture to prove the schema has no implicit IP dependency.
Then qualify live changes separately on supported targets: check preconditions,
isolation, management reachability, readback, drift, and recovery.

Open design questions before freezing an SDK contract: what makes two observed
interfaces the same across reboots and imports; which rule-order and stateful
semantics belong in the portable core; what evidence is sufficient for a
verified negative reachability result; and how administrative ownership is
delegated when one route crosses multiple networks.
