# Device IR and ESPHome execution plan for Luna workers

The original plan is preserved in the [plan archive](archive/plans/device-ir-esphome-execution-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## D2, I1 — Preserve identity across native and bridged observations

Map one sensor via the ESPHome bridge and a native Device IR fixture. Preserve
units, scale, precision, availability and provider identity. Link the observations
only when an explicit mapping establishes that they refer to the same physical
source.

Rename, reconnect and replace the source. Verify stable identity on rename, a new
incarnation on replacement and no action from retained stale state. Measure
duplicate events and update latency. Add one separately admitted reversible output
only after independent readback is available.
