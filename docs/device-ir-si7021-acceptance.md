# Datasheet-to-IR acceptance: Si7021

## Inputs

- IR contract: [`sdk/spec/schemas/device/ir-v1.schema.json`](../sdk/spec/schemas/device/ir-v1.schema.json)
- Official source: [Silicon Labs Si7021-A20 datasheet, Rev. 1.3](https://www.silabs.com/documents/public/data-sheets/Si7021-A20.pdf)
- Output: [`examples/device/si7021.device.json`](../examples/device/si7021.device.json)

The device definition was generated from the schema and the datasheet content
for the I²C protocol, electronic ID, measurement conversions, current profiles,
temperature grades, pins, and package drawing. No Si7021 driver implementation
was used as input.

Generation prompt:

> Read the Ozma Device IR v1 schema and the Silicon Labs Si7021-A20 datasheet.
> Produce a complete, provenance-backed device definition for the Si7021. Use
> only bounded declarative operations and expressions. Include initialization
> identity checks, CRC checks, measurement command sequencing, raw decoding,
> output conversion/clamping, and cited planning data for package/pin layout,
> supply/interface limits, operating-temperature grades, thermal resistance,
> and power consumption. Do not use handwritten native code or assume facts
> not supported by the datasheet; mark any missing information as unknown.

## Executed evidence

The test parses this generated JSON into the Rust IR model, applies static
validation, packages it with the runtime ABI and payload digest, decodes the
artifact, and executes the decoded artifact through a deterministic I²C
transcript backend.

The transcript asserts these exact transactions:

1. `FA 0F`, read 8 bytes for electronic ID block A; validate each one-byte CRC.
2. `FC C9`, read 6 bytes for electronic ID block B; validate the two
   two-byte CRCs and require `SNB3 = 0x15`.
3. `E5`, read humidity plus CRC; validate CRC-8 polynomial `0x31`, initial
   value `0x00`, decode the 16-bit code, mask status bits, convert to hundredths
   of %RH, and clamp to 0–100%RH.
4. `E0`, read the temperature from the previous humidity conversion; decode,
   mask status bits, and convert to hundredths of °C.

For the deterministic vector `RH_Code = 0x8000`, `Temp_Code = 0x6830`, the
outputs are 5650 hundredths of %RH and 2466 hundredths of °C. A wrong family ID
fails initialization; a separate CRC-failure vector stops before output.

The node build script also parses, validates, packages, and embeds this exact
spec artifact into the statically linked node binary. This acceptance proves
the definition/compiler/interpreter path with simulated bus traffic. It does
not yet prove physical I²C access from the node's bus adapter or validate the
electrical readings against a live Si7021.

## Independent Renode model check

The IR is also exercised against Renode's upstream `Sensors.SI70xx` peripheral
with `Model.SI7021`, which is used in Renode's SiFive FU540 tests. The test first
runs the production `ozma-device-compile` CLI on the generated JSON, decodes the
resulting artifact (the same load boundary used by the node), and executes that
decoded artifact against Renode's model. The simulator's humidity is set to
56.5%RH and temperature to 24.66°C; the expected IR outputs are 5650 hundredths
of %RH and 2465 hundredths of °C. Renode quantizes the configured temperature
to a 16-bit code, and the device's status-bit mask removes the lowest two bits.

Run it with an installed Renode binary:

```sh
OZMA_RENODE_BIN=/path/to/renode cargo test -p ozma-device-ir --test renode_si7021 -- --ignored
```

This simulator model is an independent existing device definition, not a model
generated from the Ozma IR. It simplifies the Si70xx wire protocol: its
electronic-ID response omits CRC bytes, and its measurement responses return
two raw data bytes without the datasheet CRC byte. The Renode test adapter adds
only those missing CRC bytes using the datasheet CRC algorithm. Therefore the
Renode check independently validates identity selection, raw data generation,
and conversion behavior; the transcript tests remain the proof for CRC failure
handling and exact wire transaction sequencing.

References: [Renode SI7021 platform test](https://github.com/renode/renode/blob/v1.17.1/tests/platforms/SiFive-FU540.robot), [Renode SI70xx model source](https://github.com/renode/renode-infrastructure/blob/137582ff0564c25f0bf3ea24870018c87a66f88c/src/Emulator/Peripherals/Peripherals/Sensors/SI70xx.cs).

## Running a compiled external artifact in the node

Compile a device definition and select it as a generic I²C sensor provider:

```sh
cargo run -p ozma-device-ir --bin ozma-device-compile -- new-device.json -o new-device.artifact.json
ozma-node --expansion-sensor-type device-ir --device-ir-artifact new-device.artifact.json \
  --expansion-sensor-i2c-bus 1 --i2c-allow 1:0x40
```

The bus number and allowlist address must match the definition. The artifact
loader bounds file size and revalidates the artifact ABI, digest, and device
spec before use. This currently bridges declared sensor-like scalar outputs
into the node's expansion-sensor API over I²C. It does not yet provide generic
CAN, ADC, LED, or other peripheral provider APIs.
