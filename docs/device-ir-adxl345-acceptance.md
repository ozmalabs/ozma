# ADXL345 Device IR acceptance

The embedded `adxl345` artifact is derived from Analog Devices'
[ADXL345 Data Sheet, Rev. G](https://www.analog.com/media/en/technical-documentation/data-sheets/adxl345.pdf).
The existing Python sensor map advertises ADXL345 at `0x53`, but its reader
has no ADXL345 sampling implementation. This adds the missing definition; it
does not migrate working Python behavior.

## Profile

- I²C address `0x53` with ALT ADDRESS low; the address must be present in the
  node's exact `--i2c-allow BUS:0x53` list. No bus scan or alternate address
  override is provided by this built-in selector.
- Initialization reads `DEVID` at `0x00` and requires `0xE5` before writing
  configuration registers.
- `BW_RATE=0x0A` selects 100 Hz. `DATA_FORMAT=0x08` selects full-resolution
  output and the ±2 g range. `POWER_CTL=0x08` enables measurement.
- Each sample reads six sequential bytes from `DATAX0` at `0x32`, decodes three
  signed little-endian 16-bit counts, and emits `acceleration_{x,y,z}_mg`.
- The conversion uses the datasheet's nominal full-resolution sensitivity of
  256 LSB/g: `raw × 1000 / 256`. IR integer division truncates toward zero;
  this deterministic quantization is part of the output contract. The scale
  factor is nominal, not a calibration claim.

## Evidence

`ozma-device-ir/tests/adxl345.rs` executes the production compiler and
interpreter. It checks the DEVID/configuration/read transcript, positive and
negative sample conversion, and rejection of an unexpected device ID before
configuration writes. The generic node provider test checks embedded
selection, conversion, and denial when only a different address is allowlisted.
The embedded catalog test ensures the artifact compiles into the node binary.

Run the focused checks from the repository root:

```sh
cargo test -p ozma-device-ir --test adxl345
cargo test -p ozma-node adxl345_catalog_provider_uses_generic_sensor_and_exact_allowlist
cargo test -p ozma-node embedded_catalog_contains_migrated_sht31_definition
```

These are transcript and mocked-provider checks. No physical ADXL345 hardware
validation is claimed.
