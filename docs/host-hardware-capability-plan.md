# Host hardware capability coverage plan

The original plan is preserved in the [plan archive](archive/plans/host-hardware-capability-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## D1, X1 — Qualify hardware inventory by field

Use one keyboard, one compound dock and one temperature source. Keep connector
geometry, device identity, host attachment and measured capabilities separate.
Retain source, unit, precision and observation age for each value.

Move the dock between ports, reconnect an identical model and remove telemetry
permission. Check for duplicate graph resources, stale descendants and fabricated
zero readings. Compare cold inventory with event-driven refresh using enumeration
count, latency and idle wakeups.
