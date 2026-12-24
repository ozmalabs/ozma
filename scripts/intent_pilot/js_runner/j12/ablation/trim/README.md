# J12 allocator trim investigation (ablation/trim only)

Separate additive investigation confined to `j12/ablation/trim/`. Old
ablation/supplement results and all sibling files were not modified.

## Question

Does the process allocator hold free pages after the idle 25-turn fixture,
and does one explicit glibc `malloc_trim(0)` (alone, or after one full GC)
reduce active app anonymous PSS versus `no_action` before/after 1 s and 5 s,
while parent stays separate, turn 26 continues and `/exit` is clean?

## Addon and opt-in safety

- Tiny Rust Node-API addon (`Cargo.toml`, `build.rs`, `src/lib.rs`,
  `build.sh`, `Cargo.lock`, built `ozma_trim.node`):
  - `glibcInfo()` — glibc version/availability, `malloc_trim`/`mallinfo2`
    flags, `sizeof(struct mallinfo2)` (80 bytes), `size_t` (8 bytes), and
    `automatic_action: false`.
  - `mallinfo2()` — ten nonnegative glibc allocator counters (`arena`,
    `ordblks`, `smblks`, `hblks`, `hblkhd`, `usmblks`, `fsmblks`,
    `uordblks`, `fordblks`, `keepcost`).
  - `malloc_trim(pad)` — raw glibc return code for explicit `malloc_trim(0)`.
- Verified host: glibc `2.39` (Linux x86-64), matching addon-reported glibc
  version; addon SHA-256
  `97f4d1443a987e7a817f4a3a0b89562f8b714ac5e8b9c975fadf3ec7a6b7f3f6`
  (333,496 bytes), crate `ozma_trim_napi`.
- Never enabled in the normal app: the addon is loaded only by the owned
  preload `trim_probe.cjs` when the runner sets `OZMA_J12_TRIM_PROBE=1` and a
  private disposable `OZMA_J12_TRIM_DIR`. No automatic action occurs at load
  or exit; the exit handler writes final status only.
- Build (offline, no third-party crates):

```sh
cd ozma/scripts/intent_pilot/js_runner/j12/ablation/trim
sh build.sh
```

## Matched design (existing idle fixture)

- Same untouched official Copilot `1.0.63` `npm-loader.js` on pinned embedded
  Node `v24.22.1`, loopback-only synthetic CLI, `unshare -Urn`, disposable
  HOME/work/control, no credentials/tools.
- 25 turns of synthetic `fenced_ts` × 1000 lines, then idle after turn 25,
  then extra turn 26 (`ENDREPLY0025`) to prove continuation and clean `/exit`.
- Three arms, all launched with `--expose-gc` and the same preload/addon
  instrumentation in both app and parent; only the app isolate applies the
  one-off action:
  - `no_action`: no trigger file, no GC, no trim (control wait).
  - `trim_only`: one `addon.malloc_trim(0)` at idle; no explicit GC.
  - `gc_then_trim`: one `global.gc()` then one `addon.malloc_trim(0)` at idle.
- Full sequence (each arm once then reversed):
  `no_action, trim_only, gc_then_trim, gc_then_trim, trim_only, no_action`
  (6 trials).
- Identical samples at `before_idle`, `after_2s`, `after_action`,
  `after_1s`, `after_5s`, `after_26`: app and parent `smaps_rollup` PSS anon,
  PSS file, PSS, RSS; app/parent JS heap used/committed, external,
  arrayBuffers; app/parent `mallinfo2` snapshots. Trigger write→ack wall,
  GC call ms and trim call ms are recorded.

## Run and test

```sh
cd ozma/scripts/intent_pilot/js_runner/j12/ablation/trim
PYTHONDONTWRITEBYTECODE=1 python3 trim_diagnostic.py --smoke --results-dir results
PYTHONDONTWRITEBYTECODE=1 python3 trim_diagnostic.py --results-dir results
PYTHONDONTWRITEBYTECODE=1 python3 tests/test_trim.py
PYTHONDONTWRITEBYTECODE=1 python3 ../tests/test_idle.py
PYTHONDONTWRITEBYTECODE=1 python3 ../tests/test_ablation.py
```

The runner re-execs under `unshare -Urn`, verifies package/engine/addon
fingerprints, stores bounded sanitized evidence and scans its summary for
path/credential pattern leaks. Private trigger/sample/identity files live
only in the disposable control directory and are removed with it.

## Results

Both stored runs passed all checks (`all_checks_ok: true`; 6/6 full trials,
3/3 smoke trials). Every full trial had 26/26 visible markers, 26/26 provider
requests/responses, exact fenced reply lengths, clean `/exit`, package/engine
unchanged, host/addon glibc 2.39 matched, all `mallinfo2` snapshots valid
with nonnegative counts, parent GC/trim counts 0, same instrumentation loaded
in app/parent, and no exit action. Full evidence:
`results/trim_summary.json`, `results/trim_trials/`; smoke:
`results/trim_smoke_summary.json`, `results/trim_smoke_trials/`.

### App / parent PSS anon (KiB) and heap evidence

| Trial | Arm | Pass | app before | app after_2s | app after_action | app after_1s | app after_5s | app after_26 | parent after_action |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| r01 | `no_action` | 1 | 412308 | 412308 | 412308 | 412308 | 412308 | 421948 | 15120 |
| r02 | `trim_only` | 1 | 413800 | 413800 | 350436 | 350444 | 350604 | 376940 | 15380 |
| r03 | `gc_then_trim` | 1 | 412772 | 412772 | 348124 | 348124 | 348280 | 372932 | 15000 |
| r04 | `gc_then_trim` | 2 | 439172 | 439172 | 375416 | 375416 | 375584 | 398144 | 15216 |
| r05 | `trim_only` | 2 | 435876 | 435876 | 377928 | 377944 | 378100 | 397264 | 15144 |
| r06 | `no_action` | 2 | 414656 | 414656 | 414656 | 414656 | 414656 | 415884 | 15416 |

- `no_action` app PSS anon was flat through +1/+5 s (0 KiB change).
- `trim_only` lowered app PSS anon by **63,364 KiB** (pass 1) / **57,948 KiB**
  (pass 2) immediately; at +1 s **−63,356 / −57,932 KiB**; at +5 s
  **−63,196 / −57,776 KiB**. Effect held through the 5 s wait.
- `gc_then_trim` lowered app PSS anon by **64,648 KiB** (pass 1) /
  **63,756 KiB** (pass 2) immediately; at +1 s **−64,648 / −63,756 KiB**; at
  +5 s **−64,492 / −63,588 KiB**. Absolute post-action anon PSS was only
  **2,312 KiB** (pass 1) / **2,512 KiB** (pass 2) lower than `trim_only`, so
  one full GC added only a small PSS anon increment over trim alone while
  removing significant JS heap.
- Parent PSS anon stayed ~15.0–15.4 MiB in every arm/sample (parent PSS file
  ~4.5–7.3 MiB with page-cache noise; parent RSS ~60.1–60.6 MiB); parent
  GC/trim counts were 0. App PSS file changed little (~13.8–22.8 MiB noise);
  app RSS tracked app PSS anon.

| Trial | Arm | heap used after_2s → after_action | heap committed after_2s → after_action | external B | arrayBuffers B |
|---|---|---:|---:|---:|---:|
| r01 | `no_action` | 112.80 → 112.81 MB | 248.78 → 248.78 MB | 41,479,854 | 587,893 |
| r02 | `trim_only` | 114.55 → 114.58 MB | 250.12 → 250.12 MB | 41,479,854 | 587,893 |
| r03 | `gc_then_trim` | 130.52 → 93.65 MB (−36.88) | 249.45 → 239.85 MB (−9.60) | 41,479,854 | 587,893 |
| r04 | `gc_then_trim` | 126.65 → 88.13 MB (−38.52) | 249.02 → 235.23 MB (−13.79) | 41,473,215 | 587,893 |
| r05 | `trim_only` | 106.76 → 106.79 MB | 257.39 → 257.39 MB | 41,473,215 | 587,893 |
| r06 | `no_action` | 131.35 → 131.36 MB | 250.23 → 250.23 MB | 41,479,854 | 587,893 |

External and arrayBuffers were effectively unchanged across all samples/arms;
`trim_only` did not collect JS heap, while `gc_then_trim` reduced heap used
and committed as expected before trim.

### Allocator evidence (`malloc_trim(0)` / `mallinfo2`)

| Trial | Arm | trim return | trim ms | gc ms | trigger wall s | arena before → after B | fordblks before → after B | keepcost before → after B | uordblks before → after B | hblkhd |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| r02 | `trim_only` p1 | 1 | 5.398 | — | 0.016 | 151,666,688 → 144,195,584 | 87,769,312 → 80,298,064 | 7,473,088 → 1,984 | 63,897,376 → 63,897,520 | 19,812,352 |
| r03 | `gc_then_trim` p1 | 1 | 6.160 | 26.451 | 0.056 | 150,589,440 → 144,166,912 | 86,742,592 → 80,650,240 | 6,424,512 → 1,984 | 63,846,848 → 63,516,672 | 19,812,352 |
| r04 | `gc_then_trim` p2 | 1 | 5.817 | 24.470 | 0.041 | 152,580,096 → 145,108,992 | 88,335,152 → 81,224,624 | 7,472,736 → 1,632 | 64,244,944 → 63,884,368 | 19,812,352 |
| r05 | `trim_only` p2 | 1 | 6.294 | — | 0.016 | 150,941,696 → 143,470,592 | 86,773,504 → 79,301,952 | 7,473,088 → 1,984 | 64,168,192 → 64,168,640 | 19,812,352 |

- Every trim returned **1** (released memory), `keepcost` collapsed from
  ~6.4–7.5 MB to ~1.6–2.0 KB, and `arena`/`fordblks` shrank by ~7.1–7.5 MB.
  `hblks/hblkhd` mmap storage (~19.8 MB) stayed unchanged; `uordblks` was
  essentially unchanged by trim alone. The much larger ~58–65 MB PSS anon
  drop is consistent with glibc releasing resident free pages inside its
  arena (madvise/trim) rather than only the top-chunk `arena` decrease.
- In `gc_then_trim`, the `mallinfo2` snapshot after GC but before trim showed
  small allocator free-space changes (e.g. r03 `uordblks` 63,846,848 →
  63,512,944; `fordblks` 86,742,592 → 87,076,496; `arena` unchanged at
  150,589,440); trim then dropped `arena`/`fordblks`/`keepcost` as above.
- After turn 26, all trials continued: 26/26 markers/requests/responses and
  clean `/exit`; app PSS anon rose from post-trim lows (~22–27 MiB) as turn 26
  allocated, but remained below pre-action in trim arms (e.g. r02 376,940 vs
  413,800; r03 372,932 vs 412,772; r04 398,144 vs 439,172; r05 397,264 vs
  435,876).

### Smoke result (1 turn + turn 2, 1000 lines)

`results/trim_smoke_summary.json` passed all checks (3/3 trials, 2/2 markers
and requests each, clean exits, addon/glibc/allocator checks):

| Trial | Arm | app anon before → after_2s → action → +1s → +5s → +26 (KiB) | trim/gc code+count | heap used 2s→action MB |
|---|---|---|---:|---:|
| r01 | `no_action` | 317,340 → 318,280 → 318,280 → 318,280 → 318,280 → 325,816 | — / 0/0 | 101.86 → 101.87 |
| r02 | `trim_only` | 307,236 → 308,136 → 293,708 → 294,116 → 294,700 → 322,452 | 1 / trim1 gc0 | 101.75 → 101.78 |
| r03 | `gc_then_trim` | 303,236 → 303,600 → 289,024 → 289,536 → 289,856 → 317,148 | 1 / trim1 gc1 | 101.63 → 68.55 |

### Stop decision

`stop_if_ineffective_rule` in the summary: if every `trim_only` /
`gc_then_trim` trial failed to reduce app PSS anon by at least 8 MiB after
2 s → +1 s, stop and document trim as ineffective. **Not triggered here
(`stop_if_ineffective_triggered: false`)**: both passes and both trim arms
released ~58–65 MiB app PSS anon, and trim reduction persisted at +1/+5 s.
So allocator free-page retention is supported in this fixture; do **not**
stop the investigation as ineffective, but also keep this opt-in only: no
normal-app enablement, no automatic behavior and **no performance claims**
(`claim_of_benefit: false`, `performance_claims: false`).

## Limitations

- Small shared-host diagnostic (one trial per arm/pass, 6 full trials in
  reversed order); exploratory, not statistical proof or production policy.
- Real untouched Copilot `1.0.63` on embedded Node `v24.22.1`, synthetic
  loopback Anthropic replies only; no real inference, credentials, tools or
  summary-quality evaluation.
- The addon exposes only explicit glibc `malloc_trim`/`mallinfo2`/glibc info
  and is loaded only by the opt-in preload; normal application behavior is
  unchanged and never enabled.
- The 25 ms private-file polling in app and parent is identical across arms;
  trigger wall includes that polling latency (~16 ms trim, ~41–56 ms
  gc_then_trim) while actual calls took ~5.4–6.3 ms trim and ~24.5–26.5 ms
  GC.
- `malloc_trim(0)` acts on glibc malloc arenas; mmap/native/V8/allocator
  storage outside those arenas (including `hblkhd` ~19.8 MB) is not trimmed.
  PSS/RSS are sampled, not a leak proof; parent is passive control and only
  the app isolate runs the action.
- Control `no_action` has no trigger event: its `after_action` anchor is the
  `after_2s` sample (actual offsets stored). No raw reply/request text, file
  paths or credentials are stored; private files live only in the disposable
  root.
