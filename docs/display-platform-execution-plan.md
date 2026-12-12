# Display Platform Execution Plan

The original plan is preserved in the [plan archive](archive/plans/display-platform-execution-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## P1, P4, W2 — Compare rendering and actions across clients

Use one signed Dashboard pack with text, a shared image, a live value and an
action. Replay the same revisions on the browser and native renderer. Compare
layout bounds, accessible labels, focus and admitted actions alongside image
differences.

Drop an intermediate delta, evict a font and reconnect. Require a bounded snapshot
recovery, stable widget identity and no duplicate action. Record resource cache
hits, bytes per revision, frame time and peak memory. Repeat on one constrained
display before claiming portability.
