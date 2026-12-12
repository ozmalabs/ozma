# PagerDuty feature parity plan

The original plan is preserved in the [plan archive](archive/plans/incident-response-parity.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## I2, F5 — Close the direct-owner delivery loop

Bind one authenticated observation to the existing local incident store and one
authorized recipient. Use subject incarnation, observer and event identity to
deduplicate retries. Distinguish adapter acceptance, recipient delivery,
acknowledgement and resolution.

Lose the delivery reply, restart after enqueue and acknowledge during retry.
Verify bounded attempts, suppression after resolution and explicit uncertainty
when delivery cannot be confirmed. Record detection-to-notification latency and
duplicate count. Expand schedules and escalation only after this case passes.
