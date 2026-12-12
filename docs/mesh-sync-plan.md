# Ozma Mesh Sync Architecture Plan

The original plan is preserved in the [plan archive](archive/plans/mesh-sync-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## S1–S2 — Avoid full-tree work on unchanged folders

The current scan sorts the recursive directory listing before using its per-file
stat cache. Benchmark unchanged, one-file edit and subtree rename at 1k, 10k and
100k entries. Compare a bounded dirty-directory queue with the existing full scan.
Retain periodic reconciliation and rebuild after watcher gaps.

Compare Merkle roots, causal versions, deletions and conflict copies after
reconnect. Interrupt hydration and revoke one peer. Require no partial publication
or further private metadata delivery. Record entries visited, bytes hashed, peak
memory and convergence time. Qualify pinned and following opens separately.
