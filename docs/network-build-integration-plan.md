# Network features: assessment, build and integration plan

The original plan is preserved in the [plan archive](archive/plans/network-build-integration-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## N2–N3 — Advance from inventory to one reversible change

Project one approved Linux topology into Network IR and compare it with the live
scoped inventory. Repeat independently on RouterOS. Attach timestamps, source
identity and gaps to each link. Do not infer forwarding from configured adjacency.

In a disposable lab, preview one reversible change against a known revision.
Insert external drift and require a new preview. Lose the apply reply, inspect
state before retry and verify rollback with independent reachability and
configuration checks. Record convergence time and journal size.
