# SDK implementation completion plan

The original plan is preserved in the [plan archive](archive/plans/sdk-implementation-completion-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## R1–R2 — Prove each consumer against two SDK revisions

Build the previous release and current gitlink in separate clean checkouts.
Inventory the runtime producer, consumer, fixture and generated binding for every
changed public operation. Start with native Setup and portable settings. Reuse
identical inputs across languages.

Compare decoded values, typed errors and unsupported cases. Include a missing
optional field, an incompatible revision and an old signed artifact. Require the
shipping client to pass with its supported server combinations. Cache generated
outputs by generator version and input digest.
