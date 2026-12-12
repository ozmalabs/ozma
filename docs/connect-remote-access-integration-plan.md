# Ozma Connect remote-access integration plan

The original plan is preserved in the [plan archive](archive/plans/connect-remote-access-integration-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## N1, R3 — Qualify transitions between local and remote access

Test local access with Connect absent, then one authorized remote session over a
direct path and one over a supported relay. Keep broker rendezvous, selected
carrier, consent and observed effects distinct. Use separate browser and native
candidate expectations.

Expire the preferred candidate, interrupt the chosen path and withdraw consent
during reconnect. Require a bounded retry, explicit residual when no eligible path
remains and cleanup of prior allocations. Measure time and bytes per attempt.
Repeat local startup with the hosted service unavailable.
