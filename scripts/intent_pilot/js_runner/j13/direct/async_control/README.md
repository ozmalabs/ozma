# J13 direct async-control diagnostic (isolated follow-up)

Scope: **only** `j13/direct/async_control/`. The original `j13/direct/` files,
addon, results, and README were not edited. No application injection, no
Copilot substitution, no external network, no rerolls/exclusions, and no
forced GC inside the 650-turn loops.

This is a small isolated diagnostic for the review finding that the original
`j13/direct/bench/scenario.cjs` timed a tight synchronous loop with
`memorySample()` (smaps + process/V8 stats) on every turn. It compares **native
vs js_buffer only**, **bounded window 8 only**, **650 turns x 1000 unique
lines**, with:

- exact same generation semantics (`addon.reply(turn, lines)` vs the efficient
  stock JS reusable-Buffer + `Buffer.toString('latin1')` control);
- exact same bounded 1,920-code-unit viewport slice + checksum + content/marker
  checks per turn;
- **separate timing-only runs** (no `addon.stats()`, no `/proc` smaps, no
  `process.memoryUsage()`, no forced GC in the timed loop) and **separate
  memory-sample runs** (per-turn stats/smaps sampling included; these loop
  times are NOT used for timing claims);
- **sync** (tight loop) and **one `setImmediate` yield per turn** (`immediate`);
- bounded ring of 8 retained references; no forced GC in turns; one cleanup GC
  after turns (outside timing).

Each configuration runs in one fresh `ozma-js --expose-gc` process, once.
No rerolls. Full diagnostic results: `results/diagnostic.json`;
capacity probe: `results/capacity.json`; self-test: `results/self_test.json`;
sanitized run summary: `results/run_summary.json`.

## Timing-only results (no stats/smaps in timed loop)

| Yield mode | Native turns ms | js_buffer turns ms | Native/js_buffer ratio | Native time reduction |
|---|---:|---:|---:|---:|
| sync | 44.098 | 199.761 | 0.221 | 77.92% |
| one `setImmediate` per turn | 58.731 | 233.468 | 0.252 | 74.84% |

Yield overhead in the timing-only runs:

| Impl | sync ms | immediate ms | added ms | immediate/sync |
|---|---:|---:|---:|---:|
| native | 44.098 | 58.731 | +14.633 | 1.332 |
| js_buffer | 199.761 | 233.468 | +33.707 | 1.169 |

Qualification: these numbers are generation + viewport + content checks only,
with exactly one `setImmediate` await per turn in `immediate`; no stats, smaps,
memory sampling, or forced GC occurs in the timed loop. Setup and cleanup GC
are outside `turns_ms`. One fresh process per configuration, one run, no
rerolls, single exploratory pair on a shared host: absolute milliseconds are
not a production, balanced-block, or live-release claim. The async yield
adds event-loop scheduling cost to both implementations; native remained
faster in this sample. The memory-sample runs below took ~575-696 ms per
turns loop because per-turn sampling dominated, which is why they are kept
separate from timing.

## Memory-sample results and native live/finalization

Per-turn stats/smaps sample runs (not for time comparison):

| Yield mode | Impl | Peak PSS KiB | Peak anon KiB | Peak heapUsed B | Native live bytes peak B | Native live end B | Native peak PSS vs js_buffer |
|---|---|---:|---:|---:|---:|---:|---:|
| sync | native | 65,762 | 49,460 | 5,728,920 | 33,726,400 | 33,726,400 | +71.95% (worse) |
| sync | js_buffer | 38,244 | 22,068 | 9,176,232 | n/a | n/a | — |
| immediate | native | 63,564 | 47,484 | 5,598,288 | 33,726,400 | 33,726,400 | +56.78% (worse) |
| immediate | js_buffer | 40,544 | 24,464 | 12,143,744 | n/a | n/a | — |

Actual native live bytes and finalization (identical in sync and immediate
memory runs):

- native live bytes **peak = 33,726,400 B** (650 live strings), live bytes at
  **end of turns = 33,726,400 B** (650 live strings) in both sync and immediate
  cases; bounded ring 8 did not limit live Box bytes during turns because
  external string finalizers did **not** run during the 650 turns;
- **finalization during turns = 0** strings / 0 bytes for both sync and
  immediate; one `setImmediate` per turn did not cause V8 to finalize the
  dropped external strings in this sample;
- **finalization after turn-loop cleanup = 650** strings, returning final live
  bytes/strings to **0**; final total generated/released = 650/650;
- timing-only runs also showed `released_during_turns=0`, post-loop live
  33,726,400 B / 650 strings, and 650 released in cleanup after timing
  (stats read only after the timed loop);
- copied events = 0; capacity errors during 650 turns = 0 for both impls.

Capacity probe (`tests/capacity.cjs`, separate fresh process):

- direct addon has **no fallback**: at 40 MiB (`41,943,040 B`) live cap it
  throws `RangeError` without returning a primitive or charging a reply;
- filled to **41,899,192 / 41,943,040 B** with **807 live 1000-line replies**;
- a second over-cap call also throws `RangeError` and leaves counters
  unchanged; after dropping references/GC final live is 0 and all 807
  generated replies are released; capacity error message indicates limit.

## Conclusion / limits

- Timing-only evidence shows a large generation+viewport speed advantage for
  native vs js_buffer in this isolated fixed-format sample (~4x faster at
  equal semantic output); it is exploratory single-pair timing, not a balanced
  repeated-block result.
- Memory-sample evidence still shows native bounded-8 peak PSS **higher** than
  js_buffer in both sync and immediate modes, because all 33.7 MB of Box bytes
  remained live until cleanup and were not finalized by V8 during turns even
  with one `setImmediate` yield per turn. Yield does not fix bounded live
  memory in this workload.
- No forced GC is introduced in the turn loop; cleanup GC runs only after
  turns. No automatic Copilot substitution, release, or general memory-win
  claim is made; the fixed synthetic format and explicit bounds still apply.
- Tests: `self_test` 8 small cases / 142 checks (validates timing-only has no
  per-turn stats/smaps, memory runs sample, yield counts, ring 8, no capacity
  errors, final live zero), capacity probe, and diagnostic sanitization all
  passed (`results/run_summary.json` ok=true, 5/5 steps). Results contain no
  private paths or raw payloads.

## Layout and reproduction

```text
j13/direct/async_control/
  lib.cjs                  memorySample, stats helpers, stock js_buffer writer
  scenario.cjs             one fresh-process sync/immediate x timing/memory scenario
  run_diagnostic.py        runs 8 configurations once -> results/diagnostic.json
  tests/capacity.cjs       RangeError/no-fallback cap probe
  tests/test_self.py       small (12x100) self-test of all 8 modes
  tests/run_all.py         self-test + capacity + diagnostic + sanitize check
  results/self_test.json   ok
  results/capacity.json    ok
  results/diagnostic.json  ok
  results/run_summary.json ok
  README.md
```

From `.../js_runner/j13/direct/async_control`:

```sh
ENGINE=/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js
python3 tests/run_all.py --engine "$ENGINE"
# or individually:
python3 tests/test_self.py
"$ENGINE" --expose-gc tests/capacity.cjs --out results/capacity.json
python3 run_diagnostic.py --engine "$ENGINE" --out results/diagnostic.json
```

No original files were modified; only this `async_control/` directory was
added.
