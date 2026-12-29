# Ozma

[![CI](https://github.com/ozmalabs/ozma/actions/workflows/ci.yml/badge.svg)](https://github.com/ozmalabs/ozma/actions/workflows/ci.yml)
[![Runtime: AGPL v3](https://img.shields.io/badge/Runtime-AGPL_v3-blue.svg)](COPYING)
[![SDK: MIT](https://img.shields.io/badge/SDK-MIT-green.svg)](https://github.com/ozmalabs/ozma-sdk)

> **Easy things automatic. Hard things easy. Amazing things possible.**

**Ozma is an open-source fabric for making devices, applications, and services work together.** Describe what you want to do, and Ozma uses a graph of the capabilities, connections, and permissions in your setup to work out what it can deliver.

Viewing and controlling a second computer from your desk is one of the most mature examples. Ozma can route keyboard, video, mouse, and audio (KVMA) across machines. In a hardware-node setup, the node stays attached to its target over USB; changing focus changes which node receives input. The same architecture is designed to support outcomes such as continuing a running app window on another display while leaving the app on its original machine. That full handoff is still in development.

## Start with a task

**OzmaDesk** is the place to start. Try the [Linux desk preview](https://ozma.sh/#install) to register a desktop node, or [review a session](docs/getting-started.md#review-a-session) with a supported target.

The [Ozma family guide](docs/ozma-family.md) shows where the same equipment fits elsewhere. On a living-room TV, **OzmaMedia** starts with the film, **OzmaVideo** with the source to show, and **OzmaHome** with the room. These names describe overlapping uses of one Fabric. The guide distinguishes working examples from design goals.

## Project status

**Ozma is preparing for an alpha.** The code covers a wide range of setups, with uneven maturity across features and platforms. Start with the documented workflows below and treat other combinations as experimental. Local Ozma runs without a Connect account.

The [Python controller](controller/) remains the running controller and hosts the web UI. The [Rust node runtime](ozma-node/) serves hardware, desktop, and VM profiles; the [virtual-node supervisor](ozma-softnode/) manages QEMU/KVM targets. Native clients, transports, and device runtimes are also developed in Rust. The legacy Python node and agent paths are retained for rollback during the transition.

| Area | What you can explore |
| --- | --- |
| **Setup and sessions** | Choose an outcome and target, check feasibility, and request access for the target to approve. The [Setup preview](docs/routing/intent-entry-preview.md) can suggest supported intents using a local model with a rule fallback. It does not start a route as you type. The feasibility check and the admitted session are still separate; a Ready state alone does not prove live picture or input. |
| **Input, video, and audio** | Native sessions have capture and input providers for specific hardware, desktop, and VM profiles. Linux audio uses PipeWire; [Windows audio](docs/routing/windows-audio-implementation-plan.md) is an active workstream with separate device and driver acceptance. See the [routing implementation](docs/routing/implementation.md) for the graph and provider boundaries. |
| **Applications and displays** | Use the [Application Graph](docs/apps-architecture.md), [Display IR](docs/display-platform/README.md), and [remote scenes](docs/remote-scene-integration.md) to describe apps, windows, widgets, and how they are presented. The [public widget repository](https://github.com/ozmalabs/ozma-widgets) documents free pack authoring and offline use. Check each release for actual payloads; the `retro-gauges` metadata seed alone cannot be installed. |
| **Devices and firmware** | [Device IR](docs/device-ir-build-plan.md) describes hardware and bounded operations on supported host bindings. The SDK also defines [firmware composition and HAL contracts](https://github.com/ozmalabs/ozma-sdk/blob/75659d3bd5bc363fc0cfb20c95d3c3545dad9972/spec/prose/device-firmware-core.md) and [firmware provenance](https://github.com/ozmalabs/ozma-sdk/blob/75659d3bd5bc363fc0cfb20c95d3c3545dad9972/spec/prose/device-firmware-provenance.md). A schema or host test does not qualify a firmware target; see [device platform coverage](docs/device-platform-service-coverage.md). |
| **Mesh and transport** | Ozma develops encrypted native sessions and mesh paths, including WireGuard and userspace QUIC, with transport-specific acceptance tests. [QUIC and TURN evidence](docs/transport-quic-turn-acceptance.md) is separate from Connect service access. [Network IR](docs/network-ir.md) is a draft for modelling and managing network capabilities and policy. |

## Get started

[Choose a local workflow](docs/getting-started.md) before installing anything.
The development controller below runs alone. The website desk preview builds
a pinned checkout and also starts a desktop node. The repository's `install.sh`
is a separate installer; inspect its options before making system changes.

### Run the controller locally

On Linux, use Python 3.11+, Node.js 22, npm, Make and Rust with Cargo and rustup. The [UI build](controller/ui/README.md) needs the `wasm32-unknown-unknown` target for Media. Check with `rustup target list --installed`; if missing, install with `rustup target add wasm32-unknown-unknown`. Clone the repository and initialise the pinned SDK:

```bash
git clone https://github.com/ozmalabs/ozma.git
cd ozma
git submodule update --init --recursive sdk

python3 -m venv .venv
. .venv/bin/activate
python -m pip install -r controller/requirements.txt

npm ci --prefix controller/ui
npm run --prefix controller/ui fetch:intent-model
make ui

python controller/main.py --host 127.0.0.1 --virtual-only
```

Open [the controller UI](http://127.0.0.1:7380/ui/). This starts the controller on loopback in test-harness input mode. To try a session, follow the [Windows setup walkthrough](docs/gui-configuration-alpha.md) for a tray and node setup, or use the [VM demonstration](docs/getting-started.md#vm-demonstration) to explore VM targets with `make demo` from the repository root. The harness needs additional dependencies and VM images. For native builds and platform dependencies, see the [Rust CI build](.github/workflows/rust.yml); `make build`, `make check`, and `make test` are the developer entry points.

## Ozma Connect

Ozma Connect is the separately operated hosted service. This repository contains the public client, controller-side adapter, and versioned integration contracts. The service backend is developed separately.

The first Connect alpha is planned to be **free and invite-only**, with no payment collection. The initial access path is a non-admin native client checking controller summary and node status over a scoped, encrypted connection. External end-to-end acceptance is still required before inviting testers. The browser-to-mesh dashboard, mesh-to-mesh offers, and **Force Full Zero Knowledge** mode are separate planned capabilities. See the [remote-access integration plan](docs/connect-remote-access-integration-plan.md).

## SDK and documentation

The [Ozma SDK](https://github.com/ozmalabs/ozma-sdk) is the MIT-licensed home of the canonical Protobuf, schemas, IR specifications, validators, and authoring contracts. The runtime pins the SDK as the [`sdk/`](sdk/) submodule. The broader reference-standard and optional profile work is in development; a draft or conformance fixture does not establish runtime support.

- [System architecture](docs/architecture.md) — resource graph, intent and authority, presentation, interaction, and the device platform
- [Core build and integration plan](docs/core-build-integration-plan.md) — from Setup to observed session effects, application handoff, and peer operation
- [Documentation index](docs/README.md) — platform guides, specifications, and implementation evidence
- [Project plan](docs/project-plan.md) — work packages, dependencies, SDK adoption, and release gates
- [Contributing](CONTRIBUTING.md) · [Security reporting](SECURITY.md)

## License

Runtime code is **AGPL-3.0-only with the Ozma plugin exception**; see [COPYING](COPYING). Runtime documentation is **CC BY 4.0**. The separately maintained SDK is **MIT**. Ozma Labs' proprietary hardware designs are not covered by those software licenses.
