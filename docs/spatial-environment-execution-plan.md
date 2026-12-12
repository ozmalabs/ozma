# Spatial Environment, Device Geometry, and Distributed Presentation — Execution Plan

The original plan is preserved in the [plan archive](archive/plans/spatial-environment-execution-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## P2, X1 — Measure the entire calibration chain

Choose a small measured layout with two emitters and one display. Record frame
IDs, units, transforms, calibration age and uncertainty. Compare projected
landmarks with physical observations before coordinating presentation.

Move one emitter, remove a transform and introduce clock drift. Bound alignment
error and inter-device skew against declared fixture tolerances. Suppress
unsupported placement and offer a local fallback. Recompute affected transforms
only and compare with a full rebuild.
