# Software source management and inventory plan

The original plan is preserved in the [plan archive](archive/plans/software-source-management-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## D3, W1 — Make inventory refresh cheap and reversible

Start with one operating-system package source and one application catalog.
Preserve native IDs, versions, install scope and provenance. Reconcile the same
installation across sources without merging unrelated packages that share a name.

Compare cold enumeration, cached refresh and a single-package change. Record
provider calls, elapsed time and stale rows after removal. On a disposable host
preview an approved update, simulate concurrent change and verify refusal or exact
readback. Declare unsupported rollback before admission.
