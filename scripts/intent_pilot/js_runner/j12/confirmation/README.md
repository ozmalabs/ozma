# J12 confirmation — same-snapshot totals/breakdown, reversed static runs

Scope: `j12/confirmation/` only. No sibling files were edited and no commits
were made. The original read-only pins are recorded in
`results/pins_before.json` and verified before and after the runs: the
`../sustained/sustained.py` harness, `../../session/newer/pty_engine24.py`,
the existing strict `../timeline` Rust gate source/binary and historical
timeline audits, and the prior `../long_static` reports. No historical result
was rewritten; the runner writes only under `j12/confirmation/results/`.

Label: `independent_static_confirmation_same_snapshot_hgp50_mss8_then_default`

## Predeclared plan (no reroll)

`plan.json` was frozen before either arm ran:
`sha256 c4c78b5506b8ea889fc3664f6e27eb1868d169cb6148bf59ae86ad6de31c35c9`.
Both arms are predeclared and included, in sequential reversed order:

1. `hgp50_mss8` — `--heap-growing-percent=50 --max-semi-space-size=8`
2. `default` — no extra Node options

Each arm is 650 turns × 1,000 lines, 1,000,000 prompt tokens / 32,000 output
tokens, 4,500 s cap, 10-turn checkpoints, separate `unshare -Urn`
loopback-only namespace, disposable home/work directory, session-only folder
confirmation, no credentials or tool grants, synthetic Anthropic loopback
model, no forced full GC. No reroll or additional arm was run.

## Same-snapshot memory fix

The earlier timeline audits were invalid because startup/checkpoint tree
totals and the corresponding process breakdown were sampled separately and
could differ by 1 KiB. This runner reuses `../sustained/sustained.py` read-only
in process (bytecode writes disabled) and installs in-memory hooks only:

- `whole_tree_memory(proc)` takes **one** per-process `smaps_rollup` reading
  and derives tree totals from those exact process entries, keeping the
  pending snapshot with a generation id and UTC/monotonic capture timestamps.
- `process_breakdown(proc)` consumes the pending snapshot at most once and
  returns its exact entries; it refuses missing, already-consumed or
  pid-mismatched snapshots (no stale hook reuse). Totals are recomputed from
  the returned entries and must match.
- Baseline (`generation 1`) and all 65 checkpoints (`generations 11, 21, …,
  651`) receive matching totals and breakdowns from the same reading; each
  checkpoint also matches its row's sampled totals.

Both arms: `651` whole-tree calls, `66` breakdown calls, all baseline/
checkpoint totals equal breakdown sums, all checkpoint totals equal their
rows, `no_stale_snapshot_reuse: true`, ordered timestamps, max breakdown age
`0.067 s` (hgp50_mss8) and `0.116 s` (default), `all_ok: true`. Full hook
evidence is in `results/memory_hook_hgp50_mss8.json` and
`results/memory_hook_default.json`.

## Run results

Both 650-turn arms completed with `650/650` markers, `651` provider requests/
responses (650 completions + 1 compaction extra at turn 62), `0` missing
markers, `0` fixture issues, clean `/exit` exit `0` no signal, clean
disposable workspace, no grants/credentials, loopback-only network, unchanged
package/engine/helper pins, and `completion_checks: {ok: true, errors: []}`.

| Metric (timeline-recomputed) | `hgp50_mss8` (run 1) | `default` (run 2) | hgp50 vs default |
| --- | ---: | ---: | ---: |
| Sampled peak tree PSS (KiB) | 1,698,203 | 2,808,478 | −1,110,275 (−39.53%) |
| Sampled peak PSS anonymous (KiB) | 1,609,080 | 2,719,580 | −1,110,500 (−40.83%) |
| Sampled peak PSS file (KiB) | 89,218 | 88,925 | +293 (+0.33%) |
| Sampled peak tree RSS (KiB) | 1,745,256 | 2,855,208 | −1,109,952 (−38.87%) |
| Last-turn PSS (KiB) | 1,686,822 | 2,808,478 | −1,121,656 (−39.94%) |
| Total elapsed (s) | 1,080.698 | 1,054.165 | +26.533 (+2.52%) |
| Baseline tree PSS (KiB) | 288,422 | 321,515 | — |
| Sampled PSS integral (KiB·s) | 1,341,655,376.930 | 2,033,185,273.429 | — |

Child flag checks: preflight observed both `npm-loader.js` and `index.js`
carrying the candidate options; in each long arm all `66/66` breakdown
samples had loader and app child with the expected option set
(`child_inherited_options: true`; default expects the empty set). Compaction
and truncation accounting per arm: 1 `session.compaction_start`, 1
`session.compaction_complete` (2 compaction events), **513 separate
`session.truncation` events**, 1 extra compaction provider request, 0
unaccounted extra requests, 6 request-byte drops.

## Strict timeline audit outcome (no gate changes)

The existing `../timeline/target/release/ozma-j12-timeline` binary was run
unchanged on the two new reports in execution order
(`confirmation_hgp50_mss8.json` base, then `confirmation_default.json`).

- **Each new report individually validates:** `confirmation_hgp50_mss8.json`
  status `valid`, `complete: true`, `valid: true`, `checks_ok: true`,
  `mismatches: []`, `missing_checks: []`; `confirmation_default.json` the same.
  Every check group passes, including `memory_samples` (recomputed peaks and
  baseline/checkpoint totals-versus-breakdown sums), source identity, markers,
  timeline delivery, compaction/truncations, accounting, exit/integrity,
  segments, sampled PSS integral and post-200 growth.
- **The paired comparison is invalid** (`top-level status: "invalid"`,
  `complete: true`, `valid: false`, exit `1`, `wins_claimed: false`,
  `winner: null`). The strict matched gate records exactly three findings:
  1. `matched.same_turn: turn 601 request_bytes baseline 3882731 != comparison 3937876`
  2. `matched.timeline: entry 602 differs between reports`
  3. `matched.compaction: request-byte drop events differ between reports`

Cause: a single one-turn truncation timing shift. In `hgp50_mss8` the sixth
request-byte drop (54,902 bytes) occurs at turn `601 → 602`
(`3,937,633 → 3,882,731`); in `default` it occurs at turn `602 → 603`
(`3,937,876 → 3,882,974`). All 650 same-turn markers match, all 650
response bytes match, all 513 truncation events and 6 drop counts/drop sizes
match, and the final turn bytes converge (`3,894,395` request / `52,056`
response). Only the timing of that one drop differs by one turn. This is
preserved as an observed outcome: no reroll, no report edit and no timeline
gate change were made.

## Files

| Path | Purpose |
| --- | --- |
| `plan.json` | Frozen two-arm predeclared plan (no reroll) |
| `run_confirmation.py` | Minimal runner: freeze, preflight, per-arm isolated run with same-snapshot hooks, strict timeline audit and summary |
| `test_confirmation.py` | Plan/pins, preflight, both reports, hook/no-stale evidence, timeline outcome, summary and sanitization tests |
| `results/pins_before.json` | SHA-256 manifest of original pins/dependencies and historical artifacts |
| `results/plan.json`, `results/plan_freeze.json` | Frozen plan copy and hashes |
| `results/preflight.json` | Flags, candidate acceptance, child inheritance, package/pin integrity |
| `results/confirmation_hgp50_mss8.json` | New sanitized 650-turn report (arm 1) |
| `results/confirmation_default.json` | New sanitized 650-turn report (arm 2) |
| `results/memory_hook_hgp50_mss8.json`, `results/memory_hook_default.json` | Full present evidence: 651 whole-tree snapshots, 66 consumed breakdown snapshots, timestamps, no-stale/child checks |
| `results/timeline_audit.json` | Unchanged strict timeline Rust CLI output (reports valid; paired comparison invalid as above) |
| `results/confirmation_summary.json` | Sanitized confirmation summary and limitations |
| `results/run_summary.json`, `results/run.log` | Run order/exit statuses and sanitized progress log |

All stored JSON/log outputs and this README are sanitized (no absolute host
paths, bearer text or home-environment assignment text); tests enforce this
and no forced-GC options are used.

## Reproduce and tests

From the repository root:

```sh
cd scripts/intent_pilot/js_runner/j12/confirmation
python3 -B run_confirmation.py --mode freeze
python3 -B run_confirmation.py --mode preflight
python3 -B run_confirmation.py --mode run
python3 -B run_confirmation.py --mode audit
python3 -B run_confirmation.py --mode verify-pins
python3 -B test_confirmation.py
```

`test_confirmation.py` verifies frozen plan/pins, unchanged original pins and
historical artifacts, preflight/network, both reports' correctness and
memory-hook same-snapshot invariants (including sidecar no-stale generations
and timestamps), child flag checks, completion checks, exact stored strict
timeline result and recomputation with the existing binary, summary
consistency, and sanitized/no-forced-GC outputs.

Limits: new independent two-arm sequential confirmation only; synthetic
deterministic loopback model; one pinned Linux x86-64 package/embedded Node
build; no real inference/accounts/credentials/tool grants; no native
ownership or live-release claim; strict paired timeline result is invalid
because of the preserved one-turn truncation timing difference above, while
each new report is independently valid.
