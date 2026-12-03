# Device IR mixed I²C and ADC sensor acceptance

An external Device IR sensor artifact may combine exactly one I²C binding and
one ADC binding. The node binds the logical IDs explicitly and checks both
exact allowlists before the runner can sample:

```text
--device-ir-artifact sensor.device.json \
--device-ir-i2c-map sensor:1:0x48 \
--i2c-allow 1:0x48 \
--device-ir-iio-map adc:iio:device7:voltage0 \
--iio-allow iio:device7:voltage0
```

The I²C map may omit its optional address override when the artifact's declared
address is intended. Startup controls remain artifact-declared and can use
`--device-ir-startup-control` with typed `--device-ir-startup-params`; the
control executes once before the first sample. ADC values retain their raw
declared units and the ADC operation's sample bounds.

The fixture `examples/device/i2c-adc-combined-sensor.device.json` is exercised
with a fake I²C backend and a temporary IIO sysfs tree. Tests cover combined
sampling, output units, history and metrics, startup write/address override,
missing/extra/wrong logical mappings, and pre-sample rejection when either
allowlist does not match. No physical I²C or ADC hardware validation is
claimed.
