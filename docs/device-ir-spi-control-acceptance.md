# Node-managed Device IR SPI controls

External control artifacts can bind every declared logical SPI bus to an exact
allowlisted Linux spidev node with repeatable
`--device-ir-spi-map ID:/dev/spidevX.Y` arguments. Each logical SPI ID must
appear exactly once; missing, extra, duplicate, malformed, and duplicate-path
mappings are rejected. Each path must also appear exactly in `--spi-allow`.
The control runtime validates these mappings before initialization and passes
them to `DeviceIrRuntime`; every transfer is checked again by the shared SPI
bus adapter before backend I/O.

Compile and enable the declarative fixture:

```sh
ozma-device-compile examples/device/spi-control-test.device.json \
  -o spi-control-test.artifact.json
ozma-node --device-ir-artifact spi-control-test.artifact.json \
  --device-ir-spi-map flash:/dev/spidev0.0 \
  --spi-allow /dev/spidev0.0
```

The artifact declares SPI mode 3 and 2 MHz in its bus definition. Its
`read_id` control sends `0x9f`, clocks three response bytes, and returns the
first byte as `manufacturer_id`; the operator mapping contains only the
logical ID and exact path. Use the existing guarded control endpoint:

```sh
curl -H 'Authorization: Bearer …' -H 'Content-Type: application/json' \
  -d '{}' http://node:7382/device-ir/spi-control-test/control/read_id
```

The node's existing bearer and write-scope guards remain in place. This slice
does not add raw SPI routes or device-specific node logic. Mode, max speed,
transfer contents, and output conversion remain in the artifact. The fake
backend control-service test confirms the selected path and mode/speed values
and checks the returned output. The map tests cover malformed, duplicate,
missing, extra, and non-allowlisted bindings. No physical SPI hardware run is
claimed.
