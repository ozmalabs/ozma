# Node Component Distribution Plan

The original plan is preserved in the [plan archive](archive/plans/node-component-distribution-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## D4, R3 — Exercise interrupted activation and rollback

Build a small signed component and a compatible update. Stage by digest, validate
the runtime ABI and dependencies, then activate on one disposable node. Keep the
previous version available until the updated service passes an independent health
check.

Interrupt download, exhaust staging space, restart during activation and fail the
health check. Reconcile the journal against the active version before retrying.
Demonstrate exactly one active instance and recovery offline under the declared
trust policy. Measure bytes reused, disk high-water mark and downtime.
