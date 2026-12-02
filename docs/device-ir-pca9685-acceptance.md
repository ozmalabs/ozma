# PCA9685 Device IR acceptance

This fixture adds a control-only NXP PCA9685 LED/PWM-controller definition:

- Datasheet: [PCA9685 Rev. 4 (16 April 2015)](https://www.nxp.com/docs/en/data-sheet/PCA9685.pdf)
- Definition: [`examples/device/pca9685.device.json`](../examples/device/pca9685.device.json)
- Test: [`ozma-device-ir/tests/pca9685.rs`](../ozma-device-ir/tests/pca9685.rs)

The definition targets the default `0x40` I²C address (A0..A5 low). Its init
program writes MODE1 sleep, the datasheet's PRE_SCALE `0x1E`/200 Hz example,
wakes the oscillator, waits 1 ms (the datasheet requires at most 500 µs), and
writes MODE1 restart. The `led0_brightness` control accepts a required integer
from 1 through 4095, writes ON=0 and the value as OFF through the four LED0 PWM
registers, and emits the applied count. This uses bounded `WriteExpr`, byte
concatenation, and integer-to-byte conversion expressions; zero brightness is
excluded because full-off uses a distinct hardware mode bit. There is
intentionally no sample program: this is a control-only LED artifact.

The test writes the JSON to a temporary file, invokes the production
`ozma-device-compile` CLI, decodes the resulting artifact, and executes it
through `DeviceInstance` against an exact transcript. The transcript bounds the
five I²C writes and one delay, checks address `0x40`, exercises half-scale
and endpoints, and rejects pre-init and unknown controls.

Run it with:

```text
CARGO_TARGET_DIR=/home/matt/ozma/ozma/target cargo test -p ozma-device-ir --test pca9685
```

Planning metadata records the TSSOP28 layout/pinout, supply and I²C limits,
ambient/storage temperatures, and no-load/standby/LED-current profiles. The
datasheet does not provide a package-specific junction-to-ambient value or
reflow peak in the cited product data; those fields are explicitly `null` and
called unknown in the definition.

No independently authored PCA9685 simulator model is present in this checkout,
so the proof is the production compiler/artifact plus an independent bounded
bus transcript, not a simulator-backed hardware-model claim. The test does not
prove electrical LED current, board layout, or physical timing.
