# J12 trim repeat — 100-turn scale and 10-turn persistence

Additive followup confined to `j12/ablation/trim/repeat/`. Parent trim files,
old ablation results and all sibling files were not modified.

## Question

Does one diagnostic glibc `malloc_trim(0)` after turn 90 at idle 2 s scale in
the 100-turn workload, and do resident savings persist across turns 91–100?
Record sampled whole-tree AND app anonymous PSS before→after, turns 91–100,
refault proxies, trim duration and trigger latency; verify parity, clean exit
and report if transient. No tuning or additional experiments.

## Design and safety

- Reuses the parent `trim_probe.cjs` and `ozma_trim.node` read-only (opt-in
  `OZMA_J12_TRIM_PROBE=1` + private disposable directory). The addon/preload
  load only for this diagnostic; normal code never enables them and there is
  no automatic action at load/exit.
- Same pinned Node `v24.22.1` host, untouched Copilot `1.0.63`
  `npm-loader.js`, 100-turn × 1000-line `fenced_ts` synthetic workload, 1M
  prompt-token/32k output-token limits, loopback-only synthetic Anthropic
  provider, `unshare -Urn`, disposable HOME/work/control, no credentials/tools.
- **No forced GC:** `--expose-gc` is not passed; app/parent GC counts were 0
  in every sample/final status. `trim_only` performs one `malloc_trim(0)` in
  the active terminal app child (never parent) after turn 90 while idle 2 s;
  `no_action` has no trigger and waits identically.
- Two matched reversed pairs: `trim_only p1, no_action p1, no_action p2,
  trim_only p2` (4 trials).
- Samples at `before_idle`, `after_2s`, `after_action`, then after every turn
  91–100: whole-tree `smaps_rollup` PSS anon/file/RSS, separate app/parent
  PSS/file/RSS, app/parent heap used/committed, external, arrayBuffers,
  `mallinfo2`, and `/proc/<pid>/stat` cumulative minor/major fault counters
  (refault proxy). Refault deltas, trim call duration and trigger write→ack
  latency are derived/stored.

## Run and test

```sh
cd ozma/scripts/intent_pilot/js_runner/j12/ablation/trim/repeat
PYTHONDONTWRITEBYTECODE=1 python3 repeat_diagnostic.py --smoke --results-dir results
PYTHONDONTWRITEBYTECODE=1 python3 repeat_diagnostic.py --results-dir results
PYTHONDONTWRITEBYTECODE=1 python3 tests/test_repeat.py
```

The runner re-execs under `unshare -Urn`, verifies package/engine/addon
fingerprints, stores bounded sanitized evidence and scans for path/credential
pattern leaks. Evidence: `results/repeat_summary.json`,
`results/repeat_trials/`, `results/repeat_smoke_summary.json`,
`results/repeat_smoke_trials/`.

## Full results

All checks passed (`all_checks_ok: true`, 4/4 trials). Every trial had 100/100
visible markers, 101/101 provider requests/responses (one natural compaction
request at turn 62/63), exact response bytes, clean `/exit`, unchanged
package/engine/addon, glibc 2.39 matched, all snapshots nonnegative, no forced
GC, parent GC/trim counts 0, only app trim count 1 in `trim_only`, and no exit
action. Cross-trial parity:
`rows_equal_across_all_trials: true`; all four trials had identical per-turn
request/response bytes/counts, provider totals `[101]`, response totals
`[101]`, extra request at turn number 63 and compaction counts
`session.compaction_start: 1`, `session.compaction_complete: 1`.

### Immediate trim effect (app/tree PSS anon, KiB)

| Trial | Arm | Pass | app after_2s | app after_action | app release | tree after_2s | tree after_action | tree release | parent after_action |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| q01 | `trim_only` | 1 | 856,160 | 788,128 | **68,032** | 870,992 | 802,960 | **68,032** | 14,832 |
| q02 | `no_action` | 1 | 700,624 | 700,624 | 0 | 715,388 | 715,388 | 0 | 14,764 |
| q03 | `no_action` | 2 | 809,452 | 809,452 | 0 | 824,268 | 824,268 | 0 | 14,816 |
| q04 | `trim_only` | 2 | 818,908 | 751,472 | **67,436** | 833,668 | 766,236 | **67,432** | 14,764 |

Trim released ~66–67 MiB active app/tree anon at 100 turns, consistent in both
passes and slightly above the earlier 25-turn trim release (~58–65 MiB).
Parent PSS anon stayed ~14.7–14.9 MiB. Trim call returned **1** both times;
`mallinfo2` showed `keepcost` collapsing from 16,996,176 → 1,872 B (q01) and
17,965,360 → 304 B (q04), `arena` 183,648,256 → 166,653,952 and 179,339,264 →
161,374,208 B, `fordblks` 111,052,336 → 94,057,872 and 105,666,192 → 87,700,848
B, `uordblks` essentially unchanged, `hblkhd` 19,812,352 B unchanged.
External (~41.54 MB) and arrayBuffers (~653 KB) were effectively unchanged;
trim alone did not collect JS heap (after_action heap used q01 379.19 MB vs
after_2s 379.16 MB; q04 466.54 vs 466.51 MB).

### Turns 91–100 app/tree PSS anon (KiB) and own release from after_2s

| Sample | q01 trim app | q02 ctrl app | q04 trim app | q03 ctrl app | q01 trim tree | q04 trim tree | q01 trim own release | q04 trim own release |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| after_action | 788,128 | 700,624 | 751,472 | 809,452 | 802,960 | 766,236 | 68,032 | 67,436 |
| turn 91 | 805,452 | 708,180 | 685,712 | 816,576 | 820,284 | 700,476 | 50,708 | 133,196 |
| turn 92 | 813,632 | 720,556 | 689,788 | 842,920 | 828,464 | 704,552 | 42,528 | 129,120 |
| turn 93 | 827,024 | 667,228 | 698,504 | 741,632 | 841,856 | 713,268 | 29,136 | 120,404 |
| turn 94 | 833,908 | 675,144 | 711,740 | 755,152 | 848,740 | 726,504 | 22,252 | 107,168 |
| turn 95 | 848,012 | 687,048 | 723,944 | 767,052 | 862,860 | 738,716 | 8,148 | 94,964 |
| turn 96 | 862,388 | 699,156 | 731,664 | 774,280 | 877,236 | 746,436 | −6,228 | 87,244 |
| turn 97 | 871,488 | 711,672 | 741,040 | 787,924 | 886,336 | 755,812 | −15,328 | 77,868 |
| turn 98 | 879,760 | 724,396 | 749,968 | 800,640 | 894,608 | 764,740 | −23,600 | 68,940 |
| turn 99 | 759,208 | 728,768 | 764,180 | 809,792 | 774,084 | 778,976 | 96,952 | 54,728 |
| turn 100 | 769,660 | 742,844 | 779,360 | 823,284 | 784,536 | 794,156 | 86,500 | 39,548 |

- **Pass 1 (`q01` trim vs `q02` control):** trim savings eroded monotonically
  from 68,032 KiB immediately to 50,708 KiB at turn 91, 8,148 KiB at turn 95,
  and were gone at turn 96 (−6,228 KiB above own pre-idle baseline). A large
  natural V8 collection occurred between turns 98 and 99 (app heap used fell
  from ~501 MB at turn 95 to ~229 MB at turn 100; control had an unrelated
  natural V8 collection between turns 92 and 93 around 550→253 MB), which
  confounds any turn-99/100 PSS jump. Matched raw levels were also confounded
  by different pre-idle baselines (trim 856 MB vs control 701 MB).
- **Pass 2 (`q04` trim vs `q03` control):** trim began with 67,436 KiB release;
  a natural V8 collection in the trim arm around turn 91 expanded apparent
  release to 133,196 KiB, then it decayed turn by turn to 39,548 KiB by turn
  100 (own-baseline ratio 0.586); control had its own natural V8 collection at
  turn 93. Trim remained ~43–51 MB below matched control over turns 93–100
  (43,924 KiB at turn 100), but differing baseline levels and natural GC phase
  prevent attributing all of that to the one-off trim.
- **Detail:** `repeat_summary.json` stores both baseline-own-release and
  matched-control series for tree/app/parent at every sample. Tree values
  mirror app + ~14.7–14.9 MiB parent (parent never trimmed).

### Refaults and trim duration/latency

| Pair | trim app minor faults after_action→turn100 | control app minor faults | trim − control | major faults (all) | parent minor faults trim/control | trim return / call ms | trigger wall s |
|---|---:|---:|---:|---:|---:|---:|---:|
| pass 1 | 207,118 | 201,699 | +5,419 (+2.7%) | 0 / 0 | 11 / 6 | 1 / 7.072 | 0.010 |
| pass 2 | 205,576 | 206,393 | −817 (−0.4%) | 0 / 0 | 8 / 10 | 1 / 6.459 | 0.021 |

Per-turn app minor faults were ~19k–23k in both arms (trim pass1 ranges
19,256–22,543; control 19,026–21,871; pass2 trim 19,521–22,322; control
19,625–22,518); major faults were 0 throughout. The minor-fault excess is
small/inconsistent and no major refault signature is visible; `/proc` fault
counters are a coarse proxy. Trigger latency includes the 25 ms file-poll
phase (observed wall 10/21 ms), while actual `malloc_trim(0)` took 7.072 /
6.459 ms. Total wall times were 108.90 / 106.85 s (trim) vs 106.45 / 110.71 s
(control); `idle_phase_elapsed_s` was ~2.19 s each. No performance claim
follows.

### Smoke result

`results/repeat_smoke_summary.json` (2 trials, 3 turns × 1000 lines, 1 pre-idle
+2 post-idle, idle 2 s) passed all checks/parity/sanitization: trim q01 app
anon 321,936 → after_action 308,712 (−13,224 KiB), turn 2 336,660, turn 3
352,648 (own release −30,712); control q02 322,372 → 322,372 → 340,744 →
353,852; trim return 1, call 1.627 ms, wall 0.005 s; clean `/exit`, no forced
GC.

## Assessment — transient

- **Scale:** at 100 turns, one trim still released a consistent ~66–67 MiB
  app/tree anonymous PSS (and ~17 MB `mallinfo2` arena/`fordblks`/`keepcost`
  changes), consistent with allocator-held free pages rather than JS heap;
  this is similar/slightly larger than the 25-turn release.
- **Persistence:** **reported transient, not durably persistent across the
  next 10 turns.** In pass 1 the release was consumed/re-faulted into normal
  workload growth and was gone by turn 96 (before a confounding natural V8
  collection at turn 99). In pass 2 an early natural V8 collection inflated
  apparent release and ~40–44 MB remained at turn 100 relative to control,
  but that pair is confounded by baseline and natural-GC phase differences.
  The two reversed pairs therefore do **not** demonstrate persistent resident
  savings over 10 turns; the immediate trim effect is transient. No tuning,
  additional experiments, claim_of_benefit or performance claim is made.

## Limitations

- Small shared-host diagnostic (2 reversed pairs, 4 trials) with natural V8
  collections at different turns and different pre-idle baselines; descriptive
  only, not statistical significance.
- Synthetic deterministic loopback replies only; no real inference, login,
  credentials, tools or production workload.
- Reuses parent trim probe/addon read-only, opt-in only; no forced GC and no
  normal-app enablement. `malloc_trim(0)` affects glibc arenas only, not
  mmap/native/V8 storage (`hblkhd` unchanged ~19.8 MB).
- Refaults are inferred from process minor/major fault counter deltas
  (coarse proxy), not page-level tracing; parent minor faults can include file
  pages/system activity.
- Only bounded sanitized numeric/fixed evidence, markers, hashes and fixed
  names are stored; no raw contents, paths or credentials. Private control
  files live only in the disposable root and are removed.
