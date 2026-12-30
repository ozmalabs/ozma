# Integration directory

Evidence is scoped to each row. Source and test links identify what to inspect
in this checkout; only the coverage row exercises the [read profile](profile.md).

| Integration and owner in tree | Interface and prerequisites | Evidence and limits |
| --- | --- | --- |
| [LIS3DH accelerometer](../../../ozma-node/src/device_ir_sensor.rs) · Rust node | [Device IR definition](../../../examples/device/lis3dh.device.json), generic I²C sensor, exact bus/address allowlist; reads XYZ in mg | [Transcript tests](../../../ozma-device-ir/tests/lis3dh.rs) and [node acceptance commands](../../../sdk/spec/prose/device-ir-lis3dh-acceptance.md) cover identity, scaling and wrong address. No hardware qualification claimed. |
| [FFmpeg inventory](../../../controller/routing/ffmpeg_provider.py) · Python controller | Local tool capability listings; depends on selected binaries and build | [Inventory tests](../../../tests/unit/test_routing/test_ffmpeg_provider.py) cover overrides, parsing and unavailable listings. Inventory alone cannot establish a working media route. |
| [Vacuum coverage producer](../../../examples/provider-interop/provider.mjs) and [consumer](../../../examples/provider-interop/consumer.py) · examples | Local draft 1, `cleaning-status` `draft-2`; Node.js and Python, authorized fixture read | [Exchange tests](../../../examples/provider-interop/test_interop.py) exercise SDK reports, binding errors and typed outcomes. Offline only. |

To add or update a row, link the owning implementation, exact interface or revision,
dependencies and permissions, reproducible checks and known gaps. State which
[stage](maturity.md) the evidence supports for any profile claim. Mark stale or
retired integrations with the last verified revision and replacement path.
