# Ozma Documentation

Start with [a local controller, desktop session or VM demo](getting-started.md).
For playback use [Media](media-intent.md) and the [desktop guide](../ozma-media-desktop/README.md).
The [project plan](project-plan.md) orders work; [execution notes](plan-execution-status.md)
and [historical test reports](archive/test-migration/README.md) describe particular inputs.
Use the [SDK pinned by this checkout](../sdk/spec/README.md) for runtime contracts.

## Contents

- [Ozma project plan](project-plan.md) — active roadmap, dependencies, acceptance gates, and SDK adoption
- [Matrix lessons for Ozma](matrix-lessons/README.md) — dependency graph, local experiments and qualification limits
- [TV and smart display implementation plan](appliance-endpoints-plan.md) — shared applications, room interaction, microphone, inference and playback qualification
- [Alpha integration checklist](alpha-integration-review.md) — Setup, SDK pinning, media performance, provider expansion and CI
- [Plan archive](archive/plans/README.md) — earlier implementation plans and their corresponding work packages
- [Architecture](architecture.md) — fabric domains, Ozma Core and HAL, Device IR, and implementation gaps
- [SDK migration ledger](sdk-reference-migration-ledger.md) — source clauses, compatibility decisions, and past qualification
- [Network IR proposal](network-ir.md) — portable topology, protocol profiles, flow policy, and network-device adapters
- [NetworkDeviceSpec and provider landscape](network-device-spec.md) — standards, provider surfaces, versioned capabilities, deviations, and acceptance fixtures
- [Network support matrix](network-build-support-matrix.md) — provider scope, verification, and gaps
- [Device Specification / Physical Device Database](routing/device-database.md) — draft catalog model for peripherals, compound hardware, and infrastructure
- [Protocols](protocols.md) — wire protocol specifications, packet formats, port assignments
- [Security](security.md) — device identity, WireGuard mesh, enrollment, OTA signing, threat model
- [Getting Started](getting-started.md) — controller-only setup, VM demonstration and safe exit
- [Aperture policy](aperture-policy.md) — capability and security negotiation model, grants, consent, and revocation
- [GUI configuration alpha guide](gui-configuration-alpha.md) — current Windows tray and setup journey, build instructions, and supported limits
- [Device IR and ESPHome execution status](device-ir-esphome-execution-status.md) — acceptance evidence, unresolved requirements, and hardware gates
- [Device IR timed I/O acceptance](device-ir-timed-io-acceptance.md) — NEC waveform and bounded pulse-capture software evidence
- [Device IR MCP23017 acceptance](device-ir-mcp23017-acceptance.md) — GPIO expander transcript tests and datasheet limits
- [ESP32 ROM programmer acceptance](phase5b-espressif-rom-acceptance.md) — bounded ROM protocol backend, fake transport evidence, and flash/recovery gates
- [Modbus RTU assessment](phase4-modbus-protocol-assessment.md) — serial transport, authenticated route, startup configuration, and peer/hardware gates
- [Device IR WS2812B acceptance](device-ir-ws2812-acceptance.md) — datasheet-derived addressable RGB profile and transcript evidence
- [Rust multi-seat foundation](multiseat-rust.md) — planning crate (`ozma-multiseat`), current scope, and remaining node/OS integration
- [Remote scene integration](remote-scene-integration.md) — native presentation, media resources, adaptive rendering, and compatibility
- [Display device adapters](display-device-adapters.md) — browser, SBC/e-ink, MCU, Stream Deck, MIDI/OSC, RGB, and native adapter guidance
- [Display widget and theme library research](display-widget-library-research.md) — vendorable widget/chart libraries, theme sources, licensing, and safe theme-pack design
- [Parity matrix](parity-matrix.md) — Python → Rust parity gates, current evidence, and gaps
- [Plan execution status](plan-execution-status.md) — what is merged and tested so far
- [Phase 4 cutover audit](phase4-cutover-audit.md) — Python→Rust qualification, deletion criteria, and rollback evidence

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
