# Device IR node-managed UART control acceptance

External control artifacts can use the existing node `SerialService` through
the guarded Device IR control route. Configure the serial service once, then
bind the artifact's sole UART logical bus:

```sh
ozma-node \
  --device-ir-artifact uart-control.device.json \
  --serial-device /dev/ttyUSB0 \
  --serial-baud 115200 \
  --device-ir-uart-map serial0 \
  --api-token "$OZMA_API_TOKEN"
```

The map accepts one logical ID and no physical path. It must exactly name the
artifact's only UART bus. The runtime checks that the configured service has
the artifact's baud, data bits, parity, and stop bits, then attaches that same
service before IR initialization. No second serial port is opened or
autoconfigured. Existing serial service limits and Device IR transfer, frame,
and timeout bounds apply. UART controls remain behind the node bearer guard.

`examples/device/uart-control-test.device.json` is an integration fixture. Its
`identify` control writes a two-byte command and scans a bounded response frame.
Node tests exercise the route using the fake serial backend and cover absent,
extra, or mismatched service bindings. The bearer-guard test covers the route
mounted through the controller compatibility router. These tests validate
the generic adapter path; no physical UART hardware validation is claimed.
