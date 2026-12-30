# A — Who can change what?

Proposed decision rules for sharing Ozma state. Use the SDK's [control and receipt model](../../sdk/spec/prose/core/control.md) and [intent planning](../../sdk/spec/prose/core/intent-planning.md). A Matrix-style replicated history is useful for catching up on permitted facts. Resolving concurrent history cannot decide who may inject the next key.

| State or operation | Authority and consistency boundary | During partition / recovery |
| --- | --- | --- |
| Inventory, capabilities, presence, telemetry | Each provider owns its scoped observations. Keep source, revision, observation time and freshness limit. Merge distinct sources by identity; surface disagreement. | Mark stale or unknown; expire presence. Silence cannot prove deletion or availability. |
| Intent, preferences, workspace layout | Author owns intent; workspace host serializes shared scene commits against a base revision. Personal view changes stay local. | Queue drafts; revalidate and explicitly rebase conflicts. Replaying layout cannot start capture. |
| Grants, consent, membership, revocation | Each issuer serializes its controls and dependent revisions. Require every applicable approval; denial wins. Target enforces the intersection. | No new admission with missing evidence. Stop at local denial or freshness/lease deadline, whichever comes first. Never merge grants by union. |
| Session, capacity, focus, input ownership | Target serializes admission and role changes with use. A route selection expresses intent; USB stays attached. | Release held input on loss of control. Rejoin through current admission; drop old input. |
| Power, automation, clipboard transfer, other external effects | Executing endpoint checks the exact operation and records its outcome. Serialize conflicting writes per resource. | For an ambiguous timeout reconcile with the executor before retry. Never replay an input report or toggle from history. |
| Media, live input, audit and feedback | Producers own live samples; each enforcer or observer owns its evidence. Preserve attributable receipts with separate read controls. | Drop late samples; retain permitted evidence under retention policy. Missing evidence leaves the effect unknown. |

## Admission and effect boundary

1. Bind a proposed operation to issuer, principal, operation ID, exact target/route, request digest, approved candidate, dependency revisions and deadline. Recheck at dispatch. Scope object IDs to their issuer and lifetime; wall clocks cannot order concurrent writers.
2. For retryable commands persist the operation key and digest before dispatch. Same key and digest returns the recorded status under current read authority; different digest conflicts. A crash after dispatch leaves an uncertain result until reconciled. If the executor cannot deduplicate or observe the result, require operator review before repeating.
3. Report denied, pending, admitted, dispatched and observed outcomes separately. Verify only with fresh, trusted evidence for each required effect tied to the admitted session and candidate. An accepted input submission or streaming session alone leaves application response unverified.

**Existing boundary.** [Setup and feedback](../core-plan-contract-c1.md) describe candidate checks, residuals and observer limitations. [Session lifecycle](../../ozma-session/src/lib.rs) already gates consent and control; `apply_input` checks authority and submits under one lock. Preserve that boundary for external grants. The operation ledger, cross-authority freshness checks and shared projection rules above are requirements for new paths.

**Qualification.** Race two claims and a revocation against submission: only the current owner can submit before the cutoff, none afterward. Crash between executor acceptance and receipt: recovery reports uncertainty without a second effect. Replay an old approval and a newer layout after denial: neither restores access. Test stale, mismatched and missing observer evidence; none may verify the effect.
