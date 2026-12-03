# BME280 Device IR acceptance

This fixture adds the Bosch BME280 as an unsupported device using only the Ozma
Device IR v1 model and Bosch's official data sheet:

- Source: [BME280 Data sheet, BST-BME280-DS001-24, revision 1.24 (February 2024)](https://www.bosch-sensortec.com/media/boschsensortec/downloads/datasheets/bst-bme280-ds002.pdf)
- Generated definition: [`examples/device/bme280.device.json`](../examples/device/bme280.device.json)
- Acceptance test: [`ozma-device-ir/tests/bme280.rs`](../ozma-device-ir/tests/bme280.rs)

An SPI-mode definition is also present at
[`examples/device/bme280-spi.device.json`](../examples/device/bme280-spi.device.json).
The node startup path now accepts an explicit `--device-ir-spi-map` entry only
when the logical binding is declared and the exact device path is in
`--spi-allow`. The production compiler/transcript test
[`ozma-device-ir/tests/bme280_spi.rs`](../ozma-device-ir/tests/bme280_spi.rs)
checks the SPI bus binding, read/write direction bits, initialization and
sample transactions, representative outputs, and wrong-chip-ID rejection. It
does not measure a physical SPI bus; electrical and hardware qualification
remain open.

The definition uses I²C address `0x76` (SDO low), validates chip ID `0x60`,
loads the two calibration blocks at `0x88..0xA1` and `0xE1..0xE7`, and reads the
forced-mode output burst at `0xF7..0xFE`. It implements the data sheet's fixed-
point temperature, 64-bit pressure, and humidity compensation equations,
including the pressure divide-by-zero guard and the humidity 0..100% clamp.
Temperature is emitted in hundredths of °C, pressure in hundredths of Pa, and
relative humidity in hundredths of %RH.

The planning metadata records the 2.50 mm × 2.50 mm × 0.93 mm metal-lid LGA,
pin functions, VDD/VDDIO and I²C constraints, operating/reflow limits, and the
sleep, standby, and forced-mode current profiles. Each planning, bus, program,
and output entry has a data-sheet locator in the IR evidence/provenance fields.

The node compiles this definition into its embedded device catalog. Select the
generic provider with `--expansion-sensor-type bme280` and an explicit bus:

```text
ozma-node --expansion-sensor-type bme280 --expansion-sensor-i2c-bus 1 \
  --bme280-i2c-address 118 --i2c-allow 1:0x76
```

`--bme280-i2c-address` accepts `118` (`0x76`) or `119` (`0x77`); whichever
address is selected must be present in `--i2c-allow`. The external artifact
loading path remains available for modified or separately compiled definitions.

## Proofs and boundaries

The regular test invokes the production `ozma-device-compile` binary, decodes
the resulting artifact, then executes it against an independent transcript of
calibration and ADC bytes. The fixture uses a representative signed-calibration
vector and checks 25.08 °C, 1006.5325 hPa, and 63.27% RH after
the fixed-point conversions. Separate tests reject a wrong chip ID before
calibration access and reject zero pressure calibration before division.

Run the deterministic proof with:

```text
CARGO_TARGET_DIR=/home/matt/ozma/ozma/target cargo test -p ozma-device-ir --test bme280
```

Renode 1.17.1 provides an established independent `I2C.BME280` model. The
ignored test launches that model, sets its public Temperature/Humidity/Pressure
properties, captures the model's register frames, and executes the production
artifact against those frames:

```text
OZMA_RENODE_BIN=/tmp/renode-1.17.1/renode_1.17.1-portable/renode \
CARGO_TARGET_DIR=/home/matt/ozma/ozma/target cargo test -p ozma-device-ir --test bme280 \
  production_artifact_executes_against_renode_bme280_model -- --ignored
```

The Renode model exposes identity and measurement registers but leaves the
pressure/temperature calibration words at zero (the model's own BME280 test
uses the public sensor properties rather than programmable calibration). The
Renode proof therefore intentionally reaches the IR's documented
`bme280_pressure_calibration_zero` safety boundary after validating the model's
independent register transcript. Full calibration compensation is proven by
the independent transcript test above; no device-specific runtime code or IR
language extension is needed.
