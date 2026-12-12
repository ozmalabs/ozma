# Home Assistant mesh coverage plan

The original plan is preserved in the [plan archive](archive/plans/home-assistant-mesh-coverage.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## I1, F5 — Prove one observation and one reversible scene

Choose an allowlisted entity with stable registry identity. Persist one update,
change its display name and reconnect through a scoped subscription. Keep the
source observation and inferred state distinct. Compare incremental events with a
fresh snapshot.

Replay a retained MQTT message, duplicate an event and withdraw access. Confirm no
stale actuation or out-of-scope history. In an approved fixture execute one
reversible scene with independent state readback and restore. Track subscription
count, resync cost and event-to-observation latency.
