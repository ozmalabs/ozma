# Replacing the Python node stack with Rust

The original plan is preserved in the [plan archive](archive/plans/rust-reconciliation-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## D4, P3, R3 — Qualify cutover per operation

Capture one synthetic session lifecycle, inventory refresh and restart on each
supported node profile. Replay identical inputs against the Python rollback
implementation and Rust candidate in isolation. Compare resulting state and
errors. Limit production comparisons to reads.

Interrupt upgrade before activation and after first start. Restore the prior
binary and compatible state, then verify reconnect and cleanup. Report package
size, startup time, steady memory and unsupported operations by profile. Keep the
operating Python controller on its separate migration schedule.
