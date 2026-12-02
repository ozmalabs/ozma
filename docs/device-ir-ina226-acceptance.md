# INA226 Device IR acceptance

The embedded [`ina226.device.json`](../examples/device/ina226.device.json)
artifact is derived from Texas Instruments' [INA226 datasheet, Rev. C
(SBOS547C)](https://www.ti.com/lit/ds/symlink/ina226.pdf), revised August
2026. The node runs it through the same generic `DeviceIrSensor` runtime used
by the other I²C sensor artifacts; there is no INA226 register or conversion
implementation in Rust.

## Definition and host configuration

The definition uses I²C address `0x41` as its default. The INA226's A0/A1 pins
allow 16 target addresses from `0x40` through `0x4f`; `--ina226-i2c-address`
selects one and the generic adapter requires the exact operator bus/address
allowlist entry. `--ina226-shunt-ohms` defaults to `0.002` Ω and is converted
to integer micro-ohms for the artifact's required typed `configure` control.
The IR program bounds that parameter to 100 µΩ through 5.12 Ω, ensuring its
calibration result fits the 16-bit calibration register.

Initialization writes configuration value `0x4127`, the datasheet power-on
value for continuous shunt-and-bus conversion. The configure control writes
`CAL = 5,120,000 / shunt_microohms`, corresponding to the selected
`Current_LSB = 1 mA/bit` in `CAL = 0.00512 / (Current_LSB × Rshunt)`. It then
waits 10 ms before the first sample, allowing conversions to complete. This
fixed Current_LSB is an explicit Ozma artifact choice, not a device-defined
constant; it gives a signed current register span of approximately ±32.768 A
and a 25 mW power-register LSB.

Sampling reads registers `0x02` (unsigned bus voltage), `0x04` (signed current),
`0x03` (unsigned power), and `0x06` (Mask/Enable) as big-endian 16-bit values.
The sample asserts OVF (bit 2 of register `0x06`) is clear before publishing
the readings, because TI says math overflow can invalidate current and power.
Bus voltage is
published using the 1.25 mV/bit scale. Current is published using the chosen
1 mA/bit scale. Power uses 25 mW/bit. The node retains the generic sensor
history and metrics surfaces; it does not scan I²C.

## Deterministic acceptance

`ozma-device-ir/tests/ina226.rs` executes the production compiler/interpreter
artifact against an exact transaction transcript. Its nominal vector is TI's
Rev. C §6.5.1 example: with a 2 mΩ shunt, calibration is 2560; shunt register
8000 yields current register 10000 (10 A at 1 mA/bit); bus register 9584 yields
11.98 V; power register 4792 yields 119.8 W. Transcript tests also cover
negative signed current, invalid shunt bounds, failed calibration writes, and
OVF rejection. The node adapter test exercises the embedded artifact at its
default address `0x41` and verifies calibrated outputs and history through the
generic provider.

No live INA226 hardware run is claimed.
