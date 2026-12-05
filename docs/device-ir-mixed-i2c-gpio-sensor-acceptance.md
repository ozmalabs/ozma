# Generic mixed I2C and GPIO Device IR sensor acceptance

The node sensor adapter can execute an external Device IR artifact that reads
one operator-mapped I2C bus and an artifact-declared GPIO ready input in the
same sample program. Configure the I2C target on an exact allowlist and the
GPIO line as input:

```sh
ozma-node \
  --device-ir-artifact i2c-gpio-ready-sensor.device.json \
  --device-ir-i2c-map sensor:1 \
  --i2c-allow 1:0x48 \
  --gpio-allow gpiochip0:7:input
```

The artifact binds logical I2C ID `sensor` to bus 1; its declared target
address must be in `--i2c-allow`. Its GPIO bus declares `gpiochip0:7`, which
must match an exact `--gpio-allow` input entry. The constructor rejects
missing or wrong I2C mappings, unallowlisted GPIO lines, output-direction GPIO
entries, and other unsupported bus kinds before sampling. The executor checks
I2C/GPIO allowlists and GPIO direction on each operation. No bus or line is
discovered or guessed.

`examples/device/i2c-gpio-ready-sensor.device.json` reads the GPIO ready input,
asserts readiness, then reads two raw bytes over I2C. Its outputs retain the
artifact-declared raw integer and ready boolean. Fake I2C and GPIO backends
exercise mixed sampling and constructor rejection; physical hardware is not
validated.
