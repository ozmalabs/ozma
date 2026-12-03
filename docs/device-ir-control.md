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
1-Wire operations. The node control service accepts explicit logical I²C, SPI,
UART, and IIO mappings. For SPI, repeat `--device-ir-spi-map ID:/dev/spidevX.Y` for each
declared SPI binding and include every exact path in `--spi-allow`; incomplete
or extra mappings are rejected before runtime initialization. See
[`device-ir-spi-control-acceptance.md`](device-ir-spi-control-acceptance.md).
For UART, `--device-ir-uart-map ID` binds the artifact's sole UART logical ID
to the already configured `--serial-device`; artifact baud, data bits, parity,
and stop bits must match the existing serial service. Reads, writes, and frame
scans retain the service and IR bounds. The runtime attaches the same service
before initialization, without opening another serial device. See
[`device-ir-uart-control-acceptance.md`](device-ir-uart-control-acceptance.md).
For ADC controls, repeat `--device-ir-iio-map ID:DEVICE:CHANNEL` for every
artifact ADC binding, and include each exact pair in `--iio-allow`. Missing,
extra, duplicate, or disallowed mappings are rejected before runtime
initialization or sysfs reads. Results retain raw integer units; the adapter
does not apply converter scaling. See
[`device-ir-iio-control-acceptance.md`](device-ir-iio-control-acceptance.md).

## GPIO power compatibility backend

`ozma-node --power-provider device-ir --power-device-ir-artifact
power-for-this-node.artifact.json` selects the generic GPIO power adapter
without requiring an expansion I²C bus. The artifact supplies the actual
`power_relay`, `reset_relay`, and `power_led` chip/line bindings. Each line must
also appear in the node's exact `--gpio-allow CHIP:LINE:output` or
`--gpio-allow CHIP:LINE:input` list with matching direction. The example
[`gpio-power.template.device.json`](../examples/device/gpio-power.template.device.json)
contains placeholder pins and must be edited for the node before compilation.
The adapter runs only declared controls and does not open GPIO devices outside
the shared allowlisted `DeviceIrRuntime` path.

## STUSB4500 read-only telemetry

Select the embedded status artifact with
`--expansion-sensor-type stusb4500 --expansion-sensor-i2c-bus N`. The address
defaults to `0x28`; set `--stusb4500-i2c-address` to decimal `40`, `41`, `42`,
or `43` (for `0x28..0x2B`) for the ADDR0/ADDR1 strap, and include the exact
`--i2c-allow N:0xADDRESS` entry. The artifact samples every two seconds and
reads only `PORT_STATUS_1`, `CC_STATUS`, and `TYPEC_STATUS`. It performs no
configuration writes or power-path actions. This telemetry provider does not
replace the Python node's separate Type-C sysfs monitoring path or complete
USB-PD API parity.

## Authorization and retry ledger

The node accepts per-principal bearer grants through
`OZMA_API_PRINCIPALS_JSON`, an array of `{ "id", "token", "grants" }` records.
Read grants use `device-ir.read:<device>`; actions use the exact
`device-ir.action:<device>:<control>` form. Caller identity headers are ignored.
The legacy `OZMA_API_TOKEN` remains a wildcard principal for compatibility;
unset-token local access is limited by the actual loopback peer check.

Every action requires `Idempotency-Key`. The bounded ledger is atomically
written to `OZMA_DEVICE_IR_LEDGER_PATH`, or the per-user XDG state location
`$XDG_STATE_HOME/ozma/device-ir-requests.json` (falling back to
`$HOME/.local/state/ozma/device-ir-requests.json`). It uses mode 0600 on Unix,
retains completed entries for 24 hours, and keeps pending entries until
reconciliation. The node records a pending entry before touching hardware. If
the process restarts after an uncertain physical action, a replay returns
`device-ir.reconciliation-required` and does not actuate again; an operator or
controller must read state and issue a new request only after reconciliation.
If the ledger cannot be read or written, actions fail closed. Audit events
record caller, target, action, request ID, and result without parameters,
credentials, or secret fields.
