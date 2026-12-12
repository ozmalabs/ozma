# Ozma Device IR: Build Plan

The original plan is preserved in the [plan archive](archive/plans/device-ir-build-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## Design constraints

[Read this section in the archived plan](archive/plans/device-ir-build-plan.md#design-constraints).

## 1. IR v1 model and structural validation — complete

[Read this section in the archived plan](archive/plans/device-ir-build-plan.md#1-ir-v1-model-and-structural-validation--complete).

## D1–D2 — Bound execution from descriptor to physical observation

Choose one signed Device IR package and one read-only ADC channel. Link descriptor
digest, connector, board revision, bus binding and sample timestamp. Run
structural validation, resource budgeting and transcript replay before the named
BeagleBone fixture.

Reject unsupported revisions and oversized schedules before device access.
Disconnect mid-sample and require an unavailable observation. Compare measured
values with a reference instrument and record tolerance, jitter, memory and bus
duty cycle. Keep firmware update evidence separate.
