# Stage 5 Device IR and execution-placement audit

## Scope and result

This audit checked the generic Device IR specification/build plan and the
repository's Keychron Q3 Max catalogue profile. The existing IR provides
declarative bus bindings, capability declarations, provenance, bounded
validation, compiled artifacts, and operator-configured resource mappings. It
does not, by itself, establish facts about a particular keyboard or prove that
an artifact runs on its firmware.

The Q3 Max entry in
[`ozma-node/src/keyboard_firmware.rs`](../ozma-node/src/keyboard_firmware.rs)
is a `KeyboardFirmwareProfile`, not a validated Device IR hardware fixture. In
particular, its matrix dimensions, layer/macro limits, RGB count, polling rate,
HID packet size, live-layer-event support, and `QmkVia` firmware label have no
supporting hardware evidence located in this repository. They must be treated
as unverified profile data, not verified device capabilities. The product name
calls the Q3 Max tri-mode, but that does not prove simultaneous/concurrent
transport behavior or recovery behavior.

## Evidence-backed implementation observations

- The generic schema and validation/resource ceilings are documented in
  [`device-ir-build-plan.md`](device-ir-build-plan.md) and implemented by
  `ozma-device-ir`.
- Runtime bus access is through explicit mappings and allowlists; the control
  surface documents this in [`device-ir-control.md`](device-ir-control.md).
- The Q3 Max facts above are values in the catalogue source itself; this is
  evidence only for what the software currently declares, not for the physical
  product.

## Unknowns / not claimed

No primary Q3 Max datasheet, schematics, firmware source/configuration, USB
descriptor capture, or measured-device transcript was found in the repository
for this audit. MCU identity, bus/peripheral wiring, radio chipset and behavior,
power limits, actual firmware/runtime compatibility, simultaneous radio/USB
links, and reset/recovery procedure therefore remain unknown. No QMK runtime,
concurrent transport, or recovery capability is claimed. Physical validation
was not performed.

## Stage 5 disposition

The generic artifact lifecycle and resource-check foundations are present, but
the Stage 5 acceptance requirement for a validated Q3 Max hardware description
fixture with cited evidence is not met by the repository state audited here.
Adding device-specific hardware claims without primary evidence would be unsafe;
the next step is to add a provenance-backed fixture only after source evidence
is available. No implementation or catalogue values were changed by this audit.
