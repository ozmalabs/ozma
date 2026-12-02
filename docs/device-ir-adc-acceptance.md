# Device IR IIO ADC sensor acceptance

The existing [`adc-input.device.json`](../examples/device/adc-input.device.json)
artifact now runs through the node's generic Device IR sensor adapter. Select a
reviewed artifact and bind its logical ADC bus explicitly; the exact target
must also be enabled by the node's read-only IIO allowlist:

```sh
ozma-node --expansion-sensor-type device-ir \
  --device-ir-artifact /etc/ozma/adc-input.artifact.json \
  --device-ir-iio-map adc:iio:device0:voltage0 \
  --iio-allow iio:device0:voltage0
```

This exposes the artifact's declared `raw` output through the regular sensor
latest/history/metrics routes. The example averages four bounded raw reads;
the node does not discover channels or apply converter scaling/calibration.
The raw value is board-specific and is not an engineering unit.

Focused fake-sysfs coverage:

```sh
cargo test -p ozma-node --lib device_ir_sensor::tests::iio_
cargo test -p ozma-node --bin ozma-node parses_canonical_iio_binding
```

These tests verify the artifact sampling/publication path, exact allowlist
rejection, and CLI map parsing. No physical ADC hardware validation is claimed.
