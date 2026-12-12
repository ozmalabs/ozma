# Remote Display UI IR v2 Upgrade Plan

The original plan is preserved in the [plan archive](archive/plans/remote-ui-ir-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## P1, F3 — Restore scenes and interaction independently

Publish two windows of the same application with distinct scroll positions. Bind
resources and input to the selected instance and scene revision. Move one window
between native and browser presentation while the source application stays
running.

Deliver revisions out of order and lose a resource. Require explicit
resynchronization, retained selection and rejection of stale interaction. Compare
full-frame and subtree updates for bandwidth and input-to-paint latency. Use video
fallback only with matching audience and control permissions.
