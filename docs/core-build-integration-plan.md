# Ozma core features: assessment, build and integration plan

The original plan is preserved in the [plan archive](archive/plans/core-build-integration-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## C7 — release the SDK and update ozma.sh and ozma.dev

[Read this section in the archived plan](archive/plans/core-build-integration-plan.md#c7--release-the-sdk-and-update-ozmash-and-ozmadev).

## F1–F3 — Trace one session through the real entry point

Replay C1 and C4 with one target, then repeat through normal Setup. Carry graph
revision, resource incarnation, candidate, grant, session and presentation IDs
through separate records. Reuse this trace for C6 offline recovery. Keep payload
and raw input out of diagnostics.

Replace the target between preview and admission, drop an acceptance reply and
disconnect the observing client. Check that replacement requires a new review,
retries cannot create a second session and absent effects remain unknown. Record
graph refresh cost and time to observed frame and target action separately.
