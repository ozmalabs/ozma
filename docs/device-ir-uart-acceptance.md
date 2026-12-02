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

`uart_read_frame` adds bounded generic resynchronization for protocols with a
fixed sync prefix and fixed frame length. It scans from the operator-mapped
serial cursor, handles overlapping prefix bytes, returns the prefix plus
exactly the declared frame length, and advances past the captured frame.
`max_scan_bytes` bounds leading bytes discarded before the prefix and must be
at least one byte. A missing prefix advances the cursor by the scan budget. A
timeout advances past bytes observed, preventing
later samples from repeating stale partial input. The combined scan and frame
budget must fit both the IR transfer limit and configured serial read limit;
timeout remains capped at 10 seconds. This operation only aligns/captures the
frame: the artifact must still assert protocol fields and checksum.

The operation is motivated by Plantower PMSA003 active UART frames (`42 4D`,
32 bytes), where an unsolicited stream can begin between frame boundaries.
No PMSA003 artifact or hardware validation is claimed; the sensor needs its
own source-backed acceptance evidence.
