# C5b portable feature and HAL conformance

**Follow-up:** The SDK `v0.1.0-dev.12` pin includes the firmware composition and
HAL request contracts. The [BeagleBone Black Rev C ADC preflight](../ozma-firmware-core/examples/beaglebone-black-adc/README.md)
cross-builds the existing reference Core and Device IR feature for a named
ARMv7 target. Native and Cortex-A8 QEMU userspace fixtures match the reference
output, and the manifest validates against the released SDK. Named-board
execution, real ADC timing, programming, and recovery remain unverified.

**PARTIAL.** The committed Device IR host runtime executes one read-only feature
through a reference transcript and through the production Linux IIO binding
backed by synthetic sysfs. A portable firmware Core build and named-board
execution remain blocked.

## Host profile and build inputs

- Feature: [`adc-input.device.json`](../examples/device/adc-input.device.json),
  Device IR v1. The profile initializes without I/O and emits one unscaled
  integer `raw` output per sample. Each sample asks the binding for four raw ADC
  readings; Linux IIO returns their integer average. The fixture supplies a
  constant `1234`. The IR declares zero delay, at most eight steps, and a binding
  limit of ten samples per second; the Linux adapter checks the request count
  against that limit. This test measures no wall-clock sampling rate.
- Package: the workspace `ozma-device-ir` compiler emits artifact format 1,
  Device IR runtime ABI 7, and a BLAKE3 spec digest. The node file loader checks
  compatibility before making the artifact available to its runner. The fixture
  is unsigned and uses the explicit default development trust policy. This
  package has no board identity or firmware image compatibility claim.
- Bindings: the reference `DeviceIo` transcript expects `AdcRead { samples: 4 }`
  on logical binding `adc`. The node's `DeviceRunner` uses `BusStateIo` and maps
  `adc` to an independently allowlisted `iio:device7:voltage2` under a temporary
  test directory. The portable description and expected output are identical.
- Build: workspace `Cargo.lock`, default crate features, SDK pin `581fa160`,
  `x86_64-unknown-linux-gnu`, Rust/Cargo 1.100.1, `protoc` 36.1. Use the normal
  Linux node build dependencies. These are host inputs; MCU resource limits
  (flash, RAM, ADC range, timing) are unmeasured.

## Evidence

Run from the repository root with the pinned `sdk` submodule checked out,
`protoc` available, and dependencies cached for offline use:

```sh
CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked --offline -p ozma-device-ir --test adc_input --test artifact
CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked --offline -p ozma-node --lib adc_
```

| Gate | Result | Evidence |
|---|---|---|
| Reference and Linux binding produce the same output | PASS (host fixtures) | Both compile the same feature description and emit only `raw = 1234`; the Linux test loads the compiled package from disk and remaps the logical ADC binding. |
| Incompatible package | PASS (host fixture) | A future Device IR ABI produces `ArtifactError::RuntimeAbi`; the node file loader also rejects it before constructing a runner. |
| Missing capability on selected binding vs. denied use | PASS (host fixture) | An allowlisted channel without a readable raw/input attribute yields `bus.unavailable`; a present raw channel excluded from the allowlist yields `bus.not-allowed`. Both fail at `program.sample[0]` without emitting data. The bus layer exposes typed errors; the existing Device IR executor carries their distinct messages. This is binding availability evidence, not firmware capability negotiation. |
| Committed portable firmware composition contract and target HAL | BLOCKED | The base and pinned SDK provide Device IR/`DeviceIo`, but no committed firmware composition manifest or compatible target HAL. The `feat/tier0-module-manifest` worktree (`fc8d6a677`) covers Linux kernel-module inventory. Existing ESP32 screen and pinned TinyNode firmware solve other tasks and provide no ADC conformance binding for this profile. |
| Named board, programming, and recovery | BLOCKED | No authorized board, reviewed ADC mapping, or compatible build was available for this proof. No physical I/O, programming, timing measurements, or recovery exercise were performed. |

For the board gate, select an exact board and revision with a reviewed ADC
mapping, pin the firmware Core/HAL/toolchain and package compatibility inputs,
and replay the same feature and observable output through that board's binding.
Capture board limits and reference-vs-board results. Record programming and
recovery evidence separately through the device firmware workstream.
