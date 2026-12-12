# Network provider testability and support expansion plan

The original plan is preserved in the [plan archive](archive/plans/network-provider-testability-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## N2–N3 — Reuse the same provider cases at three evidence levels

Define one sanitized transcript per operation and expected graph projection. Run
it against deterministic fakes, then an isolated Linux topology, then a named
provider where approved. Retain unknown fields and distinguish absent,
unsupported, stale and denied results.

Inject partial pages, duplicate events, clock skew and a disconnect after apply.
Verify bounded retries and explicit uncertain outcomes. Count provider calls and
serialized bytes on initial load and unchanged refresh. Add incremental refresh
only after snapshot equivalence holds.
