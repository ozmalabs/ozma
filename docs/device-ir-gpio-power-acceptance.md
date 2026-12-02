# GPIO power controls through Device IR

[`examples/device/gpio-power.template.device.json`](../examples/device/gpio-power.template.device.json)
expresses the legacy hardware node's relay and power LED behavior with the
generic `gpio_set`, `gpio_pulse`, `gpio_read`, and `delay` operations. The
template's `gpiochip0:0` entries are placeholders only; the operator must bind
`power_relay`, `reset_relay`, and `power_led` to the actual chip and lines for
the node before compiling it. No board pin numbers are embedded in the
`ozma-node` binary.

The resulting artifact is selected with:

```sh
ozma-node \
  --power-provider device-ir \
  --power-device-ir-artifact /etc/ozma/power.artifact.json \
  --gpio-allow gpiochip0:17:output \
  --gpio-allow gpiochip0:27:output \
  --gpio-allow gpiochip0:22:input
```

Replace these example allowlist lines with the artifact's actual operator
bindings. A GPIO-only power artifact does not need
`--expansion-sensor-i2c-bus`. The shared `BusState` checks each exact chip,
line, and direction before access.

The generic `DeviceIrPower` compatibility shim maps the declared
`power_on`, `power_off`, `reset`, `force_off`, and `cycle` controls to the
existing `PowerBackend` seam. It maps a Boolean `powered` output to `running`
or `shutoff` and reports pause/resume as unsupported. Startup drives both relay
outputs low before the state routes or actions become available. The artifact
uses restoring pulses: 200 ms for power on/off and reset, 5000 ms for force-off,
and a 5000 ms force-off pulse, 2000 ms wait, then 200 ms power-on pulse for
cycle. As in `node/power.py`, off is an electrical button press and does not
claim the target has powered down; `/power/state` reads the configured LED.

Validation evidence:

- `ozma-device-ir/tests/gpio_pulse.rs` checks the production compiler and
  executor, the restoring pulse operation, the 1–5000 ms bound, and inclusion
  of pulse time in the artifact delay limit.
- `ozma-node::device_ir_power` tests compile the operator-bound template,
  exercise state conversion and every control through a fake allowlisted GPIO
  backend, verify relay initialization low, and reject missing allowlist lines
  before touching the backend.
- Node compatibility route tests check `/power/cycle` and its backend method;
  the power provider explicitly rejects pause/resume.

No live GPIO hardware validation is claimed.
