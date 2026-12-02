# LIS3DH Device IR acceptance

`examples/device/lis3dh.device.json` enables the LIS3DH entry already listed
in the legacy node's I²C map. The Python expansion-sensor reader never sampled
it, so this is new declarative support rather than a migration of an existing
reader. It runs through the generic Device IR catalog and `DeviceIrSensor`; no
LIS3DH-specific Rust register driver is added.

The definition follows ST's [LIS3DH datasheet, DocID17530 Rev. 2
(December 2016)](https://www.st.com/resource/en/datasheet/lis3dh.pdf). It
targets address `0x18` (SA0 low), checks `WHO_AM_I == 0x33`, enables XYZ at
100 Hz, and selects block-data-update plus high-resolution ±2 g mode. In that
mode the signed 12-bit outputs are left-aligned in 16-bit registers and
sensitivity is 1 mg/digit. The generic sample program enables register
auto-increment, reads all six axis bytes, sign-decodes each word, shifts away
the four unused low bits, and emits integer milligravity values. The address
is fixed by the embedded profile and still requires the exact operator
allowlist entry `--i2c-allow 1:0x18`; the node does not scan the bus. An SA0-high
device at `0x19` can be run through the external `device-ir` artifact path
with an explicitly mapped artifact.

Transcript coverage in `ozma-device-ir/tests/lis3dh.rs` asserts the identity
read, configuration writes, 5 ms power-up wait, 70 ms high-resolution mode
settling delay, auto-increment request, and signed scaling vector
`(-1234, 500, 1000) mg`. A wrong identity is rejected before configuration
writes. The node provider test exercises the embedded spec through the generic
provider and proves that an allowlist entry for `0x19` does not authorize
`0x18`.

Focused checks:

```sh
cargo test -p ozma-device-ir --test lis3dh
cargo test -p ozma-node lis3dh_catalog_provider_uses_generic_sensor_and_exact_allowlist
cargo test -p ozma-node embedded_catalog_contains_migrated_sht31_definition
```

No live LIS3DH hardware validation is claimed.
