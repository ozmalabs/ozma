# Datasheet-to-IR acceptance: Si7021

## Inputs

- IR contract: [`schemas/device/ir-v1.schema.json`](../schemas/device/ir-v1.schema.json)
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
