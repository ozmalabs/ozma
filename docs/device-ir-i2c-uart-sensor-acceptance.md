# Device IR mixed I²C and UART sensor acceptance

An external sensor artifact may declare exactly one I²C binding and one UART
binding. Bind both logical IDs explicitly; the UART binding uses the existing
configured `SerialService` and does not open a second serial device:

```text
--device-ir-artifact sensor.device.json \
--device-ir-i2c-map sensor:1:0x49 \
--i2c-allow 1:0x49 \
--device-ir-uart-map serial0 \
--serial-device /dev/ttyUSB0 \
--serial-baud 115200
```

The map IDs must match the artifact exactly. The I²C target must be present in
the exact I²C allowlist, and baud, data bits, parity, and stop bits must match
the UART declaration and configured serial service. The node attaches both
services to one persistent IR runner. Any declared startup control runs once
before the first sample; samples can then perform I²C operations and bounded
UART framed reads through the same interpreter.

`examples/device/i2c-uart-combined-sensor.device.json` exercises an I²C startup
write, an I²C sample read, and a UART sync-frame read using fake I²C and serial
services. Tests cover output units, history/metrics, missing/extra/wrong maps,
wrong UART ID, absent serial configuration, line mismatch, allowlist rejection,
and extra bus shapes. No physical I²C or UART hardware validation is claimed.
