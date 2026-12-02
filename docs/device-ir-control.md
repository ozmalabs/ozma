# Device IR control surfaces

A compiled control-capable artifact can run in the standalone distribution
runner or through the node's guarded controller API.

## Standalone runner

```sh
ozma-device-run \\
  --artifact pca9685.artifact.json \\
  --i2c-allow 1:0x40 \\
  --i2c-map i2c:1 \\
  --phase control:led0_brightness \\
  --control-params '{"brightness":2048}'
```

`--control-params` takes a JSON object. Integer and boolean inputs use JSON
numbers and booleans; byte inputs use hexadecimal strings. The runner validates
the artifact and parameter types/ranges, initializes the device, runs the
selected control, and prints declared typed outputs as JSON. Resource allowlists
are mandatory for the physical buses used by a definition.

## Node controller API

Load a control-only artifact by passing `--device-ir-artifact PATH` and an
explicit mapping for each logical I²C binding, for example
`--device-ir-i2c-map i2c:1 --i2c-allow 1:0x40`. The daemon initializes the
artifact once and exposes the guarded routes:

- `GET /device-ir/{device}` — declared controls
- `POST /device-ir/{device}/control/{control}` — run a named control; the JSON
  object body supplies typed parameters, such as `{"brightness":2048}`

The same routes are also available under `/api/v1`. Request bodies are limited
to 16 KiB. Empty bodies work for parameterless controls. The control service is
not separately initialized when the same artifact is selected as an expansion
sensor, avoiding duplicate device initialization and conflicting state.

The standalone runner supports the node runtime's configured bus adapters,
including explicit I²C/SPI/UART mappings and GPIO, ADC, PWM, CAN, and supported
1-Wire operations. The daemon control-service CLI currently exposes explicit
logical I²C mappings; use the standalone runner for SPI and UART artifacts that
need additional logical device or serial-service mappings.
