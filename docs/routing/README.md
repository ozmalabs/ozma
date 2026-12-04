# Ozma Routing Protocol Specification

**Version**: 0.1 (unstable)
**Status**: Runtime design and compatibility notes (draft)

The portable contracts live in the pinned
[Ozma SDK reference](../sdk-reference-standard-plan.md#published-reference).
Use the SDK for common graph and intent semantics, signal routing, transport,
and evidence. These chapters document runtime policies, encodings, and
proposals still awaiting extraction. See the
[migration ledger](../sdk-reference-migration-ledger.md) for dispositions.

---

## Conformance

The key words "MUST", "MUST NOT", "REQUIRED", "SHALL", "SHALL NOT",
"SHOULD", "SHOULD NOT", "RECOMMENDED", "MAY", and "OPTIONAL" in this
specification are to be interpreted as described in
[RFC 2119](https://www.rfc-editor.org/rfc/rfc2119).

---

## Abstract

Ozma is a general connection substrate whose graph models participants,
features, connectivity, and the services that interpret or fulfil user intent.
KVMA is one important use case. This specification defines how signals — video,
audio, peripherals, data, power, and control — are modelled, discovered,
negotiated, and delivered across an arbitrarily complex graph of devices,
services, transports, and conversions.

Every path through the system — from a keyboard through a USB cable, across a
network, into a USB gadget on a target machine; from a wall outlet through a
UPS, PDU, and PSU to a CPU core; from a microphone through a mix bus, insert
chain, and network transport to a remote speaker — is a graph of typed ports
connected by links. Each link has measurable properties (bandwidth, latency,
jitter, loss, voltage, current). Each port has discoverable capabilities
(supported formats, maximum throughput, power budget). A user or system
declares an **intent** as a desired outcome, optionally with requirements or
preferences. The graph resolves the intent against current state, routing it to
interpreter or arbitrator services when needed, and assembles execution paths
only after resolution. Intent is not a fixed pipeline recipe.

This specification does not define wire formats or byte layouts — those live in
individual protocol specs (`sdk/spec/prose/protocol/` and `sdk/spec/proto/`).
This specification defines the **model** that those specs implement.

---

## Scope

The specification models the complete physical and logical infrastructure of
any computing environment — from a single PC on a desk to a multi-hall
datacentre:

- **Signal routing** — video, audio, HID, RGB, screen, control surface I/O as
  pipelines with format negotiation, bandwidth calculation, and latency budgeting
- **Device topology** — every device as a compound entity with ports, internal
  links, and discoverable capabilities
- **Power** — voltage rails traced from utility feed through UPS, PDU, PSU to
  every consumer
- **Physical environment** — sites, buildings, rooms, racks, furniture, floor
  plans with RF propagation modelling
- **Monitoring** — real-time metrics, historical journal, trend analysis,
  asset inventory — by construction, not as a separate system
- **Audio production** — mix buses, monitor controller, insert chains, spatial
  audio, metering, Dante-equivalent clock sync
- **Security** — unified identity and authentication, security posture with
  cascading policy, credential lifecycle, compliance gap reporting
- **Asset management** — hardware identity with serial numbers, firmware
  lifecycle, compatibility checking, build validation

### Scale independence

The same primitives model every scale. No model changes between scales:

| Scale | Example |
|-------|---------|
| Single device | One PC — USB topology, audio routing, storage health, thermal monitoring |
| Desk | PC + monitors + speakers + peripherals — spatial audio, RGB, power budget |
| Room | Multiple desks + rack + AV receiver + cameras — KVM switching, network, AV |
| Building | Multiple rooms + structured cabling + WiFi + IoT — fleet management, VLAN |
| Campus | Multiple buildings + inter-building fiber + WAN — federation, remote access |
| Datacentre | Halls + rack rows + A/B power + CRAC cooling — full infrastructure graph |

### Decentralised decision-making

The specification defines a global model but does not require global knowledge
for every decision. Routing decisions SHOULD be made at the level that has
sufficient context:

- **A node** makes local decisions: USB port recommendations, fan control,
  power budget. It does not need datacentre-level knowledge.
- **A controller** makes mesh-level decisions: pipeline assembly, failover,
  audio routing. It does not need other controllers' internal topology.
- **Connect** makes platform-level decisions: firmware distribution, device
  database popularity, aggregate failure patterns.

The graph is composable, not monolithic. Each participant holds the subgraph
relevant to its decisions. More data enables better decisions, but the system
MUST function at every level of knowledge — degrading gracefully as information
decreases.

### Plugin extensibility

Everything that is not a core graph primitive is a plugin. Third-party plugins
MAY register new transport types, device classes, and capabilities at runtime.
The plugin interface is Python and MUST remain stable across implementation
language changes (e.g., Rust migration via PyO3).

---

## Specification documents

### Core model

| Document | Description |
|----------|-------------|
| [Graph Primitives](graph-primitives.md) | Device, Port, Link, Pipeline — the four core types. REQUIRED reading. |
| [Intents](intents.md) | What the user wants to achieve — constraints, preferences, degradation, composition. |
| [Formats](formats.md) | Video, audio, HID, screen, RGB, control, data formats. Three-phase negotiation. |
| [Information Quality](quality.md) | Seven trust levels, provenance, data freshness, refresh scheduling, temporal decay. |

### Routing engine

| Document | Description |
|----------|-------------|
| [Route Calculation](routing.md) | Cost model, constraint satisfaction, path computation, remediation, intent bindings. |
| [Plugins](plugins.md) | Registration, lifecycle, language guarantee. Transport, device, codec, converter, switch contracts. |
| [Transports](transports.md) | Transport characteristics, Bluetooth, WiFi, serial, constrained transports, multiplexed connections. |
| [Clock Model](clock.md) | PTP, drift compensation, jitter buffers, Dante-equivalent sync, sample-accurate timing. |
| [Topology Discovery](discovery.md) | Five-layer discovery, opaque devices, compound decomposition, calibration probes. |

### Device model

| Document | Description |
|----------|-------------|
| [External Switches](switches.md) | KVM switches, HDMI matrices, controllability, switch matrix, commanded state. |
| [Activation and Warmth](activation.md) | Activation time, pipeline warmth, warm cost, pre-computation. |
| [Device Capacity](capacity.md) | Resource pools, pressure, budgets, adaptive enforcement. |
| [Endpoints](endpoints.md) | Screens, RGB, control surfaces — as pipeline endpoints. |
| [Device Types](devices.md) | Cameras, phones, actuators, sensors, VMs, media receivers, network gear, building management. |

### Physical model

| Document | Description |
|----------|-------------|
| [Power Model](power.md) | Voltage rails, USB PD, PoE, power distribution (PDU, UPS, strips), power connectors. |
| [Physical Environment](environment.md) | Furniture, racks, sites, spaces, zones, floor plans, datacentre model. |
| [Control Path](control-path.md) | How commands reach devices, dependency chains, reachability, fallback paths. |
| [Thermal Management](thermal.md) | Fan curves, power profiles, thermal zones, intent-driven control. |
| [Hardware Inventory](hardware.md) | HWiNFO-class CPU/memory/GPU/storage/motherboard/fan/voltage/battery/PCIe/network inventory and sensors. |
| [AIDA64 Sensors](aida64.md) | AIDA64 RemoteSensor HTTP/SSE compatibility and an Ozma widget panel for hardware sensors. |

### Audio

| Document | Description |
|----------|-------------|
| [Audio Routing](audio.md) | Mix buses, monitor controller, insert chains, cue sends, spatial audio, metering, PipeWire integration. |
| [Media Routing](media.md) | Content resolution, playback sessions, receivers, and control without carrying the media. |

### Security

| Document | Description |
|----------|-------------|
| [Security](security.md) | Encryption, identity, authentication, credentials, MFA, security posture, incident response. |

### Infrastructure

| Document | Description |
|----------|-------------|
| [Observability](monitoring.md) | Monitoring queries, Sankey diagrams, journal, trend analysis, asset inventory. |
| [Versioning](versioning.md) | Ozma + third-party firmware (LVFS), BIOS/AGESA tracking, fleet updates. |
| [Device Database](device-database.md) | Universal catalog: entry schema, category specs, pinouts, compatibility engine. |
| [Node Definition](node-definition.md) | Node as compound device: platform, USB gadget, peripherals, services, lifecycle. |
| [Implementation Guide](implementation.md) | Incremental adoption, performance, PipeWire integration. Non-normative. |
| [Existing Protocols](compatibility.md) | Relationship to existing Ozma protocol specs. |

### Reference

| Document | Description |
|----------|-------------|
| [Appendices](appendices.md) | Worked examples: gaming scenario switch, format negotiation, intent composition. |

### Related architecture and implementation notes

| Document | Description |
|----------|-------------|
| [System architecture](../architecture.md) | How routing, device description, control, and the other fabric domains fit together. |
| [Network IR proposal](../network-ir.md) | Extends existing network-device and segmentation models with portable topology, flow policy, and target adapter semantics. |
| [Setup intent preview](intent-entry-preview.md) | Current local phrase-to-intent suggestion and its limits. |
| [Windows audio driver evaluation](windows-audio-driver-evaluation.md) | Driver candidates, qualification and distribution evidence. |
| [Windows audio implementation plan](windows-audio-implementation-plan.md) | Implementation progress and platform acceptance milestones. |
| [Windows default audio policy audit](windows-default-policy-audit.md) | Platform API limits and release gate. |

---

## Changelog

| Date | Change |
|------|--------|
| 2026-04-07 | Initial draft — monolithic document |
| 2026-04-08 | Split into sub-documents with RFC 2119 language |
