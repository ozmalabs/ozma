# SCD40 Device IR acceptance

The embedded `scd40` definition adds a sensor that was listed by the legacy
expansion-sensor address configuration but had no sampling implementation.
Transactions and conversions run through `DeviceRunner` and the shared
`DeviceIrSensor`; there is no SCD40-specific device driver.

## Datasheet basis

Source: [Sensirion SCD4x Data Sheet, Version 1.7, April 2025](https://sensirion.com/media/documents/48C4B7FB/67FE0194/CD_DS_SCD4x_Datasheet_D1.pdf).
The evidence records these sections and vectors in the device artifact:

- §3.2, Table 8, p.7: 7-bit I²C address `0x62`.
- §3.6.1, Table 10, pp.9–10: `start_periodic_measurement` (`0x21B1`); periodic mode updates every 5 seconds (§3.6, p.9).
- §3.6.3, p.10: `stop_periodic_measurement` (`0x3F86`) returns to idle and requires 500 ms before another command. Shutdown lifecycle hooks are not part of the current generic sensor interface, so this definition does not issue the stop command.
- §3.6.2, Table 11, p.10: `read_measurement` (`0xEC05`), wait 1 ms before the nine-byte response, and read three big-endian 16-bit words, each followed by its CRC-8 byte.
- §3.12, Table 26, p.23: CRC-8 polynomial `0x31`, initial value `0xFF`, no reflection or final XOR. The shared `crc8_sensirion` expression validates each word independently.
- §3.6.2, Table 11, p.10: CO₂ is word 0 in ppm; temperature is `-45 + 175 × word[1] / 65535` °C; relative humidity is `100 × word[2] / 65535` %RH. The artifact emits temperature and RH rounded to centi-units with integer fixed-point arithmetic.

The startup control sends `0x21B1` once and waits a bounded 5000 ms before the first sample. Each sample sends `0xEC05`, waits 1 ms, then reads and checks the complete 9-byte response. Sampling is limited by the generic `minimum_sampling_interval_ms: 5000` field. Artifacts without that field keep the two-second node default. The generic interval ticker uses delayed missed ticks so an overlong first sample cannot cause a burst.

## Selection and access

On Linux, select the embedded artifact with an explicit bus and exact target allowlist:

```sh
ozma-node --expansion-sensor-type scd40 \
  --expansion-sensor-i2c-bus 1 \
  --i2c-allow 1:0x62
```

No bus scan is performed. Construction fails unless the configured bus and `0x62` target are allowlisted.

## Executable evidence

`ozma-device-ir/tests/scd40.rs` checks artifact compilation and ABI 4, the published 500 ppm / 25 °C / 37 %RH response bytes, byte order, all three CRCs, rejection of each CRC failure before output emission, and raw conversion endpoints. The generic node provider test checks startup control, exact target access, output units/values, and the five-second interval. The sampler test checks that a slow first sample does not cause an immediate catch-up sample. These are transcript and mock-backend checks; no live SCD40 hardware was tested.

Focused checks:

```sh
CARGO_TARGET_DIR=/home/matt/ozma/ozma/target cargo test -p ozma-device-ir --test scd40
CARGO_TARGET_DIR=/home/matt/ozma/ozma/target cargo test -p ozma-device-ir --test artifact
CARGO_TARGET_DIR=/home/matt/ozma/ozma/target cargo test -p ozma-node scd40_catalog_provider_uses_declared_interval_startup_and_exact_allowlist
CARGO_TARGET_DIR=/home/matt/ozma/ozma/target cargo test -p ozma-node delayed_ticks_do_not_burst_after_an_overlong_sample
```
