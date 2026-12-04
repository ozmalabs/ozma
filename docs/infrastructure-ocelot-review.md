# Ocelot review: aperture, residuals, and evidence

**Source:** read-only review of the local `ozmalabs/ocelot` checkout at
`b7fda1c9`. Paths below refer to that revision. Experimental results are the
authors' reported findings; this review did not rerun their experiments.

Ozma already uses Ocelot's chosen, forced and negotiated frame model. The
strongest addition is a distinction between **what an observer could resolve**,
**what it inferred from that view**, and **what it is allowed to do about it**.
That distinction connects Ozma's concept catalog, profile reduction, device
state and intent assurance without requiring Ocelot's runtime.

| Ocelot source | Transfer to Ozma |
|---|---|
| `seeds/observer_aperture.json`; `PER_OBSERVER_APERTURE.md`; `SHAPEDECODE_NAME_APERTURE_SEMANTICS_V1_RESULTS_20261005.md` | A projection makes things indistinguishable **for a particular observer and purpose**. It does not turn hidden dimensions into wildcards. Ocelot found and fixed an empty-scope/full-view inversion. Ozma should explicitly test empty, omitted, invalid and redacted input; only a declared, authorized full scope can produce a full view. |
| `MINTING_AT_APERTURE.md` | A coarse observation can motivate a named, revisable hypothesis. It cannot manufacture a capability the plan needs. Attach observation aperture and evidence at creation and preserve them when forwarding. A finer observation can refine a hypothesis when the identity/link is established, or contradict it otherwise. Ocelot describes grain tagging as a proposed change, not a demonstrated end-to-end feature. |
| `seeds/aperture_frame.json`; `COGNITION_APERTURE_ADAPTER_CONTRACT.md` | Bind a view to observer, source epoch and dimensions. A bounded probe can resolve an actionable gap under separate authority, cost and expiry. Its temporary settings must be released on resolution, cancellation, timeout or epoch change. An unavailable result or unknown value of probing provides no positive evidence. |
| `seeds/goal_residuals.json`; `MEASURED_RESIDUAL_FILING_RESULTS.md` | Give a recurring gap a stable identity and lifecycle instead of emitting a fresh alert for every noisy sample. File by affected scope, requirement, cause and recovery condition; retain occurrence history. The historical Ocelot experiment also found that a naive checkpoint reload dropped evaluation rules, so replay must bind the rule/profile revision as well as the data. |
| `RESIDUAL_TO_COMPOSER_BRANCH_ISOLATION_V1_RESULTS_20261002.md`; `SUBSTRATE_PROVENANCE_BOUND_ADEQUACY_RECEIPT_V1_RESULTS_20261002.md` | Evaluate alternatives against a pinned snapshot or isolated model; return a proposal and its residuals rather than merging candidate mutations into authorized state. For independent verification, bind the evidence request and receipt to the exact candidate, scope and check. A declared observer ID is not an authenticated observer. The Ocelot studies used bounded, authored fixtures and did not qualify live provider application. |
| `SUBSTRATE_FEEDBACK_RESULT_PROVENANCE_AUDIT_20260928.md`; `RESIDUAL_TRIGGERED_RESYNTHESIS_V1_2_RESULTS_20261004.md` | Separate recomputing a verdict from saved inputs, reproducing the original execution, and proving today's outcome. At matched budget the reported residual-informed experiment did not improve held-out correctness in its small panel. Measure the effect of selective probing or re-resolution against a matched baseline before adopting it as a default. |

Research document paths in the table are under
`docs/research/engine_substrate/` in Ocelot.

## Proposed changes and acceptance

Use these as extensions to the [architecture review](infrastructure-architecture-review.md),
not as a separate planning lifecycle:

1. **Observation aperture travels with evidence.** Record source, scope,
   coverage, epoch, transformation and retained dimensions. A coarse result
   may be sufficient for one requirement and unknown for another. In an RF fan
   fixture, hearing a transmission can establish “RF activity observed” but
   cannot establish “fan at speed 3,” even after a collector relays the event.
   Test explicit empty and malformed scopes and confirm they never broaden the
   result. Two role labels that collapse in a projection remain distinct
   resource identities in the source graph.
2. **Residuals can request evidence, not authorize it.** Keep `unmet`,
   `conflicting`, `unsupported` and `unverified` distinguishable with their
   recourse. A requirement assessment can suggest a bounded readback or an
   independent observer. Check grant, capability, cost, side effects, expiry
   and source epoch before dispatch. Deduplicate repeated reports of the same
   open gap; close a resolved concern with qualifying evidence, while keeping
   its history. A lost or expired probe leaves the affected requirement unknown.
3. **Evaluation, verification and admission remain distinct.** Snapshot
   branches may emit typed alternatives, predicted effects and residuals;
   only explicitly retained results leave the branch, never active bindings or
   authorization changes. Test that simulated cutover leaves the live graph
   untouched and that a check for one candidate cannot be replayed as proof for
   a different attachment, authority epoch or occurrence. An independent check
   is useful where policy calls for it; it need not be a distinct service for
   every operation.

This fits a deterministic Ozma core. Ocelot can remain an optional intent
interpreter or proposal producer; Ozma's scoped evidence policies and owners
still determine whether a proposal is admissible and an outcome verified.
