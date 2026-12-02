# Ozma

[![CI](https://github.com/ozmalabs/ozma/actions/workflows/ci.yml/badge.svg)](https://github.com/ozmalabs/ozma/actions/workflows/ci.yml)
[![License: AGPL v3](https://img.shields.io/badge/License-AGPL_v3-blue.svg)](https://www.gnu.org/licenses/agpl-3.0)
[![Rust 2021](https://img.shields.io/badge/rust-2021-orange.svg)](https://www.rust-lang.org/)
[![SDK: MIT](https://img.shields.io/badge/SDK-MIT-green.svg)](https://github.com/ozmalabs/ozma-sdk)
[![PRs Welcome](https://img.shields.io/badge/PRs-welcome-brightgreen.svg)](https://github.com/ozmalabs/ozma/pulls)

> **Easy things automatic. Hard things easy. Amazing things possible.**

Ozma is a software-defined **KVMA router** — Keyboard, Video, Mouse, and Audio,
routed over a network. A node attaches permanently to one machine over USB and
presents itself as a keyboard, mouse, audio device, and network card. The
controller switches focus by changing which node receives input. **The USB cable
never moves.**

```
Physical keyboard / mouse / display
                 │
        ┌────────┴─────────┐
        │    Controller    │  Python daemon · REST + WebSocket · routing
        └────────┬─────────┘
                 │  QUIC / WebTransport (ozma-transport)
     ┌───────────┼───────────────┐
     │           │               │
┌────┴─────┐ ┌───┴──────┐ ┌──────┴──────┐
│ Hardware │ │ Soft node│ │ Desktop     │
│ node SBC │ │ (QEMU VM)│ │ agent       │
│ USB HID  │ │ QMP + HID│ │ virtual seat│
└────┬─────┘ └───┬──────┘ └──────┬──────┘
     │ USB       │ USB/IP         │ virtual
┌────┴─────┐ ┌───┴──────┐ ┌──────┴──────┐
│ Machine A│ │ Machine B│ │ Machine C   │
└──────────┘ └──────────┘ └─────────────┘
```

No signal interruption on switch, no host software on the target for hardware
nodes, and no USB re-enumeration.

---

## Current architecture: Rust-first

The Rust workspace is the product. The Python controller is still the
production controller and is a separate migration workstream; the Rust node
bridges to it through `ozma-node/src/controller_compat.rs`.

| Binary | Crate | Role |
|---|---|---|
| `ozma-node` | `ozma-node` | Node runtime. Profiles: hardware SBC, `--profile vm`, `--profile desktop` |
| `ozma-virtual-node` | `ozma-softnode` | Hypervisor supervisor: one `ozma-node --profile vm` per QEMU/KVM VM |
| `ozma-multiseat` | `ozma-multiseat` | Multi-seat planner and per-seat node supervisor |
| `ozma-client` / `ozma-play` | `ozma-client` | Native client library and headless session probe |
| `ozma-drivers` | `ozma-drivers` | Stream Deck, gamepad and evdev input drivers |
| `ozma-desktop` | `ozma-desktop` | Windows notification-area shell |

`ozma-agent` is **deprecated**; desktop-seat work happens in
`ozma-node --profile desktop`.

The Python `node/`, `softnode/` and `agent/` trees are feature-frozen for a
one-release rollback. Deletion is gated on the cutover audit. The Python
`controller/` remains live.

### Interfaces and SDK

- **Protobuf is the canonical session protocol** (`ozma.v1`), with JSON as the
  legacy/control-handshake path. Display definitions remain canonical JSON.
- **Device IR** describes sensors, buses and control programs declaratively;
  **Display IR** covers widget/scene/remote-UI presentation.
- The **MIT-licensed SDK** ([`ozmalabs/ozma-sdk`](https://github.com/ozmalabs/ozma-sdk))
  owns the proto files, JSON schemas, IR specifications and authoring
  libraries. It is mounted here as the `sdk/` submodule, pinned to a release
  tag. Build widgets, apps, modules, device definitions and clients without
  depending on AGPL runtime code.

---

## What Ozma provides

**Core KVMA**
- Keyboard, mouse and audio routing between machines; switching changes routing
  only, never USB
- Hardware nodes (SBC/RISC-V), soft nodes (QEMU VMs) and desktop seats
- HDMI capture for streaming and remote viewing; agent-based virtual displays

**Transport and media**
- Native QUIC and WebTransport sessions (`ozma-transport`, quinn + rustls),
  with TLS 1.3 and certificate pinning
- H.264/HEVC/AV1/MJPEG capture and encode: V4L2, PipeWire, X11, XDG Portal,
  QMP, Looking Glass, VNC
- Opus audio over the native transport; PipeWire/ALSA capture and playback
- RTSP/RTP and HLS compatibility paths

**Input and control surfaces**
- USB HID gadget, uinput and QMP input sinks; absolute/relative pointer, touch,
  pen, gamepad, clipboard
- MIDI controllers, Elgato Stream Deck, OSC, generic evdev, gamepads

**Audio**
- PipeWire graph routing with a real-time watcher
- VBAN, AirPlay, Spotify Connect, RTP, ROC and Snapcast output targets
- Room correction (sweep → FFT → parametric EQ → PipeWire filter-chain)

**Displays and IR**
- Virtual displays, EDID generation, topology and DDC/CI control
- Device IR: declarative device definitions with importers for CMSIS-SVD, DBC,
  DeviceTree and DDSL
- Display IR: widget trees, application graphs, remote UI frames and asset packs
- Three-tier screen rendering (server frames, native on-device, constrained)
  with Stream Deck, OLED, e-ink and LED-matrix drivers

**AI and automation**
- MCP tool server for Claude Desktop/Code and remote agents
- Set-of-Marks vision, OmniParser/YOLO/Ollama providers, RPA and visual tests
- Screen reader (OCR + UI element detection)

**Mesh and security**
- WireGuard overlay (`10.200.0.0/16`), Ed25519 identities, enrollment and
  approval, scoped session tokens and consent gating
- Aperture policy model for capability and privacy constraints
- Optional VPN tiers and Connect relay; DNS integrity verification

**Enterprise and cameras (optional modules)**
- IdP/OIDC/SAML, MDM bridge, SIEM/threat intelligence, compliance evidence
- Camera nodes with Frigate integration and encrypted footage backup

---

## Repository layout

```
ozma-node/          Node runtime (hardware, VM and desktop profiles)
ozma-softnode/      Hypervisor supervisor (ozma-virtual-node)
ozma-multiseat/     Multi-seat planner and supervisor
ozma-client*/       Native, wasm and Android clients
ozma-transport*/    QUIC, WebTransport, channels and framing
ozma-protocol*/     Domain contract, generated protobuf, JSON/protobuf codec
ozma-capture/       V4L2, PipeWire, X11, portal, QMP, VNC, Looking Glass
ozma-encode/        OpenH264/VAAPI encode
ozma-audio/         ALSA/Opus audio and routing
ozma-pipewire/      Native PipeWire graph access
ozma-input/         HID gadget, uinput and QMP input sinks
ozma-display*/      Virtual displays, EDID, display IR
ozma-device-ir/     Declarative device programs and importers
ozma-component/     Signed, userspace node components
ozma-api/           Axum node HTTP/WS API
ozma-auth/          Scoped tokens, consent and pairing
ozma-mesh/          WireGuard mesh and mDNS
ozma-sync/          Content-defined chunking, BLAKE3 + Zstd
controller/         Python controller (REST + WebSocket, routing, enterprise)
sdk/                MIT contracts and authoring SDK (git submodule)
firmware/           ESP32 screen firmware
renderer/           Node.js frame renderer
dev/                QEMU dev harness and build scripts
docs/               Architecture, protocols, security, plans
tests/              Unit, integration and E2E tests
```

---

## Quick start

Build and test the Rust workspace:

```bash
make build      # release binaries: ozma-node, ozma-virtual-node, ozma-multiseat
make test       # cargo test --workspace
make check      # cargo check --workspace --all-targets
make clippy     # clippy -D warnings
make demo       # demo with the Rust node backend (default)
```

Run the controller (Python):

```bash
cd controller
python3 -m pip install -r requirements.txt
python3 main.py
```

The controller serves `http://localhost:7380`. Nodes register over mDNS, or
directly with `--register-url` when multicast does not cross the network.

Clone with submodules so `sdk/`, `tinynode/` and `site/` are present:

```bash
git clone --recursive https://github.com/ozmalabs/ozma.git
```

The full QEMU hardware harness (RISC-V node, target VMs, USB/IP chain) lives in
[`dev/`](dev/README.md); the legacy Python soft-node demo is `make demo-python`.

---

## Ports

| Port | Protocol | Purpose |
|---|---|---|
| 7380 | TCP | Controller REST API + WebSocket |
| 7381 | TCP | MCP server (loopback by default) |
| 7382 | TCP | Node HTTP API (multi-seat uses 7382+N) |
| 7384 | UDP | Native QUIC / WebTransport sessions (`http_port + 2`) |
| 7390 / 7391 | TCP | Frame renderer / native screen WebSocket |
| 51820 | UDP | WireGuard mesh |
| 6980 | UDP | VBAN audio (legacy/Python path) |
| 7331+ | UDP | Legacy UDP HID (Python rollback path only) |
| 3240 / 2222 | TCP | Dev harness: USB/IP / SSH to the RISC-V node VM |

Native media flows over QUIC/WebTransport, not the legacy UDP ports.

---

## Status and documentation

| Document | Contents |
|---|---|
| [Rust reconciliation plan](docs/rust-reconciliation-plan.md) | Python → Rust cutover, phases and gates |
| [Parity matrix](docs/parity-matrix.md) | Provider-level parity and remaining gaps |
| [Plan execution status](docs/plan-execution-status.md) | What is merged and tested |
| [Phase 4 cutover audit](docs/phase4-cutover-audit.md) | Current blockers and deletion criteria |
| [Architecture](docs/architecture.md) | System overview and components |
| [Protocols](docs/protocols.md) | Wire formats, ports and versioning |
| [Security](docs/security.md) | Identity, mesh, enrollment and OTA signing |
| [SDK](https://github.com/ozmalabs/ozma-sdk) | MIT proto, schemas, IR specs and authoring guides |

Kernel QUIC is available on mainline-next kernels and ships by default in
Ozma OS; the transport layer is designed for an in-kernel datapath with
userspace QUIC as the fallback on other operating systems.

---

## License

**Runtime code:** AGPL-3.0-only with the Ozma plugin exception. The controller,
nodes and agents are free software under the GNU Affero General Public License
v3; third-party plugins loaded through the plugin API may use any licence.

**SDK:** MIT. Proto definitions, JSON schemas, IR specifications, codegen,
validators and authoring libraries live in
[`ozmalabs/ozma-sdk`](https://github.com/ozmalabs/ozma-sdk).

**Hardware designs** (PCB, enclosures): proprietary.

**Runtime documentation:** CC-BY-4.0. SDK specifications and authoring guides
are MIT.

Copyright (C) 2024–2026 Ozma Labs Pty Ltd.
