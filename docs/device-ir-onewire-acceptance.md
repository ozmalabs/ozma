# Generic Device IR 1-Wire sensor acceptance

The generic `DeviceIrSensor` adapter can now run a validated artifact whose
only bus binding is 1-Wire and whose sample program reads one explicitly
configured ROM ID. This reuses the existing bounded kernel-sysfs provider and
publishes the artifact's validated scalar outputs through `/sensors`,
`/sensors/history`, and sensor metrics. The public identity includes the ROM
ID; the node omits `i2c_addr` for this sensor.

Enable the kernel sysfs reader and supply an artifact whose 1-Wire read uses
the exact same ROM:

```sh
ozma-node --expansion-sensor-type device-ir \
  --device-ir-artifact /etc/ozma/sensor.artifact.json \
  --onewire \
  --device-ir-onewire-rom-id 28-000000000001
```

`--onewire PATH` can point at an alternate sysfs root for staging. The artifact
must have exactly one 1-Wire bus binding and every `one_wire_read_temperature`
step must use the configured ROM. No directory scan is needed by the sensor
provider; the existing listing route remains separately bounded. Readings are
accepted only when the kernel reports a valid CRC and a temperature.

Verification: `cargo test -p ozma-node --lib one_wire --offline` passed 2
provider tests using a temporary sysfs fixture: a valid CRC reading reaches the
generic output/unit/history path, and a ROM mismatch is rejected before any
read. `cargo test -p ozma-node --bin ozma-node
device_ir_onewire_rom_binding_is_explicit_and_opt_in --offline` covers CLI
parsing, and `cargo check -p ozma-node --bin ozma-node --offline` checks startup
wiring. No physical 1-Wire device was available or tested.
