# System Architecture

## Ozma Fabric

The [Ozma family](ozma-family.md) groups tasks by what people want to do.
For example, OzmaDesk and OzmaVideo can refer to the same display. A view
of that display conveys no right to send input to the computer behind it.
Each action still needs the appropriate grant from its owner.

Ozma connects hardware, applications, and services so that a user can ask for
an outcome such as “continue this window on the desk display.” Ozma evaluates
what is available, what is permitted, and which participants can fulfil the
request. Keyboard, video, mouse, and audio routing (KVMA) is the most mature
example. A hardware KVMA node is permanently attached to its target; switching
focus changes signal routing and does not move USB.

[Editable architecture diagrams](architecture.drawio). The named domains below
describe responsibilities. They are not a mandatory software stack, process
layout, or set of separate networks. The fabric is the logical graph of those
relationships; implementations can maintain different views of it.

The [alpha integration review](alpha-integration-review.md#controller-and-node-boundaries)
maps these responsibilities to a proposed incremental extraction of the Setup
handlers, with route compatibility and native effect checks at each change.

## Diagram views

Each tab looks at the same system through a different aperture. Here
“aperture” means a point of view; the [Aperture policy](aperture-policy.md)
is the separate runtime model for admissible capabilities and permissions.

| Draw.io tab | Question it answers |
|---|---|
| **Ozma Fabric** | What are the main responsibilities and how do they relate? |
| **Presentation continuum** | What can change about how a window is delivered without moving the app? |
| **Device description and execution** | What is known about a device model, what has been observed on an instance, and what can Ozma execute? |
| **Intent to active session** | Where are the boundaries between feasibility, admission, and verified operation? |
| **Network observation and control** | How do observed configuration, flow policy, and authority to change a device fit together? |

## Architecture domains

| Domain | Responsibility | Implementation and open boundary |
|---|---|---|
| **Resource Graph** | Describe devices, services, resources, and the physical and logical relationships that constrain their use. | The controller's [routing graph](routing/implementation.md) models devices, ports, links, and pipelines. The draft also models [physical space](routing/environment.md), [power](routing/power.md), and [thermal behaviour](routing/thermal.md). Which observations can peers publish, who owns them, and when do they expire? |
| **Application and State** | Identify a definition, each running instance, its logical windows, and its authoritative state. | The [Application Graph](apps-architecture.md) identifies applications and windows. Independent runtime-instance identity and placement are not yet a general contract. “Resource Mesh” and “State Mesh” are views of available and instantiated entities, respectively. |
| **Presentation** | Bind a logical window or surface to an output and choose its representation and rendering location. | [Remote scenes](remote-scene-integration.md#current-implementation) support video and scene updates; live representation switches driven by measured conditions remain open. |
| **Interaction** | Route focus, input, and actions to a logical target under an explicit grant. | KVMA and node sessions provide real interaction paths. A general handoff needs a target-owned way to reject stale input after focus moves. |
| **Intent, Planning, and Authority** | Interpret a request, select a feasible plan, and let the relevant owners admit and activate it. | [Setup](gui-configuration-alpha.md) checks route feasibility and requests session access; the selected route is not carried into session creation. The owning node evaluates session permissions and consent. The draft also models [control dependencies](routing/control-path.md) and [security posture](routing/security.md). |
| **Device Platform** | Describe complete devices and their capabilities; execute bounded hardware operations where needed. | The [Device Specification](routing/device-database.md) is a draft catalog model. [Device IR](device-ir-build-plan.md) executes on supported host bindings. The portable Core and MCU HAL have [separate acceptance gaps](device-platform-service-coverage.md). |
| **Connectivity and Network Management** | Connect Ozma participants and describe what the surrounding networks can carry, permit, and enforce. | The [Ozma mesh](phase4-mesh-live-report.md) has live dataplane evidence. [Ozma Network IR](network-ir.md) is proposed for managing networks and devices; it is not the mesh wire protocol. |

### Cross-cutting concerns from the routing specification

These concerns constrain several domains at once. The [routing specification
index](routing/README.md#specification-documents) covers the detailed drafts
and links separately to implementation and platform notes.

| Concern | What the architecture needs to preserve |
|---|---|
| **Physical infrastructure** | [Space and containment](routing/environment.md) give meaning to a location such as “the lounge,” and model racks, building geometry and RF conditions. [Power](routing/power.md) traces supply and shared budgets, including USB PD and PoE. [Thermal](routing/thermal.md) and [capacity](routing/capacity.md) make node and resource pressure relevant to placement. These relationships are more than transport links. |
| **Discovery and operational evidence** | [Discovery](routing/discovery.md) combines hardware enumeration, OS mappings, remote discovery, measurements, and catalog enrichment. [Information quality](routing/quality.md) distinguishes measured, reported, commanded, specified, and other facts, with freshness. [Observability](routing/monitoring.md) adds diagnostics, events, journal, metrics, and trends; [hardware inventory](routing/hardware.md) and [AIDA64 compatibility](routing/aida64.md) cover adapters and surfaces for that evidence. |
| **Live routing and timing** | [Formats](routing/formats.md), [transports](routing/transports.md), and [clocks](routing/clock.md) determine compatibility, timing, and synchronisation across hops. [Route calculation](routing/routing.md) covers re-evaluation and remediation; [pipeline warmth](routing/activation.md) accounts for startup delay and resources held in readiness. Prefer a route that meets the user’s needs over one that is merely cheap once running. |
| **Control and policy** | A [control path](routing/control-path.md) can be local, proxied, cloud-mediated, or manual; the media path may work even after its control path is lost. [External switches](routing/switches.md) distinguish confirmed, write-only, manual, and event-only changes. [Security](routing/security.md) adds identity, credential lifecycle, scoped policy, and site-to-device posture. Reachability, authority, and confirmed effect are separate. |
| **Lifecycle and extensibility** | [Versioning](routing/versioning.md) covers firmware compatibility, mesh distribution and update orchestration as well as protocol negotiation. [Plugin contracts](routing/plugins.md) describe providers for discovery, transport, converters, codecs, and switches; [protocol compatibility](routing/compatibility.md) relates those roles to deployed protocols. The provider model should not be confused with a single existing plugin ABI. |
| **Media and durable audio endpoints** | [Media intents](routing/media.md) separate content selection, receiver selection, playback state, and signal routing. Ozma can control playback without carrying the media. [Audio Plumbs and jams](routing/audio.md#1-persistent-logical-endpoints-plumbs) already distinguish stable endpoint and connection identities from transient platform objects—a useful precedent for presentation and interaction bindings. |

### Spec boundaries to resolve

1. **Identity at the required resolution.** A model is a superposition of device identities: it describes what is shared across the units, variants, or revisions it covers. A PCI vendor/device/subsystem tuple may be enough to select a compatible provider, but cannot distinguish two identical cards. Preserve the specific instance and its observations alongside the applicable model identities. Define which resolution a decision requires and how ambiguity is reported across reconnects and compound-device decomposition.
2. **Connector and port resolution.** A connector can be one attachment point for inventory, a set of contacts for pinout and electrical compatibility, or several directional graph ports for routing. Keep those identities related: a full-duplex interface can expose a source and a sink without becoming two physical connectors. Mechanical mating, electrical properties, and signal direction are different attributes; direction can be negotiated or depend on the current role. Keep [control dependencies](routing/control-path.md#6-graph-integration) queryable outside the media pipeline; a network change can affect its own management path.
3. **From proposal to activation and feedback.** The routing draft already defines intent, resolution, and execution as distinct stages. The missing integration is an accepted plan with explicit authority and fresh dependencies, followed by feedback about the effective outcome. Record what was observed, by whom, and when; distinguish a command issued, a device acknowledgement, readback, and a measurement of the actual result. Return a **residual** for an unmet requirement or a gap between the requested and effective outcome, with its limiting constraint and available recourse. If feedback is missing, report the affected outcome as unknown rather than treating it as success or confirmed failure.
4. **Provider boundaries.** The draft [routing plugin contract](routing/plugins.md) promises a stable Python interface, while the [SDK](README.md#protocol-specifications) defines language-neutral wire contracts and the Rust [component system](component-architecture.md) has a separate host interface. Define which interfaces are stable and how adapters project into the common graph before promising portable plugins.
5. **Offline scope.** The routing draft expects decisions from partial subgraphs, while the [catalog draft](routing/device-database.md#1-design-principles) puts canonical distribution on Connect. Specify what an offline peer can obtain from local discovery and cached definitions, which decisions require fresh policy or grants, and how it reports a missing dependency. Scope permanent physical attachment to the hardware KVMA case; [Node Definition](routing/node-definition.md#3-target-binding) also allows a virtual binding.

### Device Specification, Device IR, HAL, and Core

The **Device Specification** is the broad, descriptive model in the draft
[Physical Device Database](routing/device-database.md#2-entry-schema). A
catalog `DeviceEntry` describes a model or variant: how to recognise it, its
physical layout, interfaces, capabilities, internal topology, limits, and
provenance. A keyboard entry can describe key positions, layout, rollover,
and polling. The entry schema also names `MouseSpec`. At the complex end,
a dock can describe its hub, Ethernet adapter, audio, and display outputs;
a PC platform or router can carry its own category-specific blocks. The
catalog can describe a device even when Ozma has no driver for it.

A catalog entry is the shared description of a set of possible **device
instances** in the [Resource Graph](routing/graph-primitives.md#device). At
coarse resolution, a device can be described as a keyboard; at finer
resolution, by family, model, hardware revision, and ultimately the attached
unit. A decision can use the coarsest resolution that establishes its
requirements. Do not silently select a more specific match if the evidence is
ambiguous. Units matching the same model can have different attachments,
effective capabilities, and live state. For an enrolled Ozma node, the draft
[Node Definition](routing/node-definition.md) describes how a particular node
assembles its platform, gadget, buses, services, network, and target binding.

- **Ozma Core** is the portable node-runtime design. It composes feature
  modules with a target HAL. The Rust `ozma-node` is the current host runtime;
  it is not itself the proposed portable firmware reference Core.
- **Ozma HAL** (Hardware Abstraction Layer) implements target operations such
  as GPIO, I²C, SPI, or timing and exposes their limits. It maps logical
  bindings to resources actually assigned on the target. A HAL capability
  describes what the runtime can do; it does not grant a caller access to it.
- **Ozma Device IR** describes hardware, binding requirements, and bounded
  behaviour such as initialisation, sampling, and controls. It can be
  validated and packaged independently of the physical board. The delivered
  host path interprets a validated artifact over explicit bus bindings.
  Native lowering and portable firmware targets are separate, target-specific
  work; a successful host run does not qualify an MCU board.

The Device Specification informs discovery, planning, and presentation.
Existing drivers or a bounded Device IR program can provide executable
behaviour. For example, a standard keyboard can use the existing input path
without a Device IR artifact. An optional programmable feature should be
bound and authorised separately from the model match. The open integration
question is how catalog capabilities map to live graph ports or to verified
providers, especially for compound devices that use several providers.

See the [Device IR build plan](device-ir-build-plan.md#design-constraints) and
the [firmware execution plan](device-ir-esphome-execution-plan.md) for the
runtime, HAL, and artifact boundaries.

### Identity, state, and authority

In the target design, a definition can have several instances, an instance can
own several windows, a window can have several presentations, and an
interaction grant can be scoped to one target and endpoint. Moving a
presentation should preserve the instance and window; changing focus should
not silently change the presentation or grant another permission. Execution
placement is a separate decision from presentation placement.

Plans distinguish **observed state** (with source and freshness), **desired
state** (what was asked for), and **effective state** (what activated). The app
host owns runtime state; the target owns its local consent and input admission.
A controller can coordinate either without owning both. A peer-to-peer
dataplane exists today; creating a new, authorised composition while the
controller and Connect are unavailable is a separate architecture milestone.

### Presentation continuum

A logical window might be delivered as pixels, encoded video, drawing
commands, a scene, or a native interface generated from a declarative app
definition. These are alternative representations that may coexist in one
presentation, not conversion stages. Encoding, rasterisation, or composition
may run at different participants without moving the application runtime. A
fallback must account for what the user actually needs: video can preserve
appearance and still lose semantic actions or accessibility. See [Ozma Apps](apps-architecture.md)
and [remote scene integration](remote-scene-integration.md).

## Architecture acceptance milestones

See the [project plan](project-plan.md#work-packages) for work packages,
dependencies, and acceptance evidence.

1. **Plan to execution.** Carry a feasibility result into session admission.
   Report the selected plan, any revalidation failure, and what actually ran.
   Show picture and input evidence separately from session lifecycle readiness.
2. **Identity through handoff.** Keep one app instance and logical window
   across scene/video and endpoint changes; verify state continuity, separate
   input admission, and recovery when replacement preparation fails.
3. **Scoped peer authority.** Repeat an authorised session with previously
   paired peers and the coordinator offline. Define expiry and behaviour when
   the target cannot safely arbitrate input.
4. **Network IR feasibility.** Import one network, explain a permitted flow
   and an isolation requirement, and show what each of two different target
   adapters can represent before attempting a change. See the
   [Network IR acceptance slice](network-ir.md#first-acceptance-slice).

---

## Controller-led KVMA deployment

The diagram below illustrates a controller-led deployment, rather than the
fabric's logical domains. The detailed component notes that follow include
legacy Python/UDP paths; see the [cutover audit](phase4-cutover-audit.md) for
the current Rust runtime and rollout evidence.

```
┌──────────────────────────────────────────────────────────────┐
│  CONTROLLER  (Linux)                                         │
│                                                              │
│  ┌──────────┐  ┌───────────┐  ┌────────────┐  ┌─────────┐  │
│  │ REST API  │  │ WebSocket │  │  PipeWire  │  │   OBS   │  │
│  │  :7380   │  │   :7380   │  │   (audio)  │  │ (video) │  │
│  └──────────┘  └───────────┘  └────────────┘  └─────────┘  │
│         │              │              │               │      │
│         └──────────────┴──────────────┴───────────────┘      │
│                              │                               │
│                    Internal routing bus                      │
└──────────────────────────────┬───────────────────────────────┘
                               │
         ┌─────────────────────┼──────────────────────────┐
         │                     │                          │
┌────────┴───────┐   ┌─────────┴──────┐   ┌──────────────┴─────┐
│  Compute Node  │   │  Compute Node  │   │   Camera Node       │
│  (SBC / MCU)   │   │   (Soft Node)  │   │  (Ozma Camera /     │
└────────┬───────┘   └─────────┬──────┘   │   NVR / DIY OPi5)  │
         │  USB-C               │  TCP/IP  └──────────┬──────────┘
         │                      │                     │  TCP/IP
┌────────┴───────┐   ┌─────────┴──────┐   ┌──────────┴──────────┐
│  Target PC A   │   │  Target PC B   │   │  IP Cameras (PoE)   │
│  (sees: HID,   │   │  (any desktop) │   │  (Frigate runs      │
│   UAC, UVC)    │   │                │   │   on the node)      │
└────────────────┘   └────────────────┘   └─────────────────────┘
```

---

## Components

### Controller

Any Linux computer. A controller commonly hosts a graph view and resolver, but
is not the only place where intent interpretation or arbitration can run.
Remote graph services may provide those features or broker requests to
external providers.

Hosts:

- **REST API + WebSocket** (port 7380) — primary control plane for UIs, scripts, and node command push.
- **PipeWire** — audio session manager; routes microphone, speaker, and recording streams between nodes and local applications.
- **OBS** (optional) — video mixing; composites camera feeds and screen captures for recording or streaming scenarios.
- **mDNS listener** — discovers nodes advertising `_ozma._udp.local`, builds the node inventory.

The Controller does not sit in the USB signal path. It sends HID, audio, and video payloads over the LAN to the currently-active node.

### Compute Nodes

Small Linux SBCs or bare-metal MCUs. Supported platforms:

| Platform | Architecture | USB gadget support |
|---|---|---|
| Milk-V Duo S | RISC-V Linux | HID + UAC + UVC (configfs) |
| Raspberry Pi Zero 2 W | ARM Linux | HID + UAC + UVC (configfs) |
| Teensy 4.1 | Cortex-M7 bare-metal | HID + UAC (Arduino USB stack) |

Each node:

1. Presents USB gadget interfaces to its target PC via a USB-C cable (the target sees standard device classes).
2. Listens on UDP port 7331 for HID reports from the Controller.
3. Writes received HID reports directly to `/dev/hidg0` (keyboard) and `/dev/hidg1` (mouse).
4. Participates in audio routing via VBAN (port 6980) or Opus RTP (port 7340).
5. Optionally streams camera video via MJPEG (port 7332) as a UVC gadget source.

### Soft Nodes

Soft nodes emulate a hardware node using a QEMU VM. Instead of writing to `/dev/hidg0`, HID input is forwarded to the VM via QMP (QEMU Machine Protocol). Used for testing without hardware and for managing VMs as KVM targets.

### Agents

Agents run **inside** the target machine's OS (not on the node). They provide:

- Clipboard sync, display geometry, resolution changes
- Screen capture (for AI agent control)
- UI accessibility tree (for precise element targeting)
- Metrics collection (CPU, GPU, RAM, temps)

Agents are optional. The node works without one.

### Camera Nodes

Camera nodes are a distinct node type (`machine_class: "camera"`) that produce video and handle local inference rather than consuming HID. The KVMA fabric treats them as first-class nodes — they register via mDNS, authenticate with the mesh CA, and appear in the controller's node inventory alongside compute nodes.

**What camera nodes do:**
- Run Frigate locally — all decode and ML inference happen on the node, not the controller
- Expose camera streams (RTSP, HLS/MJPEG) via their registration metadata
- Forward Frigate events (doorbell press, person detected, face recognised) to the controller's AlertManager
- Participate in two-way audio (camera mic → node headset; node mic → camera RTSP backchannel)

**What camera nodes do not do:**
- No USB gadget (no HID, no UAC — `capabilities: []` for keyboard and mouse)
- No target PC — they produce video output rather than serving a workstation

**Controller CPU impact is flat.** The controller only receives event metadata, snapshot JPEGs on demand, and stream URLs. No raw video is decoded on the controller regardless of camera count. Adding cameras means adding camera node hardware; the controller's load does not grow.

**Zero-config camera auto-detection.** When a camera is plugged into an Ozma NVR's PoE port, the NVR's auto-configuration pipeline handles everything:

1. Camera powers up and gets an IP from the NVR's built-in DHCP server (dedicated PoE subnet)
2. ONVIF probe — `WS-Discovery` confirms it's a camera; `GetProfiles` and `GetStreamUri` retrieve all stream URLs and their resolution/codec/framerate; `GetCapabilities` detects audio, PTZ, and doorbell button support
3. Frigate config is generated automatically: record stream set to the highest quality profile, detect stream set to a low-resolution sub-stream for efficient inference, RK3588 NPU detector pre-configured
4. If the camera has a doorbell button or two-way audio, those are wired to the Ozma alert system automatically
5. The camera appears in the controller dashboard — typically within 30 seconds of being plugged in

For cameras that do not support ONVIF, the pipeline falls back to known manufacturer RTSP URL patterns and `ffprobe` stream detection. No YAML editing is ever required.

**DoorbellManager auto-discovery:** When camera nodes are registered, `DoorbellManager` reads `camera_streams` from `NodeInfo` to resolve RTSP and backchannel URLs automatically. Manual `OZMA_DOORBELL_CAMERAS` configuration is only needed for third-party cameras that are not managed by Ozma.

**Deploy anywhere — including remote locations.** Camera nodes register with Ozma Connect independently, the same way compute nodes do. This means a camera node establishes its own WireGuard relay tunnel and appears in the controller's node inventory regardless of whether it is on the same LAN. A camera at a holiday home, a parent's house, a rental property, or a workshop with its own 4G router shows up in your controller exactly like a camera in the next room — same node inventory, same dashboard, same scenario switching, same two-way audio. No VPN to configure, no port forwarding, no manual network plumbing. Plug in, enroll with Connect, it's in the mesh.

**Network placement — normal LAN, not IoT VLAN.** Third-party IP cameras are untrusted firmware and should be isolated on an IoT VLAN where only Frigate can reach them. Ozma Camera nodes are different: they hold a mesh CA certificate, authenticate mutually with the controller, and carry all traffic over XChaCha20-Poly1305 encrypted transport. They belong on the normal network (or the mesh overlay) — no VLAN configuration needed. Third-party cameras plugged into an Ozma NVR's PoE ports are isolated by the NVR's own firewall; only the local Frigate instance reaches them.

**Hardware options:**

| Option | Hardware | Approx cost | Notes |
|--------|----------|-------------|-------|
| Ozma Camera | OPi5 + PoE out port, Hailo-8L or RK3588 NPU, designed enclosure | TBD | Single camera, Frigate on-device |
| Ozma NVR 4 | OPi5 + 4-port PoE switch, single enclosure | TBD | 4 cameras, 6 TOPS RK3588 NPU handles all inference |
| Ozma NVR 8 | OPi5 + 8-port PoE switch, single enclosure | TBD | 8 cameras, same compute |
| DIY (single cam) | RPi 5 + PoE HAT (~$85) | ~$85 | Add Hailo-8L M.2 HAT (~$70) for full NPU inference |
| DIY (NVR 4) | Orange Pi 5 + TP-Link TL-SG1005P + 3D-printed enclosure | ~$115 | OPi5 plugged into switch uplink; 6 TOPS NPU, PoE+ (802.3at) |
| Existing machine | Any Linux machine + Frigate in Docker | ~$0 | `pip install ozma-agent`, set `machine_class: camera` |

The OPi5 + TP-Link TL-SG1005P DIY NVR 4 is the reference design the product hardware is built from. 4× 1440p at 5–10fps detection is comfortably within the RK3588S VPU and 6 TOPS NPU budget.

### Camera Recording Storage

Recording trigger and storage destination are independent choices.

**When to record** (configured per camera):
- Motion-triggered — Frigate's default; efficient, covers most use cases
- Object detection — only record when a specific class is detected (person, car, vehicle, animal)
- Event-triggered — doorbell press, recognised face, alarm zone crossing
- Continuous — full-time recording to local storage

**Where to store** (multiple destinations can be active simultaneously):

| Destination | How it works |
|-------------|-------------|
| **Connect cloud** | NVR encrypts footage with the user's own key before upload. Connect stores only ciphertext — it cannot view, process, or hand over footage even under legal compulsion. Connect manages storage cycling. This is the easiest option and requires no local infrastructure. |
| **Local NVR storage** | Frigate records directly to an attached SSD or NVMe drive on the NVR. Works fully offline. |
| **NAS / network storage** | Frigate mounts an NFS or SMB share. For cameras on the local network this is direct. For remote cameras (holiday home, etc.) the footage travels over the Connect relay tunnel to the home NAS — the camera's remote location is transparent. |
| **S3-compatible storage** | Frigate's S3 recording backend supports Backblaze B2, Wasabi, Minio, or AWS S3. Optional client-side encryption before upload for non-Connect destinations. |
| **Connect cache/backup** | An encrypted backup copy stored in Connect alongside any primary storage. Provides redundancy against local storage loss — including the scenario where an intruder takes the NVR, in which case the footage of the intrusion is still in Connect. |

**Zero-knowledge encryption.** The encryption key for Connect cloud recording is generated on the user's controller and never leaves their devices. Connect receives ciphertext and a nonce. There is no server-side decrypt path — this is architecturally enforced, not a policy statement.

### Bridge Nodes

Bridge nodes (`machine_class: "bridge"`) are satellite WiFi access points for larger houses where a single controller AP doesn't provide full coverage. They register with the controller as managed nodes and are configured from the dashboard like any other hardware.

**What a bridge node provides:**
- **IoT SSID** — default-deny, per-device firewall rules, onboarding workflow (device joins onboarding SSID → profiled → moved to IoT SSID with appropriate outbound rules)
- **Client SSID extension** — optional second radio for normal client traffic, extending the main network's reach
- **Mesh backhaul** — 802.11s or WDS back to the controller, single uplink Ethernet, or PoE-powered wall mount

For smaller deployments the controller's built-in hostapd AP (via USB WiFi dongle) is sufficient. The Ozma Bridge is for houses where you need managed IoT coverage in a garage, garden, utility room, or second floor that the controller can't reach.

---

## Backup

### Default On, Opt-Out

When a node is added, the agent analyses its profile directory and immediately offers a backup plan with a concrete estimate:

> "We found ~8 GB of documents, photos, and settings (apps and caches excluded — reinstallable).
> With the default backup plan: 7 daily snapshots, 4 weekly, 12 monthly.
> Your files change ~40 MB/day. Estimated total storage: ~11 GB. Cost on Connect: ~$0.07/month."

One click to start. "Not now" resurfaces after 30 days. The estimate is computed from file modification timestamps before the first backup — no guessing.

### Backup Stack

- **Restic** — primary engine. Single Go binary, Linux/macOS/Windows/FreeBSD/OpenBSD, content-addressed deduplication, AES-256 encrypted repos, native S3/SFTP/local/Azure/GCS/REST support. Repository password derived from the controller master key — zero-knowledge on Connect.
- **ZFS/BTRFS snapshots** (via Snapper) — filesystem-consistent snapshots before backup when available.
- **partclone** — sector-aware disk imaging for full disk backup mode (only used blocks).

### Four Backup Modes

**"Backup my files"** (default) — profile directory tree, files modified in the last 90 days, preview before start.

**"Smart backup"** — same, plus aggressive exclusions of reinstallable content: `node_modules/`, `.cargo/`, `__pycache__/`, Steam game caches, `/Applications`, `C:\Program Files`, build directories, `.venv/`, Docker cache, VM images, files >500 MB, `.Trash`.

**"Backup the disk"** — `partclone` image stored in a Restic repo. Supports no-touch restore: the node presents a bootable USB (via `virtual_media.py` + USB mass storage gadget), the BIOS boots from it, and a recovery OS restores the image over the network with zero user interaction.

**"Advanced"** — arbitrary includes/excludes, Restic tags, custom schedule, custom retention policy. Full Restic surface.

### Adaptive Scheduling

Backup runs automatically when conditions are right — CPU low, home network, bandwidth available, not in a meeting, plugged in. It backs off when CPU spikes, a meeting starts, bandwidth is saturated, or the battery is low. The `--limit-upload` flag is set dynamically from available bandwidth. No configuration required; advanced users can override.

### Selective Restore

The restore path you want 99% of the time:

1. Select node → "Restore files"
2. Calendar timeline of snapshots
3. Browse directory tree at that point in time
4. Select files/folders → restore to original or new location

Full disk restore is a separate "Disaster Recovery" path. Ransomware recovery (restore to a pre-infection snapshot) is explicitly supported and called out in the UI.

### Retention

Default: `--keep-daily 7 --keep-weekly 4 --keep-monthly 12`. Runs automatically after each backup. Configurable per profile. Business plans use fixed, unalterable retention (see below).

### Application Inventory

An `apps_snapshot.json` is stored with every backup, capturing all installed applications via osquery and native package managers (apt/dnf/brew/winget/pkg, flatpak, snap, pip/cargo/npm globals). On restore: batch auto-install for package-manager apps + download links + manual list for the rest. Steam games are restored by App ID.

### Backup Destinations

Restic supports any destination — local disk, NAS (NFS/SMB), S3-compatible storage (B2, Wasabi, Minio, AWS), or Connect cloud. Multiple destinations can be active simultaneously. Connect is the default for new users: zero configuration, storage cycling managed automatically, footage encrypted with the user's own key before upload.

### Business Plans: Immutable Backups

Business backups use Restic append-only mode combined with S3 Object Lock (Compliance mode). Clients cannot delete history; not even Connect admins can alter snapshots within the retention window. A secondary admin domain owns the GFS rotation schedule; the user's account has write and read-only access.

| Actor | Can do | Cannot do |
|-------|--------|-----------|
| User | Add snapshots, restore | Delete snapshots, change retention |
| Connect support | Nothing | Alter retention, delete (Object Lock) |
| Connect backup service | GFS rotation on fixed schedule | Anything outside schedule |
| Attacker with machine access | Add new snapshots | Erase existing history |

This satisfies Essential Eight Maturity Level 3 for backup and recovery, and covers SOC 2, ISO 27001 A.12.3, PCI DSS 9.5/10, and HIPAA §164.308(a)(7). Legal holds can suspend GFS rotation for specific snapshots pending litigation.

### Platform Support

| Platform | Filesystem-aware | Disk restore | No-touch? |
|----------|-----------------|--------------|-----------|
| Linux | ZFS/BTRFS/LVM snapshot | partclone | ✅ Full |
| macOS (Intel) | APFS tmutil snapshot | asr from image | ✅ Full |
| macOS (Apple Silicon) | APFS tmutil snapshot | Limited (secure boot) | ⚠️ Partial |
| Windows | VSS `--use-fs-snapshot` | WinPE + `dism /Apply-Image` | ✅ Full |
| FreeBSD | ZFS first-class, UFS dump/restore | mfsBSD + zfs receive | ✅ Full |
| OpenBSD | FFS dump/restore | Install media + restore script | ✅ Full |

### Controller Self-Backup

The controller is a managed backup target like any other node. It backs up to any configured destination (ideally offsite). Controller config backup — mesh CA keypair, scenarios, scenarios — is part of the Connect encrypted backup and is recovered automatically when the controller master key is restored.

---

## Data Paths

### HID (keyboard + mouse)

```
evdev capture (Controller)
    → UDP packet (8-byte HID report)
    → Active node (port 7331)
    → /dev/hidg0 or /dev/hidg1
    → Target PC USB stack
```

Switching changes which node receives packets. The USB connection never moves.

### Audio

Two transport mechanisms:

- **PipeWire (local):** For soft nodes on the same host. `pw-link` connects the active node's audio source to the output sink. Switch latency ~8ms.
- **VBAN (network):** For hardware nodes. UDP audio at 48kHz/16-bit stereo, ~188 frames/sec.

### Video

- **VNC → HLS/MJPEG:** Soft nodes expose VNC; the controller transcodes to HLS for dashboard previews.
- **HDMI capture:** Hardware nodes with capture cards provide V4L2 → ffmpeg → HLS/MJPEG.
- **RTP H.265:** Video nodes stream directly over the mesh.

---

## Scenario Model

A **scenario** is a named, selectable intent preset. Selecting it expresses a
desired outcome; it does not directly command a fixed node or pipeline. The
graph resolves the scenario against current state, so the selected devices,
services, and transports may change as availability and capabilities change.
Scenario definitions MAY include optional requirements and preferences, but
need not prescribe implementation details.

```json
{
  "id": "workstation",
  "name": "Workstation",
  "intent": { "kind": "desktop", "target": "workstation" },
  "color": "#4A90D9"
}
```

Scenarios are stored in `controller/scenarios.json` and managed via the REST API.

---

## Users and Zones

**Users** are the identity layer above Controllers. Each user owns a **zone** — a collection of controllers, nodes, and registered services.

```
User (alice)
  └── Zone ("Alice's Home")
       ├── Controller (home office)
       │    ├── Node A → Workstation PC
       │    └── Node B → Gaming PC
       └── Controller (study)
            └── Node C → Laptop dock
```

- One user can own multiple controllers (home, office, holiday house).
- Multiple users can link controllers into a **local mesh** (housemates on the same LAN).
- Each user has explicit ownership of their devices — "share everything" is a policy preset, not a special case.

Users are managed via `controller/users.json` and the REST API (`/api/v1/users`).

---

## Service Proxy

The Controller acts as a **reverse proxy** for internal services (Jellyfin, Gitea, Immich, etc.). Services are registered with a subdomain and the proxy routes requests based on the `Host` header.

```
jellyfin.alice.c.ozma.dev
    → DNS (Connect)
    → Controller (port 443, wildcard cert)
    → Reverse proxy to 192.168.1.50:8096
```

- **Connect subdomain**: each user gets `*.username.c.ozma.dev` with a wildcard Let's Encrypt certificate.
- **DNS-01 challenge**: coordinated via Connect (it controls the `ozma.dev` DNS zone). The TLS private key never leaves the controller.
- **Without Connect**: works as a plain HTTP proxy on the LAN using `*.localhost` matching.
- **Health monitoring**: background checks every 30 seconds per service.

Registered services are stored in `controller/services.json`.

---

## Identity Provider

The Controller runs a built-in **OIDC-compatible identity provider** that centralises authentication for the entire household or organisation.

- **Password login** for local users
- **Social login** (Google, Apple, GitHub) via OAuth2
- **Enterprise federation** with AD/Entra/LDAP
- **Session management** via httponly cookies
- **OIDC provider for LAN services** — Gitea, Nextcloud, etc. can point at `/.well-known/openid-configuration` for SSO

The IdP gates: the dashboard, proxied services (via session cookie), cross-user sharing, and API access (OIDC tokens alongside existing Ed25519 JWTs).

---

## Sharing

Users on linked controllers can share resources with explicit grants:

```
Alice shares her Jellyfin with Bob:
  bobsjellyfin.alice.c.ozma.dev
      → Alice's controller (authenticated via IdP)
      → WireGuard tunnel (LAN) or Connect relay (internet)
      → Bob's controller
      → Bob's Jellyfin
```

- **Share grants** specify grantor, grantee, resource type (service, node, audio, display), permissions, and optional expiry.
- **Local mesh**: controllers discover each other via mDNS (`_ozma-ctrl._tcp.local.`) and pair via the existing mesh CA.
- **Connect relay**: same mechanism but tunnelled through the Connect relay infrastructure for cross-internet sharing.
- Entry point is always the grantee's own domain — the tunnel chain is transparent.

---

## VPN

The Ozma app includes an optional VPN built on the existing WireGuard mesh
infrastructure. Three modes are available:

- **Tier 1 — Home exit**: all traffic routed through your controller. Your home
  ISP sees the traffic; no third party does. Genuinely no logs because you
  control the hardware. Included, no extra cost.
- **Tier 2 — Connect relay exit**: traffic exits via Ozma Connect relay servers.
  Ozma Connect can see this traffic — this is explicitly not zero-knowledge and
  is stated as such. Included in Connect plans.
- **Tier 3 — Third-party exit nodes** (planned): partnered exit infrastructure
  for geographic flexibility. Disclosed per-provider.

Full tunnel, split tunnel, per-app routing, DNS-over-WireGuard, and an optional
kill switch are all configurable. See [vpn.md](vpn.md) for the full explanation
of what VPN does and does not provide.

---

## External Publishing

Services can be published to the internet under `.e.` subdomains:

| Domain pattern | Meaning |
|---|---|
| `jellyfin.alice.c.ozma.dev` | Internal — Connect mesh only |
| `jellyfin.alice.e.ozma.dev` | External — internet-accessible |

Two modes:
- **Private**: authenticated via the user's IdP — access your own services from outside.
- **Public**: open to anyone (requires admin confirmation). For blogs, public media servers, etc.

External publishing requires Ozma Connect for DNS and relay infrastructure.
