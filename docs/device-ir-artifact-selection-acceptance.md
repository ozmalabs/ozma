# Device IR artifact-first sensor selection

The node resolves one sensor artifact before selecting a bus adapter. Embedded
artifacts are selected by exact catalog `device_id` with
`--device-ir-device-id ID`; validated external artifacts use
`--device-ir-artifact PATH`. Do not provide both. The resolved artifact can
bind to the generic I²C, UART, IIO, or 1-Wire sensor adapter. Bus access remains
explicit and allowlisted; no bus scanning or model-name driver dispatch is
used for the resolved path.

## I²C

```sh
ozma-node --device-ir-device-id ina226 \
  --device-ir-i2c-map i2c:1:0x41 \
  --i2c-allow 1:0x41 \
  --device-ir-startup-control configure \
  --device-ir-startup-params '{"shunt_microohms":2000}'
```

`--device-ir-i2c-map ID:BUS[:ADDRESS]` binds the artifact's logical I²C ID to
a physical bus. ADDRESS is optional and overrides the artifact-declared target
only for that binding. The final target must have an exact `--i2c-allow
BUS:ADDRESS` entry; the generic bus adapter rechecks each transfer. Use either
this map or `--expansion-sensor-i2c-bus`, not both. Startup control names and
typed parameters are declared by the artifact and validated before provider
construction. The SCD40 generic selector uses the same interface:

```sh
ozma-node --device-ir-device-id scd40 \
  --expansion-sensor-i2c-bus 1 --i2c-allow 1:0x62 \
  --device-ir-startup-control start_periodic_measurement \
  --device-ir-startup-params '{}'
```

## Other bus bindings

External and embedded artifacts share the same explicit adapter flags:

- UART: `--device-ir-uart-map LOGICAL_ID --serial-device PATH`.
- IIO: `--device-ir-iio-map ID:DEVICE:CHANNEL` plus exact `--iio-allow DEVICE:CHANNEL`.
- 1-Wire: `--onewire --device-ir-onewire-rom-id ROM_ID`.

Each adapter verifies that its binding matches the artifact before it is
registered. A sensor artifact must use one supported bus binding for this
provider path.

## Deprecated aliases and compatibility

`--expansion-sensor-type` remains accepted as a deprecated alias for embedded
catalog entries. The old SHT31 default is preserved when an I²C sensor bus or
map is configured without an explicit selector. The old
`--expansion-sensor-type device-ir --device-ir-artifact PATH` invocation remains
valid. Model-specific address and shunt options translate to the same resolved
artifact, binding, and declared startup-control parameters. Generic callers
can use the catalog ID and explicit generic startup options instead. An external control-only artifact with no declared sensor outputs and no sensor
selector remains available to the existing control runtime through its I²C map.
Conflicting selectors, conflicting bus bindings, invalid aliases, malformed
maps, and model flags applied to the wrong artifact are rejected.

## Validation

Focused node tests cover exact catalog selection and alias parity, external
artifact compatibility, ambiguous and invalid selectors, map parsing and
address override resolution, alias-to-control parameter translation, and the
existing provider's exact allowlist rejection. They use compiled example
artifacts and mock bus state; no live sensor hardware validation is claimed.
