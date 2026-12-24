# F1–F12: attribution, ownership, mmap store, virtualized host and restore

This phase moves the long-session investigation from whole-CLI measurements to
owned, inspectable components. It does not modify Claude Code, GitHub Copilot,
any installed CLI, user session, production router or server API. Results below
are local Linux experiments on Node 20.5.1 and Bun 1.5.0. The synthetic model
endpoint returns deterministic generated replies over loopback; no real model
inference or credential is involved.

## What was built

| Task | Component | Role |
|---|---|---|
| F1, F7 | [Attribution](attribution/README.md) | Separate retained bytes by representation; measure allocation amplification |
| F2 | [Ownership extractor and classifier](ownership/README.md) | Conservative owner/lifetime/reconstructibility analysis over a session value graph |
| F3, F4 | [Session store](session_store/README.md) | Rust append/framed transcripts, read-only mmap, borrowed UTF-8 slices, lazy message decoding, durable checkpoints |
| F5, F6 | [Virtualized presentation host](presentation/README.md) | Visible-viewport rendering, byte-cap LRUs, incremental layout, bounded read-ahead |
| F8 | [Shared immutable resources](shared_private/README.md) | Read-only file mappings shared between processes with private session state |
| F9 | [Restore semantics](restore/README.md) | Atomic snapshots, permissions, pending-operation reconciliation, deduplication, no automatic replay |
| F10 | [Memory-budget planner](ownership/README.md) | Deterministic representation/eviction choices under resident and PSS budgets |
| F11, F12 | [Integrated qualification](integration/README.md) | Loopback long workers, native mmap host variant, full viewport sweeps, 1/4/8 concurrency, budgets, resume |

Six DeepSeek V4.1 Flash agents implemented the components and a seventh built
the integration harness; lint fixes, independent checks and explicit budget
qualification were rerun locally after agent completion.

## F1/F7: where long-session memory goes

Each case is a separate Node or Bun process retaining 651 turns of generated
1,000-line code responses (~32.17 MiB). Values are post-GC live heap / PSS in
MiB at turn 650 (from [attribution/report.json](attribution/report.json)):

| Representation | Node heap | Node PSS | Bun heap | Bun PSS |
|---|---:|---:|---:|---:|
| Raw strings | 35.31 | 107.49 | 33.21 | 75.28 |
| Parsed message objects | 35.58 | 107.89 | 33.49 | 85.58 |
| Highlight token arrays | 669.90 | 755.97 | 633.30 | 801.81 |
| Wrapped layout rows | 101.68 | 185.87 | 98.01 | 163.54 |
| Bounded viewport only | 3.17 | 59.35 | 1.06 | 36.01 |

Every case matched the independent reference transcript digest over 6,510
per-turn checks. Retained allocation amplification around 1 MiB payloads:
code-block token arrays ~21.7× Node / ~20.8× Bun; plain-text tokens ~24.9× /
~23.1×; tool-result JSON parsed objects ~3.47× / ~1.89×; raw strings vary by
encoding/body. Token/layout materialization is the dominant growth source in
this owned JS model. This is an attribution of the owned host; the real CLIs
were only measured externally in the preceding phase.

## F3/F4: Rust mmap transcript store

The store uses a 64-byte checked header, 64-byte record headers with payload
SHA-256, and an 80-byte atomic checkpoint; messages are borrowed directly from
the mapping in Rust, and N-API copies only one requested string to JS.

650 messages × 52,000 bytes produced a 33,841,664-byte transcript (32.274 MiB).
Node mapped it in 47.51 ms and Bun in 46.56 ms. Reading 480 messages (24.96 MB)
took 5.54 ms Node / 10.38 ms Bun; PSS increased from 45.39 / 48.11 MiB after
mapping to 57.14 / 74.02 MiB after those JS string reads. Durable creation
took 6,409.60 ms Node / 6,148.82 ms Bun because each append includes fsync and
checkpoint replacement. The store passed 8 Rust tests and 9 JS integration
checks in each runtime (invalid UTF-8 is rejected lazily; truncated tails
recover; corrupt checkpoints and stale handles are rejected).

## F2/F10: ownership and memory-budget policy

The [representative graph](ownership/graph.json) has 22 nodes and all six
classes: 3 durable, 2 visible, 3 resident/protected (including credential and
pending operation), 5 shared, 7 reconstructible, and 2 private scratch nodes.
It is grounded in the measured 650-turn Claude terminal evidence: transcript
resident bytes equal the sum of recorded response bytes (33,728,400 B), shared
file-backed PSS is the measured 131,824,640 B, and total PSS sums to the last
turn's measured 288,775,168 B. `latency_ms` and representation alternatives
are explicit representative policy inputs, not a heap-heap trace.

Rust rejects ambiguous ownership, alias shared mutations, reconstructibility
cycles, pending operations marked evictable, stale measurements and stale
digests. Representative plans (all preserve durable/visible/credential/pending
state; only reconstructible nodes may be recomputed):

| Sessions | Budget | Baseline resident | Planned resident | Added latency | Changes |
|---:|---:|---:|---:|---:|---|
| 1 | 300 MB | 288,775,168 B | 288,775,168 B | 0 ms | none |
| 1 | 250 MB | 288,775,168 B | 235,500,592 B | 253.703 ms | 4 compressed, 1 mapped, 1 recompute |
| 4 | 800 MB | 1,155,100,672 B | 722,899,639 B | 0 ms | 5 shared |
| 4 | 500 MB | 1,155,100,672 B | 450,186,307 B | 345.126 ms | 5 shared, 4 compressed, 1 mapped, 2 recompute |
| 8 | 1.4 GB | 2,310,201,344 B | 1,301,732,267 B | 0 ms | 5 shared |
| 8 | 900 MB | 2,310,201,344 B | 875,535,659 B | 253.703 ms | 5 shared, 4 compressed, 1 mapped, 1 recompute |

Infeasible budgets reject; the policy is a deterministic greedy byte/PSS
reduction, not an optimal multiple-choice solver. 9 Rust integration tests and
5 Python extractor tests pass.

## F5/F6: virtualized presentation host

The owned host reads a 650-turn, 1,000-line transcript from disk behind a
byte-offset index and parses/layouts only the visible viewport plus 16 lines of
read-ahead. Four explicit LRUs cap tokens/layout/wrapped/rendered at 128 KiB
each (524,288-byte aggregate); a turn-record cache is capped at 256 KiB.

| Runtime/host | Final PSS | Final RSS | Live heap | Append total | Scroll median |
|---|---:|---:|---:|---:|---:|
| Node baseline | 2,533.7 MiB | 2,614,328 KiB | 2,415.0 MiB | 5,134.9 ms | 0.025 ms |
| Node optimized | **71.6 MiB** | 93,112 KiB | 5.51 MiB | 243.8 ms | 0.453 ms |
| Bun baseline | 3,887.6 MiB | 3,983,228 KiB | 3,442.7 MiB | 4,054.6 ms | 0.023 ms |
| Bun optimized | **51.9 MiB** | 55,456 KiB | 2.79 MiB | 150.4 ms | 0.448 ms |

All 8 growth checkpoints and final sweeps had byte-identical viewport digests
and line metrics against the independent reference. Optimized parsed 4,110
logical lines versus 651,598 document lines; Node cache peak was 523,888 bytes
against the 524,288-byte cap (Bun run reported 523,676 bytes peak in growth),
with per-cache peaks at 131,072 bytes and turn-cache peak 209,196 ≤ 262,144.
Integration runs observed 524,190–524,198-byte peaks against the same cap.
Scrolling is ~0.45 ms because work moved lazily; it remains below a 16.7 ms
frame budget. 9 tests pass in each runtime; corruption and edge cases are
negative controls.

## F8: shared immutable resource mappings

An owned Rust N-API addon maps a checksummed 16 MiB resource read-only and
provides bounded borrow/read views; mutable session values remain private
native boxes and JS state. With 1, 4 and 8 concurrent processes:

| Processes | Shared mapping total PSS | Private copies total PSS | Saving |
|---:|---:|---:|---:|
| 1 | 16,384 KiB | 16,384 KiB | 0% |
| 4 | 16,384 KiB | 65,536 KiB | 75.0% |
| 8 | 16,384 KiB | 131,072 KiB | 87.5% |

Mapping RSS was always N × 16,384 KiB; anonymous PSS was ~24.7 MiB per Node
process and ~29.1 MiB per Bun process in both arms, showing that sharing helps
only immutable file-backed resources, not private heaps. Runtime checksum
drift, writable inputs, bad views and wrong native types were rejected; a
write fault through the read-only mapping was killed by the OS (expected).
Every worker's private state was isolated; 85 checks per runtime pass.

## F9: safe checkpoint and restore

The independent restore engine produced **119/119** reference scenarios and
**1,225** checks with 0 failures. Snapshot files carry version, generation and
SHA-256 and are replaced atomically (temp + fsync + rename + parent fsync).
Adversarial snapshots (truncated, corrupt, unknown schema, duplicate IDs,
stale epoch) are rejected atomically. Restore never replays `sent` or
`committed` side effects: completed matching results deduplicate retries;
`sent` requires an external reconciliation outcome (matching commit adopts;
absent aborts); `prepared` requires cancellation or fresh explicit
authorization; stale permission epochs require reapproval. Pending config and
credentials are redacted from audit/log output. 5 integration tests plus the
Python reference matrix test pass in `cargo test`.

## F11/F12: integrated long-context qualification

The [integration harness](integration/README.md) runs 650 turns × 1,000 lines
(including 52,082-byte final replies) through a loopback deterministic model
endpoint and three compatible hosts: eager baseline, disk-optimized virtual
host, and native Rust-mmap-backed virtual host. Rows = 40, columns = 120.

### Complete output checks

- 651,598 global lines and 16,290 viewports (step 40 rows), all compared.
- Mismatches: **0** in Node and Bun for baseline, optimized, native and the
  independent reference.
- Independent digest `db9747641248ead…` matched across all four in both
  runtimes; final reply salt/SHA exact (52,082 bytes, 1,000 generated code
  lines, 1,003 assistant lines).
- Every one of 650 append steps checked its tail viewport.

### Single-process results (650 turns)

| Runtime/host | Final PSS KiB | RSS KiB | Heap MiB | Wall ms | Append ms | Sweep ms |
|---|---:|---:|---:|---:|---:|---:|
| Node baseline | 2,765,739 | 2,787,964 | 1,104.57 | 24,552 | 8,913 | 449.8 |
| Node optimized | **96,266** | 118,468 | 8.43 | 13,628 | 203 | 6,253 |
| Node native | 139,877 | 162,132 | 8.34 | 43,992 | 30,126 | 6,315 |
| Bun baseline | 4,202,611 | 4,205,168 | 1,050.70 | 13,567 | 4,790 | 874.6 |
| Bun optimized | **79,945** | 82,460 | 4.49 | 12,673 | 121 | 6,208 |
| Bun native | 116,924 | 119,476 | 3.82 | 18,611 | 6,333 | 5,967 |

Reductions versus baseline: Node optimized PSS **96.52%**, RSS 95.75%, live
heap 99.24%; Bun optimized PSS **98.10%**, RSS 98.04%, heap 99.57%. The native
host reaches 94.94% / 97.22% PSS reduction but is slower and uses more PSS than
the optimized host here because each append durably fsyncs/checkpoints and the
mmap file pages and addon mappings appear in PSS. The fastest overall append is
optimized disk host; native still gives durable persisted checkpoints and a
fresh-process reopen path.

### Concurrency (aggregate final PSS, KiB)

| Runtime/host | 1 worker | 4 workers | 8 workers |
|---|---:|---:|---:|
| Node baseline | 2,765,739 | 11,177,200 | 22,320,071 |
| Node optimized | 96,266 | 389,826 | **823,153** |
| Node native | 139,877 | 519,399 | 1,026,776 |
| Bun baseline | 4,202,611 | 17,224,165 | skipped_resource_limit |
| Bun optimized | 79,945 | 222,795 | **414,503** |
| Bun native | 116,924 | 354,349 | 669,053 |

Every non-skipped arm passed unique-session/private-marker isolation, cache
caps, complete sweeps against its independent reference, exact aggregate
sums and no lingering children. Bun baseline 8 was gated off to avoid OOM
(3.9 GiB × 8 + 8 GiB headroom > 34.19 GiB available); Bun baseline 4's sampled
peak was 31.2 GiB while its final aggregate was 17.2 GiB. Node baseline 8
completed at 21.8 GiB PSS, illustrating the resource gate. First pass timed out
on Bun baseline 4 before report; the rerun reused completed worker records
(flagged in report) and freshly ran the missing arm and resume checks. Worker
results are single runs, not medians.

### Explicit budgets and selection

Using a 192 MiB per-session PSS budget and 1,024 MiB budget for eight sessions
([budgets.json](integration/budgets.json)): all optimized and native arms pass
both budgets (8-session PSS: Node optimized 803.9 MiB, Node native 1002.7 MiB,
Bun optimized 404.8 MiB, Bun native 653.4 MiB); baselines fail the per-session
budget, Node baseline 8 fails the group budget, and Bun baseline 8 was not
safe to launch. The budget-aware selection chooses **optimized** for both Node
and Bun (lowest PSS among feasible arms). The Rust ownership planner separately
shows the same principle for the representative graph: sharing/compression/
recompute reduce scaled resident memory within declared budgets while
preserving durable and pending state.

### Native reopen and corruption rejection

Fresh-process Node and Bun reopen of the persistent native store performed
zero record reads on open, then matched the full 651,598-line/16,290-viewport
digest (`013508a858f9c66f…`), verified all 650 stored records byte-exact, and
retained all 50 recent end markers. All 6 corruption checks were rejected
(payload flip, checkpoint digest flip, header magic, truncated tail, corrupt
sidecar, missing sidecar).

## Verification and limits

- Ruff checks passed for all `acquire/` Python; `cargo fmt`, offline Clippy
  `-D warnings`, and tests passed for all Rust crates (session_store 8,
  restore 6, ownership 9, shared_private 6, plus earlier crates).
- Attribution 9 tests, ownership extractor 5 tests, presentation 9 tests each
  runtime, session_store 9 checks each runtime, shared_private 85 checks each
  runtime, integration 109 lint/report checks, explicit budgets 41 checks.
- **Scope limits:** synthetic loopback model replies, not real inference;
  owned hosts, not installed Claude Code/Copilot; single samples for most
  timings; native durable append intentionally pays fsync cost; no automatic
  recycling, production eviction, or session checkpointing was enabled; the
  restore engine is an independent semantics implementation, not wired into
  proprietary CLIs. Real CLI memory observations from the preceding phase
  remain separate evidence (~1,009 MiB Copilot peak and 477 MiB reclaimed on a
  650-turn resume).

## Reproduction

From the workspace root, prepare the tools used by the parent benchmark:
`D` as a disposable scratch directory, `CC` as the pinned Claude executable,
`E=ozagia/web/node_modules/.bin/esbuild`, and `BUN` as the Bun 1.5.0 binary.
The session-store addon must be built first.

```sh
A=ozma/scripts/intent_pilot/claude_bench/acquire
PY=ozagia/.venv/bin/python
(cd "$A/session_store" && ./build.sh && node test.cjs && "$BUN" test.cjs)
python3 "$A/attribution/run.py"
python3 "$A/attribution/lint.py"
(cd "$A/presentation" && node --expose-gc test.mjs && "$BUN" --expose-gc test.mjs && python3 lint.py)
python3 "$A/shared_private/run.py"
python3 "$A/shared_private/lint.py"
(cd "$A/ownership" && cargo test --offline && python3 test_extractor.py)
(cd "$A/restore" && cargo test --offline)
python3 "$A/ownership/make_report.py"
node "$A/integration/run_suite.mjs" --turns 650 --lines 1000 --rows 40 --cols 120
python3 "$A/integration/budgets.py"
python3 "$A/integration/lint.py"
```

Each component README records build prerequisites, raw-result formats and
negative controls. The full integration run is intentionally resource-gated;
do not run the eager baseline 8-way arm unless available memory allows the
reported safety margin.
