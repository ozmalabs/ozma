# Device IR ADC and CAN examples

These fixtures demonstrate two additional execution surfaces in the common IR.
They are examples of the bounded operation model, not universal device
profiles.

## Operator-selected IIO ADC channel

[`examples/device/adc-input.device.json`](../examples/device/adc-input.device.json)
reads an operator-selected Linux IIO channel four times and emits the bounded
average as a raw analog value. It intentionally leaves physical scaling and
converter-specific metadata unknown until a concrete ADC, board, and channel
are selected.

```sh
cargo test -p ozma-device-ir --test adc_input
```

## Classic CAN telemetry

[`examples/device/can-telemetry.device.json`](../examples/device/can-telemetry.device.json)
receives an 8-byte classic CAN frame at identifier `0x180`, decodes bytes 0–1 as
an unsigned little-endian RPM count and byte 2 as signed Celsius, then emits
typed outputs. The application profile is an explicitly inferred example; it
is not a standard J1939 or universal vehicle signal mapping. The IR version and
node adapter support classic CAN frames only, up to 8 bytes.

```sh
cargo test -p ozma-device-ir --test can_telemetry
```

Both tests compile the definition, run the resulting artifact through the IR
interpreter, and check the exact bus request plus emitted values.
