# Ozma Documentation

Technical documentation for the Ozma software-defined KVM fabric.

## Contents

- [Architecture](architecture.md) — fabric domains, Ozma Core and HAL, Device IR, and implementation gaps
- [SDK reference and migration](sdk-reference-standard-plan.md#published-reference) — pinned portable contracts, draft profiles, and qualification evidence
- [SDK implementation completion plan](sdk-implementation-completion-plan.md) — SDK gaps, parallel work packages, and acceptance gates
- [Core feature build and integration plan](core-build-integration-plan.md) — staged agent work for contracts, Setup, application identity, handoff, devices and offline peers
- [Network IR proposal](network-ir.md) — portable topology, protocol profiles, flow policy, and network-device adapters
- [NetworkDeviceSpec and provider landscape](network-device-spec.md) — standards, provider surfaces, versioned capabilities, deviations, and acceptance fixtures
- [Network build and integration plan](network-build-integration-plan.md) — current assessment, agent work packages, provider qualification, and rollout gates
- [Device Specification / Physical Device Database](routing/device-database.md) — draft catalog model for peripherals, compound hardware, and infrastructure
- [Protocols](protocols.md) — wire protocol specifications, packet formats, port assignments
- [Security](security.md) — device identity, WireGuard mesh, enrollment, OTA signing, threat model
- [Getting Started](getting-started.md) — prerequisites, dev harness setup, first switch
- [Aperture policy plan](aperture-policy.md) — capability and security negotiation model, grants, consent, and revocation
- [GUI configuration alpha plan](gui-configuration-alpha-plan.md) — intent-led setup, progressive configuration detail, tray integration, and release gates
- [GUI configuration alpha guide](gui-configuration-alpha.md) — current Windows tray and setup journey, build instructions, and supported limits
- [Video over USB plan](usb-video-plan.md) — virtual display sink, UVC camera, and raw Ozma USB link design
- [Rust reconciliation plan](rust-reconciliation-plan.md) — replacing the Python node stack with `ozma-node` profiles, providers, and parity gates
- [Device IR build plan](device-ir-build-plan.md) — declarative device definitions, compiler, runtime, and acceptance checkpoints
- [Device IR and ESPHome execution plan](device-ir-esphome-execution-plan.md) — authorization, compatibility evidence, ESPHome bridge, buses, and signed update phases
- [Device IR and ESPHome execution status](device-ir-esphome-execution-status.md) — acceptance evidence, unresolved requirements, and hardware gates
- [Device IR timed I/O acceptance](device-ir-timed-io-acceptance.md) — NEC waveform and bounded pulse-capture software evidence
- [Device IR MCP23017 acceptance](device-ir-mcp23017-acceptance.md) — GPIO expander transcript tests and datasheet limits
- [ESP32 ROM programmer acceptance](phase5b-espressif-rom-acceptance.md) — bounded ROM protocol backend, fake transport evidence, and flash/recovery gates
- [Modbus RTU assessment](phase4-modbus-protocol-assessment.md) — serial transport, authenticated route, startup configuration, and peer/hardware gates
- [Device IR WS2812B acceptance](device-ir-ws2812-acceptance.md) — datasheet-derived addressable RGB profile and transcript evidence
- [Multi-seat plan](multi-seat-plan.md) — multiple users on one physical PC, each seat exposed as an Ozma node
- [Rust multi-seat foundation](multiseat-rust.md) — planning crate (`ozma-multiseat`), current scope, and remaining node/OS integration
- [Node ↔ Hermes parity plan](node-hermes-parity.md) — Rust node feature parity, remote displays, session/media architecture, UX, roadmap
- [Remote scene graph integration plan](remote-scene-integration.md) — native presentation, media resources, adaptive rendering, and compatibility
- [Protobuf-core protocol plan](protobuf-core-plan.md) — protobuf negotiation/meta contract, JSON display definitions, field tables, and compact updates
- [Display device adapters](display-device-adapters.md) — browser, SBC/e-ink, MCU, Stream Deck, MIDI/OSC, RGB, and native adapter guidance
- [Display widget and theme library research](display-widget-library-research.md) — vendorable widget/chart libraries, theme sources, licensing, and safe theme-pack design
- [Display platform execution plan](display-platform-execution-plan.md) — phased tasks for the lossless Widget IR, asset repository/shared database, fonts, renderers, and importers
- [Software source management plan](software-source-management-plan.md) — Steam/Microsoft Store/native package sources, inventory, reporting, and update-state model
- [Node component distribution plan](node-component-distribution-plan.md) — signed, userspace package delivery and rollback for Rust node components
- [Parity matrix](parity-matrix.md) — Python → Rust parity gates, current evidence, and gaps
- [Plan execution status](plan-execution-status.md) — what is merged and tested so far
- [Phase 4 cutover audit](phase4-cutover-audit.md) — current Python→Rust cutover matrix, blockers, deletion criteria, rollback tags, and staged plan (2026-11-25; Phase 4 not complete)

## Protocol Specifications

The canonical protocol contracts live in the MIT-licensed
[`ozma-sdk`](https://github.com/ozmalabs/ozma-sdk) repository, mounted here as
the `sdk/` submodule:

- `sdk/spec/proto/ozma/v1/` — protobuf session protocol (package `ozma.v1`)
- `sdk/spec/prose/protocol/` — wire protocol prose (ports, discovery, HID,
  audio, video, control, OTA)
- `sdk/spec/schemas/` — Device IR and display JSON Schemas
- `sdk/spec/registry.json` — every `org.ozma.*` schema id

Edit contracts in `ozma-sdk`, then bump the submodule here. See
[`sdk/spec/README.md`](../sdk/spec/README.md).
