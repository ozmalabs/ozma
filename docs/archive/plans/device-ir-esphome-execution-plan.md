# Device IR and ESPHome execution plan for Luna workers

Deliver authenticated hardware control, read-only access to deployed ESPHome devices, and a compatibility matrix with evidence for each claim. Expand native Device IR coverage and add remote programming around composable firmware: the SDK defines stable Device IR, HAL, Core, and feature-module contracts plus conformance fixtures; each target build combines Ozma Core, a matching HAL, and selected modules. The first milestone is ready when both node control aliases pass the authorization suite, the inventory is reproducible, and Ozma can discover and observe ESPHome entities on two hardware families.

Device IR describes hardware and bounded peripheral behavior through explicit bindings. The Ozma HAL implements the declared capabilities on a target; Ozma Core composes that HAL with feature modules into a functioning node. ESPHome also configures complete firmware, exposes entities, and provides automation and update services. Use an ESPHome bridge when a device already runs that firmware. Use Device IR when Ozma or another host needs a portable hardware definition.

## Worker assignments and merge order

Each row can be assigned to one Luna worker. Read the current branch and linked contracts before starting so that shipped changes and work in progress inform the task. When two workers need the same interface, its owner lands the contract first and the other worker integrates against it.

| Phase | Assignment | Dependency | Merge output |
| --- | --- | --- | --- |
| 1A | Device IR route authentication | Start immediately | Router policy and tests for both aliases |
| 1B | Action authorization and request deduplication | 1A | Grants, audit events, and retry tests |
| 2 | ESPHome inventory and evidence matrix | Start immediately | Tracked matrix, regeneration command, and validation |
| 3A | ESPHome Native API read bridge | Start immediately | Read-only enrollment, entity state, reconnect, and bench evidence |
| 3B | ESPHome actions and additional entities | 1B and 3A | Authorized actions and entity mappings |
| 4A | Register devices and host-bus coverage | Seed from phase 2 | Definitions, bindings, and per-mode evidence |
| 4B | Industrial protocol adapters | Seed from phase 2 | Modbus RTU and decisions on Modbus TCP and CANopen |
| 4C | Timed I/O and remote signals | Seed from phase 2. Remote actions depend on 1B | Bounded waveform and capture interfaces with measured results |
| 4D | Platform and service coverage | 2 and 3A | Ownership and supported targets for host, firmware, and bridge features |
| 5A | Firmware programming and update contracts | Start design immediately | Target identity, permissions, signed manifests, and lifecycle |
| 5B | Initial flash and recovery | 5A and 1B | Paired build/program interface, pluggable target adapters, and recovery tests |
| 5C | Firmware OTA | 5A and 1B | End-to-end OTA for selected Ozma and ESPHome pilot targets |
| 5D | Device IR artifact distribution | 5A and 1B | Signed artifact staging, activation, and recovery |
| 6 | Release evidence and website | First milestone, then each accepted capability | Published claims backed by the matrix and acceptance evidence |

Run 1A, 2, 3A, and 5A independently. Phase 2 owns the matrix format. Phase 5A owns interfaces shared by programmers and update services. Keep remote actions disabled until their authorization work passes. Use the [Device IR build plan](device-ir-build-plan.md) for existing work and the [SDK contract rules](../../../sdk/spec/README.md) for canonical changes.

## Phase 1. Secure the deployed control routes

### 1A. Route authentication

Trace both Device IR route aliases, `/device-ir/{device}` and `/api/v1/device-ir/{device}`, through the assembled node router. The reviewed router applies bearer middleware when a token is configured. Its tokenless fallback checks locality for the session API only.

Apply the same policy to both Device IR aliases and their control descendants. Require valid credentials for remote requests. Preserve tokenless loopback use by checking the actual connection peer. Missing peer information and untrusted forwarding headers are insufficient to establish locality. Preserve the route shape, declared controls, parameter checks, hardware allowlists, and existing public discovery and health routes.

**Acceptance.** Test both aliases through the assembled router with valid, invalid, and missing credentials, tokenless loopback and remote peers, and spoofed forwarding headers. A denied request reaches no hardware backend. Start in the [node router](../../../ozma-api/src/router.rs), [compatibility router](../../../ozma-node/src/controller_compat.rs), and [control service](../../../ozma-node/src/device_ir_control.rs).

### 1B. Action permission and duplicate requests

Give callers explicit permissions for reading state, invoking a named action on a device, programming, publishing a release, assigning it to a node, and activating it. These are separate authorities: publisher signatures authenticate release bytes and metadata; a publication grant authorizes release into a catalog; an assignment authority selects the node and capabilities; `device_ir.activate` authorizes runtime activation. Do not treat a signing helper as a publication boundary. Power and reset need explicit action grants. Both the caller's grant and the operator's backend allowlist must pass before hardware access.

Scope request IDs for controls that change state to the caller, device, and action. Compare parameters on retries and define retention, concurrent duplicate handling, and the outcome after a restart. Reconcile an uncertain physical action before any automatic retry. Audit the caller, target, action, request ID, and result with secret fields redacted. Define a durable transition-event schema, retention policy, and consumer for publication, assignment, staging, activation, rollback, and uncertain control outcomes before claiming operational audit reconciliation.

**Acceptance.** A reader cannot control a device. An action grant cannot program it or activate an update. Concurrent duplicates actuate once, changed parameters under the same request ID are rejected, and restart and timeout fixtures exercise recovery. The optional versioned [Device IR release catalog](../../device-ir-release-catalog.md) enforces `device_ir.publish` independently of publisher signature, assignment, and activation, and atomically stores each release with a durable audit event. A protected paged audit endpoint and crash-recoverable local JSONL exporter now consume these events; operational alerting/reconciliation and a remote assignment API remain open.

## Phase 2. Maintain the ESPHome compatibility matrix

Use ESPHome 2026.11.2 as the baseline. A prior review reported 926 catalog entries across 833 documentation destinations and 857 built-in source directories, with 153 modules left for manual review. The pinned documentation index and sidebar reconstruct 913 catalog entries across 820 destinations from the recorded source blobs; the earlier figures have no reproducible provenance and are retained as unverified historical counts. No source list for the reported 153-item queue was found. The inventory therefore keeps that queue size as an unverified historical figure and derives its actionable review queue from source directories whose exact fingerprints lack human review. These counts include documentation aliases and internal helpers. [Pinned ESPHome release](https://github.com/esphome/esphome/releases/tag/2026.11.2)

- Build a tracked inventory with the upstream tag, commit, and documentation snapshot date. To reconstruct the docs inventory, enumerate component cards plus component destinations unique to the catalog sidebar. For source, enumerate directories under the release's `esphome/components/` tree. Retain links between each docs item and its implementation directories.
- Record the upstream item, device or entity family, bus, mode, target board or host adapter, owner, disposition, and evidence. Resolve aliases and the manual-review queue from upstream definitions. Assign each item to a direct definition, protocol adapter, ESPHome bridge, platform or host service, internal helper, or unsupported with a specific reason.
- Track schema coverage, transcript tests, independent simulation, and hardware verification as distinct evidence tiers. Record tested options and limitations. Track reviewed external components under their own version.
- Add a regeneration and validation command that reports added, removed, or changed items when ESPHome is upgraded. Flag evidence whose associated source changed.

Run `python3 tools/esphome_inventory.py --validate` for the tracked snapshot,
`python3 tools/esphome_inventory.py --check --tag TAG` to compare source and
documentation against an upstream release, or
`python3 tools/esphome_inventory.py --check-source-checkout PATH` for an offline
source-only comparison against a local ESPHome Git checkout. The offline mode
does not inspect the documentation catalog.

**Acceptance.** Regeneration reports counts and duplicates. Every built-in item has a disposition and source. Public claims have evidence for the exact mode and adapter. Use the [official component index](https://esphome.io/components/) and [pinned component source](https://github.com/esphome/esphome/tree/2026.11.2/esphome/components).

## Phase 3. Bridge deployed ESPHome devices

### 3A. Read-only Native API integration

Choose the bridge's location after checking the controller and Home Assistant integration seams. Use a maintained Native API client. Provide explicit enrollment, per-device credentials, stable device and entity keys, capability discovery, and bounded state subscriptions. Map sensors and binary sensors first. Discover switches, numbers, and buttons with their state or availability where upstream supplies it.

Bound retries and memory. Rediscover entities and resynchronize state on reconnect. Distinguish connected, stale, unavailable, and authentication failure. Keep credentials out of ordinary status and logs.

**Acceptance.** CI covers simulated protocol failures and reconnect. Demonstrate enrollment, discovery, a state change, disconnect, and successful recovery on two ESPHome hardware families. Record board and firmware versions. [ESPHome Native API](https://esphome.io/components/api/)

### 3B. Authorized actions and additional entities

Add switch, number, and button actions through phase 1B. Validate upstream types and bounds and distinguish a sent command from confirmed device state. Map light, fan, climate, cover, and later families after defining their capabilities, states, and fault behavior. Give MQTT-only devices a separate adapter with explicit topic and credential policy.

**Acceptance.** Exercise an allowed action, a denied action, an invalid request, a lost acknowledgement, and a disconnect during a command. Retry behavior follows the reconciliation rules from phase 1B.

## Phase 4. Expand native definitions and adapters

### 4A. Register devices and host bindings

Start with BME280 SPI, representative INA2xx variants, and a GPIO expander. Derive definitions from datasheets with provenance and cover identity, calibration, bounds, and bus errors. Use existing primitives where they fit. Change canonical schemas through the SDK and validate ABI compatibility across supported artifacts.

Review missing daemon mappings for SPI, UART, and other adapters exposed by the runner. Require explicit operator mappings when adding remote bindings. Complete representative GPIO, ADC, PWM, and 1-Wire cases. The current generic 1-Wire path covers temperature for an explicit ROM with kernel CRC verification. Require separate evidence for additional operations. Use CMSIS-SVD, DDSL, DeviceTree, and DBC imports as review inputs and supply executable behavior separately.

**Acceptance.** Record transaction traces, validation and failure tests, and hardware results for each claimed mode. [Device IR build plan](device-ir-build-plan.md) · [Control documentation](../../device-ir-control.md) · [1-Wire acceptance](../../device-ir-onewire-acceptance.md)

### 4B. Industrial protocols

Implement Modbus RTU first. The adapter owns framing, RS-485 turnaround, checksums, shared-bus scheduling, deadlines, exception handling, and read or write policy. Device definitions describe the endpoint and register mapping. Assess Modbus TCP and CANopen independently against real target and client or server requirements.

**Acceptance.** Demonstrate typed reads, authorized writes, protocol exceptions, and recovery with an offline peer on the same bus. Verify that other peers continue to receive service. [ESPHome Modbus Controller](https://esphome.io/components/modbus_controller/)

### 4C. Timed I/O and remote signals

Define hardware-backed waveform output and timestamped edge capture with bounds on durations, repeats, buffer depth, and operating ranges. Start with a documented infrared protocol and pulse counting. Assess RF front ends, steppers, and additional addressable LED chipsets individually. Keep existing WS2812B SPI evidence tied to its validated chipset and backend.

**Acceptance.** Measure timing and jitter under load. Test cancellation, capture overflow, and backend failure, and record the resulting output state. [WS2812B acceptance](../../device-ir-ws2812-acceptance.md) · [ESPHome IR/RF proxy](https://esphome.io/components/ir_rf_proxy/)

### 4D. Platform and service coverage

Map MCU board support, provisioning, deep sleep, BLE, networking, Home Assistant integration, automation, display, media, and vendor libraries to a bridge, firmware backend, or host service. Track which combinations already work through ESPHome. For vendor algorithms, document applicable licensing and which computed outputs the implementation can actually provide.

**Acceptance.** Every advertised feature has a named implementation, supported target, and recorded coverage limit.

## Phase 5. Remote programming and updates

### 5A. Shared contracts and permissions

Define distinct operations for initial flash or recovery, firmware OTA, and Device IR artifact activation. Specify target identity and compatible hardware, artifact type, version, digest and size, publisher key, permissions, job lifetime, and audit events. Verify immutable release metadata against a provisioned trust key. Define when a job can retry and when it must reidentify the target. Use an exclusive physical target lease for programming. Separate publication, assignment, activation, and recovery permissions.

Reuse signing, catalog, and staging machinery where it fits. Give firmware and declarative IR different artifact types and activation handlers.

**Acceptance.** Produce versioned contracts and fixtures for wrong target or artifact type, invalid signature, revoked or incompatible release, expired job, and unauthorized requests. [Node component distribution](node-component-distribution-plan.md) · [Ozma OTA protocol](../../../sdk/spec/prose/protocol/08-ota.md) · [Firmware signing design](../../security.md#ota-firmware-signing)

### 5B. Initial flash and recovery

Implement a target-neutral build-and-program interface whose build and programming adapters are registered as a pair under the same target-family key. ESP32 is the first optional programmer, not the assumed target for the update pipeline. A build combines a versioned Ozma Core, a target-specific Ozma HAL, and selected feature modules. The MIT SDK owns the versioned core/HAL/module manifest, stable interfaces, capability vocabulary, and cross-language conformance fixtures. The executable portable reference Core belongs in a separate Ozma runtime crate, not the SDK submodule: the SDK is intentionally interface-only, and the existing Device IR executor is AGPL-licensed and host-oriented. The `ozma-firmware-core` crate is the executable composition reference. Its bounded manifest loader validates Core/HAL/module payloads, target, ABI, capabilities, and native-lowering provenance; it includes a Device IR module adapter and typed HAL request mapping. MCU HALs and target toolchain integrations are still open. Keep the Core API portable enough for target firmware builds while the host `ozma-node` remains one integration target. Hardware-specific HAL implementations remain separately versioned target inputs. Ozma IR is the canonical portable feature module. A target builder may interpret it through the reference runtime or lower it to native code; native output must bind its source IR digest, compiler identity/version, target model, runtime ABI, and requested capabilities, and pass the shared conformance vectors. Hand-authored native modules, if enabled, are a distinct trusted artifact type and cannot bypass IR validation or capability policy. Keep this module ABI distinct from the controller/node `ozma-component` plugin ABI. Each target adapter declares supported artifact types and owns its toolchain or device protocol; build inputs are structured data, never shell commands from a manifest. Future USB DFU, UF2, and SWD/JTAG adapters must be added and qualified individually. The signed v1 update contract remains unchanged. Acquire an adapter-scoped target lease, identify the physical target, verify signed target/hardware/artifact metadata before destructive operations, report write verification, and document recovery for each supported device.

**Acceptance.** Prove adapter selection using at least two registered target families. Build one target image by combining the Ozma reference Core, a matching target HAL, and multiple feature modules; show that Device IR behavior is executable through the HAL and Core, either interpreted or through a conformance-tested native lowering against SDK-owned shared vectors. Reject mismatched targets, ABI, or capabilities before programming. Demonstrate initial flash, wrong-target and unsupported-artifact rejection before destructive calls, exclusive access against a concurrent console, interrupted transfer, and recovery to a known-good image on assigned hardware. [Ozma serial service](../../phase4-serial-report.md) · [Espressif remote serial](https://docs.espressif.com/projects/esptool/en/latest/esp32/esptool/remote-serial-ports.html) · [OpenOCD adapters](https://openocd.org/doc/html/Debug-Adapter-Configuration.html)

### 5C. Firmware OTA

Compare the implementation with Ozma's documented signing and rollback flow. Select one Ozma node pilot and one ESPHome pilot with a supported OTA mechanism. Implement or integrate authenticated push or pull, signed target-bound release metadata, staged rollout, progress reporting, and boot confirmation. Record bootloader rollback capability and test a separate recovery path where rollback is unavailable.

**Acceptance.** Verify target enforcement, signature rejection, interrupted transfer, failed health checks, and the actual rollback or recovery outcome. Record the firmware version after recovery. [ESPHome OTA platforms](https://esphome.io/components/ota/) · [Ozma OTA protocol](../../../sdk/spec/prose/protocol/08-ota.md)

### 5D. Device IR artifact distribution

Extend local validation with publisher authentication, signed target and capability metadata, assignment, staging, and recovery. Verify schema, runtime ABI, size, digest, and effective hardware bindings. Require authorization for expanded hardware access. Activate at a safe lifecycle boundary, check health before committing, and retain the last working revision.

**Acceptance.** Test signature and ABI failures, changes to resource bindings, permission expansion, interrupted staging, and failed activation. Verify recovery across restart and that both versions obey the runtime's hardware allowlists. [Device IR artifact loader](../../../ozma-device-ir/src/artifact.rs) · [Distribution foundation](node-component-distribution-plan.md)

## Phase 6. Release evidence and worker handoff

Each worker hands back the changed paths, dependency commits or SDK tags, exact test commands and results, and the next unresolved gate. For bench runs, include target model, firmware, host adapter, and trace or fixture reference. If hardware is unavailable, record the fixture or simulation results and leave the hardware gate open.

The release owner checks the matrix against that evidence and updates the [public IR guide](https://ozma.dev/sdk/ir/). Show native device definitions, bridges, and program or update adapters with their individual support status. Verify the live page after publication through the existing website workflow.
