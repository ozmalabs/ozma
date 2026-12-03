# Device IR node-managed IIO control acceptance

External Device IR controls can read declared ADC bindings through the
allowlisted read-only IIO sysfs service. Bind every logical ADC ID explicitly:

```sh
ozma-node \
  --device-ir-artifact adc-controls.device.json \
  --device-ir-iio-map adc:iio:device0:voltage0 \
  --iio-allow iio:device0:voltage0 \
  --api-token "$OZMA_API_TOKEN"
```

Repeat `--device-ir-iio-map ID:DEVICE:CHANNEL` for each ADC bus in the
artifact. IDs must match the artifact's ADC logical IDs exactly; duplicates,
missing/extra IDs, and channels outside the exact `--iio-allow` list reject
before runtime initialization or sysfs access. Device and channel components
are normalized/validated by the existing IIO adapter, and all reads stay under
the configured IIO root. ADC operations retain their declared sample-count
bound and emit raw integer averages; this binding performs no scaling or
calibration.

`examples/device/adc-control-test.device.json` is an integration fixture. A
temporary fake sysfs channel exercises its declared control through the
bearer-protected service composition. CLI/map validation tests cover missing,
extra, duplicate, and disallowed mappings; the guard test confirms the route
is not exposed without bearer authorization. No physical ADC hardware
validation is claimed.
