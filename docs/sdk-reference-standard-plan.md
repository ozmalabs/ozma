# Plan: one Ozma reference standard in the SDK

The original plan is preserved in the [plan archive](archive/plans/sdk-reference-standard-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## Published reference

[Read this section in the archived plan](archive/plans/sdk-reference-standard-plan.md#published-reference).

## R1, F1, F4 — Publish a reproducible contract inventory

Generate one entry per profile with SDK commit, tag when exact, schema and vector
hashes, consumer path, authority owner and strongest demonstrated evidence.
Distinguish unavailable files from unimplemented providers. Keep portable
definitions in the SDK.

Use the runtime and OzmaOS portable-app pins as the first comparison. Exercise
changed bytes with equivalent semantics and unchanged version labels with
divergent schemas. Require reviewed compatibility results for each affected
operation before release.
