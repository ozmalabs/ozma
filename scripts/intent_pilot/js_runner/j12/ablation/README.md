# J12 ablation — fenced TypeScript vs same-byte plain generated replies

Separate ablation confined to `j12/ablation/`. It compares real, untouched
`@github/copilot@1.0.63` `npm-loader.js` running under the embedded Node 24
host through the same loopback-only synthetic CLI path used by
[`../../session/newer/pty_engine24.py`](../../session/newer/README.md). It does
not edit the package, engine, sibling J12 directories or any other file.

## Question and attribution

Does printed markdown/TypeScript fencing in generated replies change memory
high water, retained heap or timed work relative to the exact same reply
content in plain non-markdown form? A positive sampled RSS/PSS alone does not
identify a retained transcript, syntax highlighting or a leak; sampled peak
PSS is whole-tree high water including uncollected garbage and allocator
capacity. The ablation therefore pairs:

1. **Matched primary pair** (`25` turns, `1000` content lines per reply):
   - `fenced_ts`: the exact `pty_engine24.synthetic_reply` (` ```ts ` opening
     line, 1000 generated lines, ` ``` ` closing line, `ENDREPLY####`).
   - `plain_spaces`: identical reply with only the six backtick characters
     replaced by spaces. Same UTF-8 bytes, same newline count, same marker and
     zero markdown fences.
2. **Equal-byte long-line pair** (safety/line-length control):
   - `long_fenced_ts`: 100 long generated lines (~500 bytes each) constructed
     to have exactly the same total reply bytes per turn as the standard reply
     (`50,056` bytes at turn 0 through `51,056` bytes at turn 24).
   - `long_plain_spaces`: same long reply with backticks replaced by spaces,
     same bytes and line count.

Both pairs are checked per turn at runtime: exact reply bytes, response
marker, newline/text/content line counts, backtick/fence counts and the
backtick-to-space relation. The long-line pair is included as a safe stress
control; it changes line count (102 newlines vs 1002) while holding response
bytes equal, so terminal wrapping differs and is not treated as the primary
comparison.

## Matched runtime and order

- Package/version verified before and after: official Copilot `1.0.63`,
  `npm-loader.js` SHA-256 `75608f8c...e479b`, `index.js` `b2904b2b...a934d`,
  `app.js` `4e546b0f...abc03`, full 316-file tree unchanged.
- Embedded Node `v24.22.1` host; original `npm-loader.js` invoked unchanged.
- `unshare -Urn` private user/network namespace: loopback-only (`lo`, no
  default route, external connect `ENETUNREACH`), loopback-closed proxies, no
  ambient environment, no GitHub/provider credentials, no tool grants,
  disposable empty work directory and disposable `HOME`/`TMPDIR`, session-only
  folder confirmation, clean `/exit`, roots removed.
- Synthetic Anthropic Messages loopback provider with prompt markers
  `CTXMARK_####` and reply markers `ENDREPLY####`; one million prompt-token
  ceiling and 32k output-token ceiling from `pty_engine24`.
- Full sequence (one trial per arm, then one controlled repeat per arm in
  exact reversed order):
  `fenced_ts, plain_spaces, long_fenced_ts, long_plain_spaces,
  long_plain_spaces, long_fenced_ts, plain_spaces, fenced_ts` (8 trials,
  25 turns × 1000 lines each). A separate 2-turn smoke run confirms the long
  line variant is safe before the full run.

## End-of-trial diagnostic GC (not in timed workload)

`gc_probe.cjs` is an owned, opt-in CommonJS preload passed only by this
runner as `--expose-gc --require j12/ablation/gc_probe.cjs` before the original
loader. It is inert in the loader/parent process and only arms in the terminal
application child when:

- `OZMA_J12_GC_PROBE=1` and a private `OZMA_J12_GC_FILE` are set;
- this is the main thread, `COPILOT_RUN_APP=1`, entry basename `index.js`,
  executable basename `ozma-js` (the correct app isolate, not its parent).

In that app child it installs one `process.on("exit")` handler, which runs
after `/exit` has ended the conversation. It calls exactly one full GC
(`global.gc()` from `--expose-gc`; `v8.queryObjects(Object)` is only a
supported fallback if `global.gc` is unavailable), records V8 heap statistics
and `process.memoryUsage()` before and after, and writes one sanitized JSON
line to the private disposable file. The harness verifies that this file does
not exist during any turn and is created only after `/exit`, so no forced GC
occurs in the timed workload. `timed_workload_elapsed_s` stops at the last
turn sample; exit/GC time is reported separately as `exit_phase_elapsed_s`.

- **Retained heap**: `after.used_heap_size` after the single full GC in the
  app isolate (`retained_used_heap_bytes`).
- **Pre-GC heap / GC debt**: `before.used_heap_size` at exit
  (`pre_gc_used_heap_bytes`), minus retained heap = `reclaimed_used_heap_bytes`.
- **High water**: whole process-tree sampled `smaps_rollup` peak/last PSS and
  RSS from the same rows as the earlier engine24 runs. PSS is not a heap
  measurement; it includes the loader, native/allocator capacity, shared pages
  and garbage not yet collected.

## Run and test

```sh
# from ozma/scripts/intent_pilot/js_runner/j12/ablation
python3 run_ablation.py --smoke --results-dir results   # 4 arms × 2 turns, 1000 lines (long-line safety)
python3 run_ablation.py --results-dir results           # 8 trials × 25 turns × 1000 lines (~few minutes)
PYTHONDONTWRITEBYTECODE=1 python3 tests/test_ablation.py
```

The runner re-execs itself under `unshare -Urn`, verifies package/engine
fingerprints, stores only bounded numeric/fixed evidence, and scans its
summary for path/credential pattern leaks. Per-trial reports preserve rows and
partials on any failure; raw reply/request text is never written.

## Files

- `run_ablation.py` — matched runner, generators, loopback server wrapper,
  per-trial sampling, end diagnostic validation and summary writer.
- `gc_probe.cjs` — opt-in app-isolate end-of-trial diagnostic GC preload.
- `tests/test_ablation.py` — generator byte/line tests, synthetic probe
  parent/app-isolate tests, package/engine checks, small 4-variant smoke
  integration and stored-results sanitization/check tests.
- `results/smoke_summary.json`, `results/smoke_trials/` — 2-turn 1000-line
  long-line safety evidence.
- `results/ablation_summary.json`, `results/trials/` — full 8-trial evidence.

## Results

Both runs completed and all summary checks passed (`all_checks_ok: true`,
21/21 checks in each summary; 8/8 full trials, 4/4 smoke trials). The full
run used 25 turns × 1000 content lines per trial, 25/25 visible `ENDREPLY`
markers, 25 provider requests and 25 server responses per trial, no
compaction/extra requests, clean `/exit`, and exact per-turn byte equality
across all four variants and both repeats. Standard replies had 50,056 bytes
and 1002 newlines at turn 0 (51,056 bytes at turn 24); long replies had the
same bytes per turn and 102 newlines. Every diagnostic probe reported
`app_isolate: true`, `script_basename: "index.js"`, `exec_basename:
"ozma-js"`, `gc_method: "global.gc"`, `gc_invoked_count: 1`, and the probe
file was absent during all turns and appeared only after `/exit`.

Long-line safety smoke (2 turns × 1000 lines, `results/smoke_summary.json`):
all four variants completed with exact markers and equal bytes; long-line
pair matched at 102 vs 1002 newlines. Package/engine hashes were unchanged
before and after.

### Full trials

PSS/RSS are whole process-tree sampled `smaps_rollup` values; heap columns are
from the app child's single post-`/exit` diagnostic GC (MiB = 1024² bytes).
`timed_s` excludes the exit/GC phase (exit phase was ~0.31–0.33 s in every
trial; GC itself took 21.7–27.6 ms).

| Trial | Variant | Pass | Completed | Peak PSS MiB | Last PSS MiB | Timed s | Pre-GC heap MiB | Retained heap MiB | Reclaimed MiB |
|---|---|---:|---|---:|---:|---:|---:|---:|---:|
| t01 | `fenced_ts` | 1 | yes | 439.8 | 439.8 | 27.66 | 145.9 | 80.3 | 65.6 |
| t02 | `plain_spaces` | 1 | yes | 417.3 | 417.3 | 19.17 | 86.1 | 74.5 | 11.6 |
| t03 | `long_fenced_ts` | 1 | yes | 437.1 | 437.1 | 25.33 | 131.1 | 90.0 | 41.1 |
| t04 | `long_plain_spaces` | 1 | yes | 438.2 | 438.2 | 21.91 | 114.3 | 86.3 | 27.9 |
| t05 | `long_plain_spaces` | 2 | yes | 435.1 | 435.1 | 21.72 | 123.6 | 86.5 | 37.1 |
| t06 | `long_fenced_ts` | 2 | yes | 437.1 | 437.1 | 24.31 | 131.7 | 90.4 | 41.3 |
| t07 | `plain_spaces` | 2 | yes | 417.5 | 417.5 | 19.15 | 110.0 | 74.3 | 35.7 |
| t08 | `fenced_ts` | 2 | yes | 432.4 | 432.4 | 27.37 | 110.2 | 80.3 | 29.9 |

Two-trial means (descriptive only): `fenced_ts` 436.1 MiB peak PSS,
27.51 s timed, 80.3 MiB retained heap, 549.6 MiB peak RSS; `plain_spaces`
417.4 MiB peak PSS, 19.16 s, 74.4 MiB retained heap, 533.7 MiB peak RSS;
`long_fenced_ts` 437.1 MiB PSS, 24.82 s, 90.2 MiB retained, 556.5 MiB peak
RSS; `long_plain_spaces` 436.6 MiB PSS, 21.81 s, 86.4 MiB retained, 550.2
MiB peak RSS.

Primary matched pair (`fenced_ts` minus `plain_spaces`; same bytes, same
1000 lines, same markers; one pair per pass, reversed order):

| Pass | Peak/last PSS Δ | Peak RSS Δ | Timed s Δ | Pre-GC heap Δ | Retained heap Δ | Reclaimed Δ |
|---|---:|---:|---:|---:|---:|---:|
| 1 (fenced→plain) | +23,086 KiB | +17,328 KiB | +8.485 s | +62.7 MB | +6.07 MB | +56.7 MB |
| 2 (plain→fenced) | +15,162 KiB | +15,216 KiB | +8.214 s | +0.26 MB | +6.26 MB | −6.00 MB |

Long-line equal-byte pair (`long_fenced_ts` minus `long_plain_spaces`):
retained heap +3.86/+4.08 MB, peak RSS +6.4/+6.2 MiB and timed workload
+3.42/+2.59 s in both passes; PSS was mixed (−1.1/+2.0 MiB); pre-GC heap
+17.7/+8.5 MB. Thus fenced copies had higher retained heap, RSS and timed
cost across both reversals even when total bytes matched, while PSS high-water
on the long-line pair was approximately flat. Long-line structure also
changed the baseline: equal-byte `long_plain_spaces` had +18–21 MiB peak PSS,
+12.4–12.8 MB retained heap and +2.6–2.7 s versus 1000-line
`plain_spaces`; `long_fenced_ts` had +10.1–10.6 MB retained heap and
−2.3 to −3.1 s versus `fenced_ts`.

### Interpretation and no-benefit statement

- **High water vs retained heap:** sampled peak PSS (~417–440 MiB) is roughly
  five times the post-GC retained JS heap (~74–90 MiB). The single full GC
  reclaimed ~12–66 MiB of uncollected garbage/GC debt in the app isolate, and
  GC alone took only ~22–28 ms. PSS therefore cannot be read as retained
  transcript size; much of it is V8/allocator capacity, parent/loader
  processes, shared pages and GC timing.
- **Fenced vs plain:** in this synthetic workload, replacing the six backticks
  with six spaces was followed by lower sampled PSS/RSS, lower retained
  app-isolate heap and about 8.2–8.5 s less timed work (mean 19.16 s vs
  27.51 s) in both orderings; the long-line pair repeated the retained-heap
  and timed direction. This is consistent descriptive evidence that fenced
  formatting itself is associated with extra cost here, beyond byte/line
  count. It does **not** isolate which consumer allocates it (terminal
  markdown/code rendering, syntax/tree-sitter highlighting, chat/session
  representation or parser caches) because no heap snapshot or source
  instrumentation was used.
- **No benefit claimed / inconclusive for policy:** with one controlled
  repeat per arm (n=2 per variant) on a shared host, these results remain
  exploratory. No production performance benefit is claimed for fenced
  formatting (it showed none in this sample), and no general benefit is
  claimed for removing fences without larger balanced samples, concurrent
  host-noise accounting and independent summary-quality checks.
  `ablation_summary.json` keeps `claim_of_benefit: false`.

## Limitations

- Scope limited to `j12/ablation/`; sibling J12 work and all other files were
  untouched. Package (`@github/copilot@1.0.63`, 316 files, verified hashes)
  and embedded Node `v24.22.1` engine were verified unchanged before/after.
- Synthetic deterministic Anthropic Messages loopback replies only, with
  documented BYOK environment, no GitHub login, credentials, tools or real
  inference. No interactive tools, edits, or summary-quality evaluation.
- One trial pair per pass (8 full trials total) in reversed order on a shared
  host; PSS/RSS and elapsed time are sensitive to host load, ordering, page
  cache and shared pages. Deltas are descriptive, not statistical rankings.
- Sampled peak/last PSS is whole-process-tree high water sampled after each
  turn; pre-GC and post-GC heap statistics cover only the terminal app child
  JS isolate, not the loader parent or native/allocator/RSS high water.
- The single explicit GC runs in the app child's exit handler after `/exit`
  (one `global.gc()` via `--expose-gc`, `v8.queryObjects` fallback only if
  needed); it is never called during timed turns, and exit/GC time is
  reported separately. A single GC snapshot is diagnostic, not a leak proof;
  pre-GC heap varies with V8's background collection.
- Timings include PTY IO/startup up to the last turn sample, not just model
  time. Shared-host activity from other jobs can shift both PSS and time.
- The long-line variant is an equal-total-byte stress control (100 lines vs
  1000), not an identical rendering shape; terminal wrap and line count
  differ, and it is included to show safety and line-structure sensitivity.
- No raw reply/request text, file paths or credentials are stored. Result
  files are bounded (8 per-trial files ~24 KiB each, summaries ~35–69 KiB);
  path/pattern and raw-content scans pass for every stored JSON file.

## Supplement — pre-exit idle-GC diagnostic (additive files only)

This separate supplement leaves all earlier ablation files and results
unchanged. It asks: **does active app anonymous PSS actually drop after a
one-off idle GC while interactive after turn 25, versus waiting?**

### Design

- Same untouched official Copilot `1.0.63` `npm-loader.js` on the existing
  pinned Node `v24.22.1` host, loopback-only synthetic CLI, `unshare -Urn`,
  disposable `HOME`/work, no credentials/tools, 25 turns of `fenced_ts`
  synthetic replies with 1000 lines, then one extra turn 26
  (`ENDREPLY0025`) to prove continuation and clean `/exit`.
- Two matched arms, both launched with `--expose-gc` and the same owned opt-in
  preload `idle_probe.cjs` (inert in normal app use; requires
  `OZMA_J12_IDLE_PROBE=1` and a private disposable control directory):
  - `gc_intervention`: after turn 25, while interactive and idle, the harness
    writes `trigger.json` in that private 0700 disposable directory; the app
    isolate alone performs exactly one `global.gc()`.
  - `control_wait`: no trigger file and no GC; waits identically.
- Full sequence runs each arm once then repeats reversed:
  `gc_intervention, control_wait, control_wait, gc_intervention` (4 trials).
- Identical samples at `before_idle`, `after_2s`, `after_trigger`,
  `after_1s`, `after_5s`, `after_10s`, `after_26`. Both app and parent are
  sampled separately: `smaps_rollup` PSS anon, PSS file, PSS and RSS; both
  roles also answer private sample requests with JS `heap_used_bytes`,
  `heap_committed_bytes`, `external_bytes`, `array_buffers_bytes`, RSS and
  V8 heap counters. `trigger_write_to_ack_wall_s` and `gc_call_ms` are
  recorded; the probe has no exit GC handler and writes a final status at
  exit without forcing GC.
- Trigger/sample files and preload identities exist only in the disposable
  control directory and are removed with it. The preload polls private files
  at 25 ms in both arms; no change is made to the application.

### Results

Full stored evidence: `results/idle_summary.json` and `results/idle_trials/`.
All checks passed (`all_checks_ok: true`): 4/4 trials completed, 26/26 markers
and 26/26 provider requests/responses each, exact fenced response lengths,
clean `/exit`, identity checks (`app` isolate `COPILOT_RUN_APP=1`/`index.js`
and `parent` loader separately verified), package/engine unchanged, network
and workspace clean, path/raw-content scans clean. Smoke evidence
(`results/idle_smoke_summary.json`, 1 turn + turn 2, 1000 lines, full
2/+1/+5/+10 s schedule) also passed all checks: `gc_intervention` heap used
dropped 101.8→68.6 MB while app PSS anon changed only 304,896→304,532 KiB
(−364 KiB); control PSS anon stayed 311,852 KiB.

**App anonymous PSS (KiB) across the full samples:**

| Trial | Arm | Pass | before_idle | after_2s | after_trigger | after_1s | after_5s | after_10s | after_26 |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| i01 | `gc_intervention` | 1 | 412792 | 412792 | 411156 | 411156 | 411156 | 411156 | 413032 |
| i02 | `control_wait` | 1 | 407972 | 407972 | 407972 | 407972 | 407972 | 407972 | 420336 |
| i03 | `control_wait` | 2 | 410640 | 410640 | 410640 | 410640 | 410640 | 410640 | 412972 |
| i04 | `gc_intervention` | 2 | 411032 | 411032 | 409376 | 409376 | 409376 | 409376 | 425520 |

**App JS heap used / committed and unchanged metrics:**

| Trial | Arm | heap used after_2s → after_trigger (MB) | heap committed after_2s → after_trigger (MB) | external B | arrayBuffers B |
|---|---|---:|---:|---:|---:|
| i01 | `gc_intervention` | 129.62 → 93.43 (−36.19) | 249.95 → 239.60 (−10.35) | 41,479,854 | 587,893 |
| i02 | `control_wait` | 110.49 → 110.50 (+0.01) | 247.40 → 247.40 (0) | 41,479,854 | 587,893 |
| i03 | `control_wait` | 130.74 → 130.75 (+0.01) | 248.60 → 248.60 (0) | 41,479,854 | 587,893 |
| i04 | `gc_intervention` | 112.91 → 93.28 (−19.63) | 247.30 → 240.10 (−7.20) | 41,479,854 | 587,893 |

External and arrayBuffers were unchanged in every arm/sample; parent PSS
anon (~15 MiB), parent PSS file (~7.3 MiB), parent RSS (~60 MiB) and parent
GC count (`0`) were unchanged throughout. App PSS file (~22–24 MiB, with a
control page-cache/noise bump at +5 s) and app RSS tracked the ~1.6 MiB
immediate app PSS anon change. Heap used increased only slowly during the
10 s wait in both arms (+0.5–0.6 MB intervention/control) with no further
PSS anon change after the immediate post-trigger sample.

**Wall / trigger timing (full trials):**

| Trial | Arm | trigger write→ack s | GC call ms | turns 1–25 s | turn 26 prompt→marker s | exit phase s | total wall s |
|---|---|---:|---:|---:|---:|---:|---:|
| i01 | `gc_intervention` | 0.036 | 25.887 | 27.039 | 1.024 | 0.325 | 40.545 |
| i02 | `control_wait` | — | — | 26.730 | 0.936 | 0.316 | 40.114 |
| i03 | `control_wait` | — | — | 27.072 | 1.043 | 0.325 | 40.575 |
| i04 | `gc_intervention` | 0.036 | 24.550 | 26.471 | 1.001 | 0.329 | 39.978 |

Trigger/ack wall (~36 ms) includes the 25 ms private-file poll interval and
file operations; actual `global.gc()` took ~24.6–25.9 ms in the app isolate.
Sample schedule offsets were matched: `before_idle` ~0.02 s, `after_2s`
~2.01–2.03 s, `after_trigger` ~2.05–2.11 s, `+1 s` ~3.06–3.09 s, `+5 s`
~7.05–7.10 s, `+10 s` ~12.04–12.11 s, `after_26` ~13.10–13.20 s. In every
`gc_intervention` trial: app GC count was 0 before trigger, exactly 1 at
`after_trigger`, `+1 s`, `+5 s`, `+10 s`, `after_26` and in the final exit
status; parent GC count was 0 always; trigger file and result existed only in
the intervention arm; app and parent were alive at trigger; turn 26 and
`/exit` succeeded. In control trials no trigger file/result ever existed,
all GC counts stayed 0, and turn 26 still completed.

### Answer and no-benefit statement

- **Question:** after the one-off idle GC the active app's anonymous PSS
  dropped by only **1,636 KiB (pass 1) and 1,656 KiB (pass 2)** — about
  **0.4%** of ~411–413 MiB — versus **0 KiB** in the waiting control, and
  did not fall further over +1/+5/+10 s. By contrast, JS `heap_used` fell by
  **36.2 MB / 19.6 MB** and `heap_committed` by **10.35 MB / 7.20 MB**, with
  external/arrayBuffers unchanged. The GC released live/garbage JS heap and
  a modest amount of committed heap, but most app anonymous PSS remained
  mapped; waiting also did not lower it.
- **No benefit claimed:** a ~1.6 MiB (~0.4%) immediate post-GC PSS anon
  change on two exploratory reversed-order trials is not a meaningful
  anonymous-PSS reduction, and this diagnostic does not establish a
  production benefit or general policy `claim_of_benefit: false`. Turn 26
  drove fresh allocation and PSS anon back up in both arms (with one control
  trial showing natural V8 collection during turn 26), confirming the
  one-off GC effect was transient and small at the PSS level.
- **Limitations:** this is a small shared-host diagnostic (2 trials per arm)
  with 25 ms file polling in both processes, no heap snapshot or allocation
  trace, a single explicit app-isolate GC at the trigger, and PSS sampling
  that cannot prove allocator/OS behavior; control `after_trigger` is
  anchored at the `after_2s` sample (actual offsets recorded) because there
  is no trigger event. Earlier ablation evidence files were not modified;
  all supplement files are additive under `j12/ablation/`.

Supplement files and commands:

```sh
# from ozma/scripts/intent_pilot/js_runner/j12/ablation
python3 idle_diagnostic.py --smoke --results-dir results   # 2 arms × 1+extra turn, 1000 lines
python3 idle_diagnostic.py --results-dir results           # 4 trials × 25+extra turns, 2/+1/+5/+10 s idle
PYTHONDONTWRITEBYTECODE=1 python3 tests/test_idle.py
PYTHONDONTWRITEBYTECODE=1 python3 tests/test_ablation.py
```

- `idle_probe.cjs` — opt-in app/parent private-file sample and one-shot
  app-isolate trigger preload; no exit GC; inert without opt-in env.
- `idle_diagnostic.py` — matched pre-exit idle-GC runner and summary writer.
- `tests/test_idle.py` — probe fixture/control/parent tests, small end-to-end
  smoke pair, and stored smoke/full evidence checks.
- `results/idle_smoke_summary.json`, `results/idle_smoke_trials/` — smoke
  results (2 trials).
- `results/idle_summary.json`, `results/idle_trials/` — full results (4
  trials).
