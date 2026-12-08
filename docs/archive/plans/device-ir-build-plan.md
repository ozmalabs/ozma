# Ozma Device IR: Build Plan

## Goal

Let an engineer or LLM use a device datasheet to create a new, reviewable Ozma
device definition that the Ozma toolchain can validate, compile, package, and
run without handwritten per-device Rust or C++. The language covers devices
attached through supported buses and peripherals, including I²C, SPI, CAN,
UART, GPIO, ADC, and PWM. Sensors, LEDs, actuators, and other device classes
are capabilities layered over that common execution model.

ESPHome is a workflow reference, not the implementation target. ESPHome
validates YAML and generates configuration code for pre-existing components;
an Ozma device definition must be able to describe a previously unsupported
device's behavior.

## Ozma execution layers

- **Device IR describes hardware and bounded peripheral behavior:** identities,
  explicit bindings, operations, resource limits, and exported capabilities.
- **Ozma HAL makes declared capabilities executable:** target-specific bus and
  peripheral backends enforce physical mappings, permissions, and safety limits.
- **Ozma Core composes the HAL and feature modules into a functioning node:**
  it owns module lifecycle, capability composition, policy, and system services.

Portable Device IR is the canonical feature description. The MIT SDK owns the
versioned Core/HAL/module contracts and language-neutral conformance fixtures;
the executable reference Core belongs in a separate Ozma runtime crate because
the SDK is intentionally interface-only. The `ozma-firmware-core` crate is the
initial host composition prototype; it is not yet an MCU runtime and does not
yet interpret Device IR modules. A target compiler may lower Device IR
to native module code only when the result records its source IR digest, compiler
and target identity, runtime ABI, and requested capabilities and passes the
same SDK conformance fixtures as the reference execution path. The
controller/node `ozma-component` plugin ABI is a separate mechanism and is not
the MCU firmware module ABI.

## Design constraints

- Datasheet-derived definitions must be declarative, typed, deterministic, and
  bounded. No arbitrary native code escape hatch in the compilable profile.
- Model bus operations, device state and sequencing, decoding, validation,
  calibration/conversion, and exported capabilities in one versioned format.
- Keep bus-specific transaction primitives explicit. Do not pretend CAN frames,
  I²C register reads, SPI chip-select transactions, and GPIO edges are the same
  operation.
- Make safety limits part of validation and execution: operation sizes, rates,
  retries, deadlines, resource budgets, and permitted bus actions.
- Preserve source provenance and uncertainty down to fields and expressions so
  datasheet evidence and inferred behavior are reviewable.
- Carry separately cited physical, electrical, thermal, and power reference
  data so device definitions can inform placement and system planning as well as
  runtime behavior.
- Support partial imports from register-map or hardware-description formats;
  imported data may remain incomplete until behavior is specified.
- Compile definitions into artifacts usable by the normal Ozma distribution
  binary. Generated artifacts must declare runtime/IR ABI compatibility.

## Checkpoints

### 0. Repository and runtime inventory — complete

Map the current build and distribution path, bus APIs, device providers,
capability surfaces, safety controls, and existing IR conventions. Select the
first unsupported datasheet device and a deterministic test harness.

**Exit:** architecture decision record identifies compiler/runtime boundary,
artifact format, supported initial operations, candidate device, and known
limits. Existing in-progress work in the checkout is preserved and excluded
from scoped commits.

**Inventory result:** implement a new workspace crate, tentatively
`ozma-device-ir`, following the separation and schema/testing pattern of
`ozma-display-ir`. Do not use `ozma-component`: that is the Controller-side
plugin system, not a hardware device runtime. Ozma already has bounded,
allowlisted backend seams for I²C, SPI, CAN, GPIO, IIO/ADC, PWM, 1-Wire, and
serial. The IR executor should target explicit bus traits and never open
arbitrary host devices itself. The current distribution is a statically linked
Rust node binary; start with build-time compiled/embedded IR artifacts and a
runtime registry. A separately loadable artifact format can follow once trust,
signing, and ABI policy are defined.

The first proof target is the Silicon Labs Si7021, which is absent from the
repository and has a public datasheet. It provides a compact command-driven
I²C protocol with conversion waits, CRC, bit masking, and derived temperature
and humidity outputs. Use a deterministic fake-bus transcript simulator as
the authoritative oracle; `i2c-stub` cannot model dynamic command responses.
Live `i2c-stub`/`vcan` smoke tests may supplement transcript checks. CAN
message layouts and timed LED waveforms remain explicit requirements for later
bus families.

### 1. IR v1 model and structural validation — complete

Define a versioned canonical representation, machine-readable schema,
expression AST, provenance model, and structural/resource validation rules.
Include generic device metadata and bus-specific operation vocabularies, then
capability declarations for sensors, digital/analog I/O, LED outputs, and
actuators. Also carry non-executable planning references for package and pin
layout, dimensions, supply/interface limits, temperature grades, thermal
resistance, and power profiles.

**Exit:** examples validate; invalid/unbounded programs are rejected with
path-addressed diagnostics. Static expression type checking, dataflow analysis,
and unsupported-construct diagnostics remain a required part of checkpoint 2
before any spec is executable.

**Delivered:** `ozma-device-ir` v1 model and `schemas/device/ir-v1.schema.json`
cover I²C, SPI, CAN, UART, GPIO, ADC, PWM, and 1-Wire bindings; transaction,
read, delay, expression, assertion, output, and bounded-repeat operations;
capability declarations; and provenance. The validator rejects invalid bus
references and operation/bus combinations, invalid protocol values, missing
output evidence, excessive expanded steps/delay, and over-deep expressions.

**Absolute ceilings:** validation now uses implementation ceilings
(`ozma-device-ir/src/model.rs`) rather than trusting an artifact's self-declared
`limits`. Any declared limit above a ceiling is rejected, and expansion is
checked against the tighter of the declared limit and the ceiling. Per-bus
transfer caps come from the node backends.

| Ceiling | Value | Node source |
|---|---|---|
| Expanded steps (all programs) | 4096 | static validation budget |
| Worst-case total delay | 60_000 ms | static validation budget |
| I²C transfer | 32 bytes | `buses::MAX_BLOCK_BYTES` |
| SPI transfer | 65_536 bytes hard (4 KiB node default) | `buses::MAX_TRANSFER_BYTES` |
| UART transfer | 65_536 bytes | `serial::{MAX_READ_BYTES, MAX_WRITE_BYTES}` |
| CAN-FD payload | 64 bytes (classic CAN 8) | `buses::can::{MAX_FD_DATA_BYTES, MAX_CLASSIC_DATA_BYTES}` |
| Variables | 128 | `ProgramLimits` default |
| Expression depth | 32 | `ValidationLimits` default |
| Repeat count | 1024 | `ProgramLimits` default |
| Outputs | 64 | static validation budget |

The SPI hard ceiling is 64 KiB because the node accepts transfer sizes up to
`--bus-max-transfer-bytes` 65_536; the default remains 4 KiB, so operators must
raise it for large waveform profiles such as the 12_513-byte WS2812 artifact.

### 2. Bounded execution engine — core, I²C/SPI, and sensor lifecycle delivered

Implement a runtime that interprets or lowers the validated IR against Ozma bus
traits. Start with the operations needed by the selected proof device, while
keeping other bus operation families explicit in the model. Add deterministic
virtual bus implementations and trace capture/replay. Complete static dataflow
and expression type checking, and wire the runtime to Ozma's allowlisted bus
traits before calling this checkpoint complete.

**Exit:** execution is bounded and capability-scoped; virtual traces prove exact
transaction order, bytes, deadlines, and failure behavior.

**Core delivered:** the `DeviceIo` boundary, stateful device instance,
sequential interpreter, bounded repeat execution, arithmetic/byte decoding/CRC
expressions, output emission, and transcript-based tests are in
`ozma-device-ir`. Calibration values can persist from initialization to
sampling. Static type and dataflow checks reject undefined variables,
incompatible expression operations, and output type mismatches before
execution. The node adapter in `ozma-node/src/buses/device_ir.rs` maps logical
I²C and SPI bindings to operator-configured bus numbers/device paths and
delegates every operation to `BusState`, preserving its allowlists.
`DeviceRunner` owns a persistent `DeviceInstance` and exposes
initialize/sample/control/value APIs. Fake-backend tests cover exact I²C
combined transactions, SPI full-duplex clock bytes, allowlist rejection, and
initialization requirements. `DeviceIrSensor` adapts numeric and boolean IR
outputs to Ozma's existing sensor API, including units, ranges, history, and
metrics. Its generic sensor binding supports allowlisted I²C artifacts, a
single explicitly selected 1-Wire temperature ROM, IIO/ADC channels, and one
explicit UART service mapping. 1-Wire identities use ROM-based sensor IDs and
omit the I²C address field. UART maps a logical artifact bus ID to the already
operator-configured `--serial-device` service; it accepts no physical path,
uses that service's configured line settings, and checks the artifact's baud,
data bits, parity, and stop bits exactly before sampling. Device IR receive
length and timeout remain bounded by the IR operation and serial service. See
[`device-ir-uart-acceptance.md`](../../device-ir-uart-acceptance.md). The node can select the embedded Si7021 with
`--expansion-sensor-type si7021 --expansion-sensor-i2c-bus N`; it requires an
exact `--i2c-allow N:0x40` entry, then initializes and samples the IR through
the normal sensor sampler. A fake-I²C provider test covers the full identity,
CRC, conversion, and published-output path. The node bus adapter now supports
bounded classic-CAN frame send and filtered receive through the existing
operator allowlist; it enforces send permission, classic 8-byte frames, and
bounded receive deadlines. The same adapter now maps GPIO input/output, IIO
ADC reads, and PWM set operations through Ozma's existing allowlisted APIs.
ADC sampling is rate-bounded and averages the requested raw samples; PWM is
bounded by the definition's frequency and duty range. UART read/write uses
an explicitly mapped, operator-owned `SerialService`, verifies its line
settings, and enforces byte and receive-time limits. A persistent
library-facing `DeviceIrRuntime` supports initialize/sample/named-control
phases and typed output validation, including control-only artifacts with no
sensor outputs. The 1-Wire adapter supports a read-only temperature operation
over Ozma's bounded sysfs service; it requires a validated ROM ID and kernel
CRC success, and returns milli-Celsius. Other 1-Wire protocols remain
unsupported. The node mounts named controls from an external
control-only artifact through a guarded controller API. It initializes one
persistent runtime at startup, requires explicit logical I²C/SPI mappings and
exact bus allowlists, caps control request bodies at 16 KiB, and skips a second runtime
when the same external artifact is selected as a sensor. The standalone runner
supports the broader set of configured bus adapters. Commit `75e58e0`.

**Checkpoint commits:** `3c7a497` connects the persistent IR runner to node
sampling and publication for the embedded Si7021; `ec5ea24` connects bounded
classic-CAN send and receive; `c5500a9` adds GPIO, ADC, and PWM operations;
`1123546` adds UART through operator-configured serial services; `98740b9`
exposes the persistent generic runtime API; `723dcff` adds a bounded 1-Wire
temperature read.

`pmsa003.device.json` demonstrates a UART sensor defined entirely in Device
IR: bounded frame resynchronization, additive checksum assertion, and
big-endian field extraction all run through the generic operator-bound serial
service. It remains an external artifact selected with the generic UART map;
it does not add model-specific node code or a live hardware claim. See
[`device-ir-pmsa003-acceptance.md`](../../device-ir-pmsa003-acceptance.md).

`uart_read_frame` adds generic fixed-prefix UART resynchronization with a
bounded scan, exact frame capture, deadline, and overlap-safe prefix matching
(runtime ABI 7). Its scan plus frame length count against transfer resources
and must fit the configured serial read cap. Device-specific checksum and
field checks remain expressions/assertions in the artifact. This operation is
motivated by the unsolicited active UART stream in the PMSA003 protocol; it
does not itself implement or validate a PMSA003 artifact.

### 3. Compiler and distribution integration — embedded artifacts, standalone runner, and node control routes delivered

Compile Device IR into a versioned feature-module artifact (or generated
static registration data if that is the safer initial target), then compose
it with a target HAL and Ozma Core. Verify hashes, ABI, target identity, and
capabilities through the standard Ozma distribution path. Keep arbitrary code
outside the trusted device-definition format.

**Exit:** a packaged artifact runs through the same runtime path as built-in
providers and rejects malformed, incompatible, or overprivileged artifacts.

**Core delivered:** a deterministic versioned JSON package carries the
validated device spec, device ID, runtime ABI, and BLAKE3 payload digest.
Decoding revalidates the spec and rejects ABI/version mismatches and tampering.
`ozma-node/build.rs` compiles the Si7021 definition into that artifact,
`device_registry` embeds it in the binary, and startup verifies the catalog.
This remains a validated packaged IR interpreted by the shared engine, not
native code or lowered bytecode. `ozma-device-compile` now provides a standalone
spec-to-artifact path (`cargo run -p ozma-device-ir --bin
ozma-device-compile -- <spec.json|-> [-o <artifact.json|->]`), with deterministic
output and CLI tests. The node accepts a bounded external artifact through
`--device-ir-artifact PATH` / `OZMA_DEVICE_IR_ARTIFACT`, and embedded artifacts
through exact `--device-ir-device-id ID`. Both selectors resolve to the same
generic sensor lifecycle and output publication; no new-path model-name
dispatch is used. The deprecated `--expansion-sensor-type` aliases translate
to those catalog artifacts, retaining the default SHT31 selection when an I²C
bus/map is supplied and preserving legacy model address/shunt options. Generic
I²C bindings use `--device-ir-i2c-map ID:BUS[:ADDRESS]` or the legacy
`--expansion-sensor-i2c-bus`; optional address overrides must still pass the
exact I²C allowlist. Generic UART, IIO and 1-Wire bindings are available to
selected embedded or external artifacts through their explicit map flags. A selected I²C sensor may name one artifact-declared startup control with `--device-ir-startup-control NAME` and supply its typed inputs as
a JSON object with `--device-ir-startup-params JSON` (integer, boolean, or
byte-array values). The node validates the control name, parameter names,
types, required values, and declared bounds before building the sensor; the
control runs after IR initialization and before its first sample. The generic
sensor adapter still enforces the exact I²C allowlist. A
1-Wire temperature artifact instead uses `--onewire --device-ir-onewire-rom-id
XX-XXXXXXXXXXXX`; it must declare a single 1-Wire
binding and use exactly that ROM in its temperature reads. The existing
bounded reader addresses the configured ROM directly and rejects missing or
bad-CRC readings. Control-only
artifacts can also be loaded with `--device-ir-artifact` and explicit
`--device-ir-i2c-map ID:BUS` bindings, then invoked through guarded
`POST /device-ir/{device}/control/{control}` routes. JSON parameters are typed
and checked by the same IR runtime; `ozma-device-run` also accepts
`--control-params JSON`. The node control service accepts explicit I²C, SPI,
UART, and IIO mappings. UART uses `--device-ir-uart-map ID` to bind the artifact's
sole UART logical ID to the already configured serial service; baud, data
bits, parity, and stop bits must match before initialization. The runtime
shares the service with the serial API and retains IR transfer and timeout
bounds. ADC bindings use repeatable `--device-ir-iio-map ID:DEVICE:CHANNEL`
entries and exact `--iio-allow` pairs; they are validated before sysfs access,
and raw values retain raw units. SPI mappings are exact artifact logical IDs to allowlisted
`/dev/spidevX.Y` paths. See [`device-ir-spi-control-acceptance.md`](../../device-ir-spi-control-acceptance.md),
[`device-ir-uart-control-acceptance.md`](../../device-ir-uart-control-acceptance.md),
[`device-ir-iio-control-acceptance.md`](../../device-ir-iio-control-acceptance.md), and
[`device-ir-control.md`](../../device-ir-control.md).
The datasheet-accepted BME280 definition is also compiled into the embedded
catalog and can be selected by exact ID with `--device-ir-device-id bme280`; the deprecated
`--bme280-i2c-address` alias flag accepts only `0x76` or `0x77` and still
requires the matching exact node I²C allowlist entry. INA226 is likewise
compiled into the catalog and selected through the generic provider, with
typed startup calibration from `--device-ir-startup-control configure` and
`--device-ir-startup-params JSON`; the deprecated alias options remain
accepted and translate to those declared control parameters and a validated
address in the device's `0x40`–`0x4f` range.

**Artifact signing delivered:** format 2 external artifacts carry an optional
ML-DSA-65 signature envelope outside `spec` (profile suite, signer key id,
signature, optional signing time). The signed payload is domain-separated and
binds the profile suite byte, `artifact_version`, `runtime_abi`, `device_id`,
the mandatory `spec_digest` and the signer key id in a length-prefixed binary
encoding. Version 1 Ed25519 artifacts are rejected with a typed error.
`ozma-device-sign` signs an existing artifact atomically from a seed or `0600`
key file, and the loader verifies digest first, then key pinning and signature.
External and assigned artifacts fail closed by default; unsigned loading is
development-only and requires the explicit `--device-ir-allow-unsigned` /
`OZMA_DEVICE_IR_ALLOW_UNSIGNED` override. Trusted keys and revocations come
from repeatable flags or `OZMA_DEVICE_IR_*`; `ozma-device-run` keeps its
explicit `--device-ir-require-signature` opt-in. The embedded build-time catalog
remains trusted behind its own manifest signature. See
[`docs/device-ir-artifact-signing.md`](../../device-ir-artifact-signing.md).

**Checkpoint commits:** `112d97d` added the deterministic standalone compiler;
`6e21da2` added the persistent node runner and I²C/SPI adapters; `10d6a76`
added external artifact loading through the generic sensor provider; `d08215a`
migrated SHT31 into the embedded catalog; `1123546` added UART operations;
`98740b9` added the generic persistent runtime API. All are pushed to
`origin/main`.

### 3a. Declarative addressable RGB transport — implementation in progress

The WS2812B-Mini-V6 output is expressed by the embedded
[`ws2812.device.json`](../../../examples/device/ws2812.device.json) artifact. Two
bounded generic IR primitives support this definition: grouped byte-to-symbol
encoding with an explicit channel permutation, bit order, codewords and suffix;
and a dynamic SPI write step. The compiler validator checks exact channel
permutations, complete groups, input/output bounds and suffix-inclusive
transfer sizes; the runtime repeats the structural guards. `ozma-node` embeds
the artifact and routes RGB frame bytes through `DeviceRunner` and the exact
operator `--spi-allow` path. `rgb.rs` keeps only frame/effect generation.
The serialized IR operations incremented the device runtime ABI to 3. The
generic sampling-interval field added for SCD40 incremented it to 4; the
bounded restoring GPIO pulse operation increments it to 5. The node build
recompiles all embedded definitions for the active ABI.

The artifact follows Worldsemi WS2812B-Mini-V6 timing at 6.4 MHz: 0xC0 encodes
zero, 0xF0 encodes one, and 225 zero bytes provide a 281.25 µs reset. This
corrects the previous hand-written frame encoder, whose symbols and 20-byte
reset did not meet the cited timing table. `--rgb-spi-speed` remains accepted
for configuration compatibility and rejects values other than 6,400,000 Hz.
This profile does not claim SK6812 support. Acceptance evidence is recorded in
[`device-ir-ws2812-acceptance.md`](../../device-ir-ws2812-acceptance.md); physical LED
hardware validation remains outstanding.

### 4. Datasheet-to-IR acceptance proof — complete

Choose an unsupported device with a complete public datasheet. Have an LLM
produce an IR definition from only the datasheet and the IR specification.
Validate and compile it without device-specific source code. Execute it against
a virtual device or captured trace, including identity, nominal data, boundary
values, and fault cases. Record the prompt inputs, generated IR, compiler
diagnostics, expected/observed traces, and human review findings.

**Exit:** the generated IR compiles into the distribution artifact and passes
the device protocol acceptance vectors without handwritten per-device logic.
If the test fails because the IR cannot express behavior, extend the language;
do not patch a device-specific runtime branch.

**Delivered:** [`docs/device-ir-si7021-acceptance.md`](../../device-ir-si7021-acceptance.md)
records the schema/datasheet inputs, generation prompt, output definition, and
transcript results. The definition contains cited operational behavior plus
planning data: package and pins, supply and I²C limits, grade-specific operating
temperatures, thermal resistance, and current profiles. It compiles, is
embedded by the node build, and its decoded artifact passes identity, CRC,
conversion, and fault transcript checks.

The separate ignored test `ozma-device-ir/tests/renode_si7021.rs` runs the same
IR against Renode's upstream `Sensors.SI70xx` / `Model.SI7021` definition. It
sets the simulator's temperature and humidity, obtains raw readings from that
model, and then executes the Ozma program against them. Renode's current model
omits wire CRC bytes, which the test bridge adds from the datasheet; transcript
tests continue to own CRC fault and exact-sequence coverage. The test passed
with Renode 1.17.1 using
`OZMA_RENODE_BIN=/path/to/renode cargo test -p ozma-device-ir --test renode_si7021 -- --ignored`.
Commit `c1f2d69` adds the independent simulator check.

**BME280 proof:** [`docs/device-ir-bme280-acceptance.md`](../../device-ir-bme280-acceptance.md)
records a datasheet-derived BME280 definition with cited package, pin, electrical,
thermal, and power references. The production compiler produces a loadable
artifact; deterministic calibration and ADC vectors exercise the Bosch fixed-
point temperature, pressure, and humidity equations, identity rejection, and
the zero-pressure-calibration safety boundary. An ignored test also executes
the artifact against Renode's established `I2C.BME280` model. In Renode 1.17.1
the model's calibration coefficients are zero, so that independent check proves
register protocol alignment and safe rejection; it does not establish the
compensated nominal values, which remain covered by the datasheet-derived
vectors. Commit `afc8c36`.

### 5. Existing-driver migration and format ingestion — representative migrations and partial importers delivered

#### Firmware provenance and reimplementation planning

Device IR may optionally record known firmware builds, flash methods, and
build-to-build transitions. This ledger is non-executable: it describes
currently known access requirements, identity assurance, recovery, publisher,
signing provenance, and update routes without making any method mandatory.
A device remains a valid Device IR target when no flashing method is known;
multiple OTA routes and version-specific transitions are represented
independently. Firmware releases signed by Ozma bind the selected method ID,
and the manifest digest binds the core, target HAL, and Device IR module
digests transitively.

The purpose is deterministic reimplementation: observe existing behavior,
author enough behavior in Device IR (or reviewed native HAL modules for
constructs not expressible in IR), then build a replacement that does not
depend on OEM software at runtime. OEM firmware can be evidence or a temporary
upgrade path, never an implicit runtime requirement. Captures remain explicitly
partial until reviewed; MMIO/SoC register semantics are a future Device IR bus
or HAL capability, not guessed from raw traces.

SHT31 and the opt-in INA219 current sensor now use shared IR execution, while BME280 is available as a compiled
external artifact. PCA9685 demonstrates parameterized LED control; IIO ADC and
classic-CAN examples cover additional peripherals. Importers for DDSL,
CMSIS-SVD, DeviceTree, and CAN DBC produce provenance-aware partial reports
where source formats do not define executable behavior.

**Exit:** migrated providers use shared execution primitives; imported partial
definitions remain explicitly partial until completed and validated. This
checkpoint is delivered with the limitations below.

**Importer delivered:** `ozma-device-import-svd` produces a separate
`ozma-device-partial-import` document for CMSIS-SVD with
`completeness.executable=false`, imported device/peripheral/register/field
metadata, required-for-execution checklists, and semantic-loss reports. It does
not create an executable `DeviceSpec`; transaction behavior and calibration
must still come from protocol documentation. Commit `079acff`.

**CAN DBC ingestion:** `ozma-device-import-dbc` maps frames, signals, scaling,
comments, and value tables into a bounded partial protocol report. It always
marks `completeness.executable=false`; it does not choose a physical interface,
transmit schedule, identity policy, or safety behavior. The importer has parser,
round-trip, loss-report, size-bound, and CLI tests. See
[`docs/device-ir-dbc-import.md`](../../device-ir-dbc-import.md). Device IR supports
classic CAN and CAN-FD frame operations. DBC import remains a partial,
non-executable protocol report and does not yet map FD frame format or select
host timing configuration. Checkpoints `ec5ea24`, `c5500a9`, and `73dcc77`.

**DeviceTree partial import:** `ozma-device-import-devicetree` reads bounded
DTS source and emits topology, compatible strings, register ranges, phandle
references, GPIO, interrupt, supply, and retained-property data. It always
marks the report non-executable and records unresolved semantics. See
[`docs/device-tree-import.md`](../../device-tree-import.md); focused importer and CLI
tests pass. Commit `67f7b62`.

**DDSL partial import:** `ozma-device-import-ddsl` accepts the actual bounded
text syntax for register/fieldset/field definitions, with a JSON register-map
fallback for already parsed pipelines. It imports register address, reset,
width, and bit ranges while retaining an explicit non-executable status and
semantic-loss checklist. See [`docs/device-ir-ddsl-import.md`](../../device-ir-ddsl-import.md).
The importer/CLI tests pass. Commit `df11f3c`.

**Parameterized controls and dynamic writes:** named actions accept typed
integer, boolean, and bounded byte inputs, with statically checked
required/default/range rules. Bounded `WriteExpr`, `BytesConcat`, and
`IntegerToBytes` allow those inputs to drive bus transactions without native
code. The PCA9685 LED control uses an integer brightness input and writes all
five bytes of the LED0 register sequence; endpoint tests verify direct 12-bit
OFF counts. The original parameterless control representation remains valid.
The typed-control model is in commit `d1a86ac`; bounded dynamic writes and the
PCA9685 parameterized example are in commit `79667fd`.

**Distribution runner:** `ozma-device-run` loads a compiled artifact, requires
explicit resource allowlists and logical I²C/SPI/UART mappings, initializes,
then samples or invokes one named control. It emits typed JSON outputs and
supports the runtime's existing bus adapters. CLI integration tests cover
control-only execution, missing artifacts, missing mappings, and unknown
controls. The CLI also accepts typed control inputs through
`--control-params JSON`. Commit `65e848a` for the runner and `75e58e0` for the
guarded daemon control route and parameter plumbing.

**SHT31 migration:** [`examples/device/sht31.device.json`](../../../examples/device/sht31.device.json)
expresses the SHT31 single-shot command, bounded conversion wait, CRC checks,
fixed-point conversion, and outputs without device-specific runtime code.
`ozma-device-ir/tests/sht31_migration.rs` checks CRC failures and conversion
endpoints. The node build compiles it into the embedded catalog, and selecting
`--expansion-sensor-type sht31` now executes it through `DeviceIrSensor`; the
handwritten node register reader and conversion path have been removed. The
generic sensor interface reports the artifact ID and the configured SHT31
address override is checked against the node I²C allowlist. Commits `3729e47`
and `d08215a` introduced the IR migration; this checkpoint removes the legacy
driver implementation.

**INA219 migration:** [`examples/device/ina219.device.json`](../../../examples/device/ina219.device.json)
expresses the big-endian register transcript, signed shunt decoding, bus and
power scaling, and calibration/configuration writes. The generic node adapter
runs its typed `configure` control once before the first sample, persists the
typed shunt parameter for sample expressions, and applies a validated operator
I²C address override through the generic bus mapping. `/current`, history,
one-second sampling, bounded history, and unconfigured responses retain their
compatibility contract without an INA219 register driver in Rust. Transcript
tests cover positive/negative current, voltage/power scaling, invalid and
failed setup; node tests cover the compatibility adapter.

**INA226 migration:** [`examples/device/ina226.device.json`](../../../examples/device/ina226.device.json)
is derived from TI datasheet Rev. C and packaged in the embedded catalog. It
uses the generic startup-control path for a typed shunt calibration, a bounded
conversion wait, and the common sensor provider for current, voltage, power,
metrics, and history. The selected 1 mA/bit current resolution is explicitly
marked as an Ozma configuration choice in the artifact provenance. Transcript
vectors reproduce TI's calibration/current/bus/power example, and provider
tests cover the `0x77` address override and exact allowlist enforcement. See
[`docs/device-ir-ina226-acceptance.md`](../../device-ir-ina226-acceptance.md).

**PCA9685 LED control:** [`examples/device/pca9685.device.json`](../../../examples/device/pca9685.device.json)
is a datasheet-derived, control-only LED artifact. It configures the PWM
prescaler and exposes an LED control through bounded I²C transactions. The
production compiler and interpreter transcript test cover initialization and
control lifecycle. This proof does not use an established, independently
authored simulator model; see [`docs/device-ir-pca9685-acceptance.md`](../../device-ir-pca9685-acceptance.md).
Commit `b69b0b2`.

**ADC and CAN examples:** [`examples/device/adc-input.device.json`](../../../examples/device/adc-input.device.json)
demonstrates bounded, averaged raw IIO input while marking hardware-specific
scaling and metadata unknown. [`examples/device/can-telemetry.device.json`](../../../examples/device/can-telemetry.device.json)
demonstrates bounded classic-CAN receive and signal decoding for an explicitly
inferred application profile. See [`docs/device-ir-adc-can-examples.md`](../../device-ir-adc-can-examples.md).
Both compiler/interpreter transcript tests pass. The ADC artifact also runs
through generic node sensor sampling with `--device-ir-iio-map` and the exact
read-only `--iio-allow` target; see
[`device-ir-adc-acceptance.md`](../../device-ir-adc-acceptance.md). Commit `27a1a19`.

**BME280 embedded provider:** [`examples/device/bme280.device.json`](../../../examples/device/bme280.device.json)
is compiled into the node catalog and runs through the generic I²C sensor
provider without a BME280-specific Rust driver. The same definition remains
usable through the external artifact path. Its Renode calibration limit and
vector coverage are documented above. The built-in selector and 0x76/0x77
address override are covered by the node provider tests.

**SCD40 declarative sensor:** [`examples/device/scd40.device.json`](../../../examples/device/scd40.device.json)
adds the previously missing SCD40 definition; the legacy expansion sensor
list had its address but no sampling implementation. The artifact follows
Sensirion SCD4x Data Sheet Version 1.7 (April 2025), uses the shared IR I²C
operations and generic `DeviceIrSensor`, starts periodic measurement through
a one-time startup control, and sets the generic `minimum_sampling_interval_ms`
to the datasheet's five-second update interval. Definitions without that field
retain the node's two-second polling default. The shared sampler delays missed
ticks so a long startup conversion cannot trigger a catch-up burst. CRC and
conversion vectors, generic provider routing, ABI 4, interval behavior, and
the exact `--i2c-allow 1:0x62` requirement are covered in
[`docs/device-ir-scd40-acceptance.md`](../../device-ir-scd40-acceptance.md). This is
transcript/provider-mock evidence only; no live SCD40 hardware was validated.

**LIS3DH declarative accelerometer:** [`examples/device/lis3dh.device.json`](../../../examples/device/lis3dh.device.json)
enables the address-map entry that the legacy Python reader never sampled.
The artifact verifies the identity register, configures 100 Hz XYZ high-
resolution ±2 g output with block-data-update, then uses the generic I²C
multi-byte path and signed fixed-point conversion to emit mg values. The
embedded `lis3dh` selector runs the spec through `DeviceIrSensor`; it does not
add a LIS3DH-specific Rust driver. Datasheet vectors cover startup, identity
rejection, register auto-increment and all three signed axes; a node provider
test checks the exact `--i2c-allow 1:0x18` entry. See
[`docs/device-ir-lis3dh-acceptance.md`](../../device-ir-lis3dh-acceptance.md). This
adds a missing sensor definition rather than migrating implemented Python
behavior; no live hardware validation is claimed.

**ADXL345 declarative accelerometer:** [`examples/device/adxl345.device.json`](../../../examples/device/adxl345.device.json)
enables the legacy address-map entry at `0x53`; the Python expansion sensor
reader never implemented an ADXL345 sampling path. The Analog Devices Rev. G
profile verifies `DEVID=0xE5`, configures 100 Hz and full-resolution ±2 g, and
enables measurement. A six-byte I²C output read is decoded as three signed
little-endian counts. The nominal full-resolution scale is 256 LSB/g; the
artifact computes `raw × 1000 / 256` mg using checked integer division, which
truncates toward zero. Transcript vectors cover signed conversion, startup
identity rejection, and sequential reads; the generic provider verifies the
exact `--i2c-allow 1:0x53` requirement. See
[`docs/device-ir-adxl345-acceptance.md`](../../device-ir-adxl345-acceptance.md).
This newly enables a declared sensor and has no live hardware validation.

**STUSB4500 read-only telemetry:** [`examples/device/stusb4500.device.json`](../../../examples/device/stusb4500.device.json)
adds newly enabled Type-C status reads through the existing `DeviceIrSensor`
and I²C allowlist path. It reads only the read-only `PORT_STATUS_1` (`0x0E`),
`CC_STATUS` (`0x11`), and `TYPEC_STATUS` (`0x15`) registers, decodes their
documented fields, and declares a 2000 ms minimum sampling interval. The
operator selects `--device-ir-device-id stusb4500`, an I²C bus, and an
address in `0x28..=0x2B`, with an exact `--i2c-allow BUS:ADDRESS` entry. It
does not write PDOs, reset the controller, or control VBUS. Transcript and
provider coverage validates the register reads, decoded outputs, address
override, and allowlist rejection. This is new telemetry support, not a
migration of `node/usb_pd.py`'s Linux Type-C sysfs reader; USB-PD parity remains
open. See [`docs/device-ir-stusb4500-acceptance.md`](../../device-ir-stusb4500-acceptance.md).
No live hardware validation is claimed.

**Linux Type-C status through Device IR:**
[`examples/device/linux-typec-port.device.json`](../../../examples/device/linux-typec-port.device.json)
declares partner presence and the fixed kernel `power_role`/`data_role`
enums. The kernel adapter supplies only those typed reads for one explicit
`portN`; the common interpreter executes the embedded artifact, and
`/pd/state` keeps its existing response/auth projection. Enum values are
explicitly `0=unknown`, power `1=source`/`2=sink`, and data `1=host`/`2=device`;
disconnects reset both role values to zero. Unsupported PD contract and
measured telemetry remains unknown. See
[`device-ir-linux-typec-acceptance.md`](../../device-ir-linux-typec-acceptance.md).
This typed Type-C bus/read operation increments the serialized runtime ABI to
6 so earlier runtimes reject artifacts they cannot execute.

**GPIO power/reset compatibility:**
[`examples/device/gpio-power.template.device.json`](../../../examples/device/gpio-power.template.device.json)
defines a control-only power profile over generic GPIO IR operations. Its
`gpiochip0:0` bindings are placeholders that must be replaced with the node's
actual line bindings before compiling; the node accepts the resulting artifact
only with exact `--gpio-allow CHIP:LINE:input|output` entries. Initialization
drives both relay outputs low, status reads the configured power LED input,
and declared controls provide 200 ms power/reset presses, a 5000 ms force-off
hold, and a force-off / 2000 ms wait / power-on cycle. `DeviceIrPower` adapts
those declared controls to the existing `/power/state` and `/power/{action}`
compatibility API, with pause/resume returning explicit unsupported results.
No board pin numbers are embedded in the node binary. The generic bounded
restoring `gpio_pulse` step uses the same output-direction and allowlist checks
as the `/buses/gpio` surface; transcript tests cover the operation, the power
provider tests cover controls and state conversion, and no live GPIO hardware
validation is claimed. The standalone runner and generic node control routes
remain available for other bus kinds.

**Artifact-first sensor resolution:** Embedded catalog IDs and external artifact
paths now share one resolver and one generic I²C/UART/IIO/1-Wire sensor branch.
The old model-name aliases remain deprecated compatibility inputs; INA226
shunt calibration and SCD40 measurement startup become declared control name
and typed parameter values before sensor construction. See
[`device-ir-artifact-selection-acceptance.md`](../../device-ir-artifact-selection-acceptance.md).

**Remaining limits:** CAN-FD IR declares nominal/data bitrates and each
operation's frame format, but does not configure the host interface; the
operator must configure an FD-capable SocketCAN link before execution. The node daemon control service supports explicit logical I²C, SPI, and UART
mappings; other configured adapters remain available through `ozma-device-run`. The generic
ADC fixture emits raw counts until a concrete converter's scale is supplied.
Renode's BME280 model does not provide nonzero calibration coefficients, so
its simulator acceptance remains protocol/safe-guard coverage; Si7021 is the
full nominal independent-simulator proof.

## First proof selection

**Satisfied:** Si7021 is the datasheet-generated unsupported-device proof. Its
compiled IR executes against Renode's independently authored Si70xx model,
with transcript vectors covering CRC faults and exact request sequencing. The
separate BME280 proof records the current independent-model calibration limit.

## Delivery discipline

Each checkpoint is a small scoped commit, reviewed for unrelated working-tree
changes, and pushed before starting the next checkpoint. Update this plan with
the commit and evidence at each exit. Do not include pre-existing dirty files
in these commits.
