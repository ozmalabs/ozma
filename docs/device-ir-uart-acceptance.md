# Device IR UART sensor binding

The generic node sensor provider can bind a one-UART external Device IR
artifact to the serial service selected by the operator. Example:

```sh
ozma-node \
  --expansion-sensor-type device-ir \
  --device-ir-artifact sensor.device.json \
  --device-ir-uart-map uart0 \
  --serial-device /dev/ttyUSB0 \
  --serial-baud 115200 --serial-data-bits 8 \
  --serial-parity none --serial-stop-bits 1
```

`--device-ir-uart-map` accepts only the artifact's logical bus ID. The physical
path remains exclusively selected by `--serial-device`, whose existing path
validation, line settings, bounded receive ring, and read/write limits apply.
The provider requires exactly one UART binding with the requested ID and
checks baud, data bits, parity, and stop bits against the configured
`SerialService` before accepting it. It does not open or discover another
serial path.

Every `uart_read` operation continues through the generic IR bus adapter. Its
requested byte count must fit the configured serial read limit and 64 KiB IR
ceiling; its timeout is between 1 ms and 10 seconds. The sensor provider
publishes only declared scalar sensor outputs. I²C, 1-Wire, ADC/IIO, and UART
maps are mutually exclusive in this sensor mode. Existing serial status and
console routes continue to use the same service.

Focused tests cover logical-ID selection, exact line-setting checks, reading
and publishing a UART sample, malformed/unsupported mappings, missing serial
configuration, and bounded receive timeout. These are fake-service tests; no
UART hardware validation is claimed. Device-specific sensor protocols and
their frame checksums belong in declarative artifacts and require their own
datasheet-backed acceptance evidence.
