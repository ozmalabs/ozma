# F1/F7: owned JS-host retained-memory attribution

This directory isolates **retained memory and allocation amplification** for the
same generated 650-turn session shape used by
[`../terminal.py`](../terminal.py), in deterministic **Node 20** and **Bun
1.5.0** host processes owned by this experiment.

> **Honesty boundary:** these are owned JS hosts, **not installed Claude Code or GitHub Copilot**. No installed CLI, terminal emulator, model server, upstream
> checkout, tool execution, credential or network call is used. The numbers
> below attribute representations in an owned host and do not claim to measure
> proprietary CLI internals.

## Workload and cases

Each turn has a user prompt `CTXMARK_xxxx generate a sample` and the
`acquire/terminal.py` synthetic reply:

- turn 0: `ENDREPLY0000` only;
- turns 1..650: one ```` ```ts ```` block containing 1,000 lines of
  `const record_<turn>_<j> = {name:"sample", count:<j*13>};` followed by
  `ENDREPLYxxxx`.

Measured totals (independently computed by Python and matched by every host):

| Quantity | Value |
|---|---:|
| Turns | 651 (0..650) |
| Response bytes | 33,728,412 (32.166 MiB) |
| Transcript bytes (prompt + newline + reply + newline) | 33,749,244 |
| Code blocks / code lines | 650 / 650,000 |
| Physical response lines | 651,951 |
| Transcript SHA-256 | `56195ccef30ae384012e7daf1e42a65c85b0adc386e2b4a08ea3dc0347521b95` |

Five retention cases run in **separate processes** per runtime:

1. `raw_strings` — retains only raw UTF-8 prompt/reply strings in an array.
2. `parsed_messages` — retains parsed user/assistant message objects and code
   block/text block objects.
3. `token_arrays` — retains parsed blocks plus per-line highlight token arrays
   (13 non-whitespace + 4 whitespace tokens per generated line = 11,050,000
   token objects total; whitespace tokens keep exact text reconstruction).
4. `layout_rows` — retains full layout rows with line/column metadata after
   line splitting and wrapping (width 120; generated lines are at most 53
   characters, so no workload line wraps; wrapping is covered by self-test).
5. `viewport_only` — bounded baseline retaining only the last 40 layout rows
   in a ring; full-transcript digest is accumulated while streaming.

## Measurement method

- Every case process is run with `--expose-gc`; two full `global.gc()` calls
  (or `Bun.gc(true)` fallback) precede each checkpoint snapshot.
- Live JS heap is `process.memoryUsage().heapUsed` after GC, with Bun
  `bun:jsc heapStats().heapSize` also recorded.
- RSS is from Linux `/proc/self/smaps_rollup` (`Rss`) and process
  `memoryUsage().rss`; PSS is `/proc/self/smaps_rollup` `Pss`/`Pss_Anon`/`Pss_File`.
- Checkpoints are turns `0, 100, 200, 300, 400, 500, 600, 650`.
- Every turn verifies exact response SHA-256, UTF-8 bytes, physical line count,
  code block count and code line count. Full cases reconstruct the entire
  transcript from retained state and compare to the independent Python digest
  and byte count; `viewport_only` streams the digest and still checks each
  turn. All cases compute a per-turn check chain and final visible-viewport
  digest; parity is checked across all 10 runtime/case runs.
- Tests/lint validate host self-tests, representation roundtrips, wrap/tail
  parity, report invariants and raw sample completeness.

## Retention results (turn 650, MiB)

Raw per-checkpoint samples (including `smaps_rollup.raw_kib`, process memory raw
dict, digests, counts and retained structure counts) are embedded in
[`report.json`](report.json) under
`retention.cases.<runtime>.<case>.samples`.

| Runtime | Case | Live heap | RSS | PSS | Heap growth from T0 | Heap / 32.17 MiB replies |
|---|---|---:|---:|---:|---:|---:|
| node | raw_strings | 35.31 | 110.90 | 107.49 | 32.34 | 1.10× |
| node | parsed_messages | 35.58 | 111.17 | 107.89 | 32.60 | 1.11× |
| node | token_arrays | 669.90 | 759.12 | 755.97 | 666.93 | 20.83× |
| node | layout_rows | 101.68 | 188.62 | 185.87 | 98.71 | 3.16× |
| node | viewport_only | 3.17 | 63.75 | 59.35 | 0.20 | 0.10× |
| bun | raw_strings | 33.21 | 76.12 | 75.28 | 32.35 | 1.03× |
| bun | parsed_messages | 33.49 | 86.19 | 85.58 | 32.62 | 1.04× |
| bun | token_arrays | 633.30 | 802.84 | 801.81 | 632.44 | 19.69× |
| bun | layout_rows | 98.01 | 163.88 | 163.54 | 97.14 | 3.05× |
| bun | viewport_only | 1.06 | 36.11 | 36.01 | 0.20 | 0.03× |

Incremental live JS heap after GC (MiB):

| Case | Runtime | T0 | T100 | T200 | T300 | T400 | T500 | T600 | T650 |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| raw_strings | node | 2.97 | 7.92 | 13.00 | 17.89 | 22.86 | 27.84 | 32.82 | 35.31 |
| raw_strings | bun | 0.85 | 5.82 | 10.81 | 15.79 | 20.77 | 25.74 | 30.72 | 33.21 |
| parsed_messages | node | 2.98 | 7.98 | 13.09 | 18.02 | 23.03 | 28.05 | 33.07 | 35.58 |
| parsed_messages | bun | 0.87 | 5.90 | 10.93 | 15.94 | 20.96 | 25.97 | 30.99 | 33.49 |
| token_arrays | node | 2.98 | 105.25 | 207.97 | 310.58 | 413.25 | 515.91 | 618.57 | 669.90 |
| token_arrays | bun | 0.86 | 98.26 | 195.54 | 292.83 | 390.10 | 487.38 | 584.66 | 633.30 |
| layout_rows | node | 2.98 | 18.03 | 33.45 | 48.43 | 64.07 | 78.23 | 94.60 | 101.68 |
| layout_rows | bun | 0.87 | 16.07 | 31.47 | 46.76 | 60.92 | 76.76 | 90.92 | 98.01 |
| viewport_only | node | 2.97 | 3.13 | 3.33 | 3.16 | 3.16 | 3.17 | 3.17 | 3.17 |
| viewport_only | bun | 0.86 | 1.05 | 1.06 | 1.06 | 1.06 | 1.06 | 1.06 | 1.06 |

Incremental Linux PSS (MiB):

| Case | Runtime | T0 | T100 | T200 | T300 | T400 | T500 | T600 | T650 |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| raw_strings | node | 38.4 | 58.7 | 70.7 | 87.5 | 93.7 | 99.9 | 104.7 | 107.5 |
| raw_strings | bun | 21.5 | 39.2 | 47.7 | 58.6 | 64.5 | 69.9 | 75.2 | 75.3 |
| parsed_messages | node | 38.5 | 62.4 | 75.0 | 88.3 | 94.4 | 99.8 | 105.2 | 107.9 |
| parsed_messages | bun | 21.6 | 40.5 | 50.0 | 62.7 | 74.9 | 80.4 | 85.8 | 85.6 |
| token_arrays | node | 38.4 | 179.1 | 281.6 | 387.2 | 494.4 | 599.4 | 702.5 | 756.0 |
| token_arrays | bun | 21.6 | 159.0 | 291.8 | 405.6 | 519.4 | 635.6 | 751.0 | 801.8 |
| layout_rows | node | 38.4 | 80.8 | 105.5 | 124.2 | 142.2 | 156.1 | 178.9 | 185.9 |
| layout_rows | bun | 21.5 | 55.7 | 88.0 | 113.1 | 129.5 | 147.5 | 163.2 | 163.5 |
| viewport_only | node | 38.4 | 50.7 | 58.7 | 58.8 | 58.8 | 58.9 | 58.8 | 59.3 |
| viewport_only | bun | 21.5 | 35.2 | 36.3 | 36.4 | 36.1 | 36.2 | 36.4 | 36.0 |

## Verification and output parity

- Independent Python reference transcript digest and byte count match all 10
  runtime/case runs.
- `turns_verified = 651` for every run: **6,510 per-turn verifications** in
  total.
- All 10 runs share turn-chain digest
  `d1959e4a09d8bfa840855154b440f6808d03d000deaaf4da93d9c4e23568afc2` and
  final viewport digest
  `535ad45e8ede14a446adf8a4a8d2a8f67dea0bd999e1d75cabc4014df1aaa0c9`.
- Full cases reconstruct the transcript from retained state with the reference
  digest/bytes. `viewport_only` streams the digest and its ring never exceeds
  40 rows at any checkpoint (T0 has 2 rows; T100..T650 have 40).
- Host self-test passes 44 checks in both Node 20.5.1 and Bun 1.5.0, including
  Unicode/wrap roundtrips, tail-vs-full viewport parity, mini end-to-end
  parity across all five cases, and all allocation representation roundtrips.

## Allocation-amplification sub-experiment

Separate smaller process per runtime/body/representation cell (24 cells),
deterministic payloads of ~1 MiB UTF-8 (1,048,607–1,048,779 bytes). Primary
ratio is **retained live JS heap after full GC per UTF-8 payload byte**
(`Node: process.memoryUsage().heapUsed`; Bun: `bun:jsc heapStats().heapSize`,
with `heapUsed` also recorded). Pre-GC heap and peak RSS growth are also in
[`report.json`](report.json) under `allocation.cells[]` raw snapshots.

| Body | Representation | Node retained | Bun retained | Node pre-GC heap | Node peak RSS | Bun peak RSS |
|---|---|---:|---:|---:|---:|---:|
| plain_text | raw_string | 2.25× | 2.03× | 4.82× | 10.14× | 11.06× |
| plain_text | message_objects | 2.25× | 2.03× | 4.94× | 10.09× | 11.44× |
| plain_text | token_arrays | 24.85× | 23.14× | 26.76× | 38.21× | 33.56× |
| plain_text | layout_rows | 3.20× | 2.99× | 5.63× | 11.99× | 13.31× |
| code_block | raw_string | 1.25× | 1.04× | 4.41× | 10.00× | 12.19× |
| code_block | message_objects | 1.03× | 1.04× | 4.33× | 10.10× | 13.31× |
| code_block | token_arrays | 21.71× | 20.76× | 23.77× | 35.13× | 32.62× |
| code_block | layout_rows | 2.92× | 2.87× | 6.77× | 12.42× | 15.94× |
| tool_result_json | raw_string | 2.24× | 2.05× | 6.34× | 11.76× | 11.25× |
| tool_result_json | message_objects | 3.47× | 1.89× | 7.72× | 12.44× | 12.00× |
| tool_result_json | token_arrays | 11.93× | 10.93× | 15.02× | 28.10× | 25.31× |
| tool_result_json | layout_rows | 2.78× | 2.82× | 7.67× | 12.53× | 14.06× |

Notes: the plain-text payload includes occasional em dash/café Unicode, making
Node's retained raw string UTF-16-sized (2 bytes/char); JSON `message_objects`
uses `JSON.parse` to retain the parsed object graph. Bun's pre-GC heap counter
can remain stale until a GC runs for allocations below its GC threshold (shown
as 0.00× in raw report samples); Bun's retained ratio and RSS growth are the
reliable comparison there. These are retained/observed-growth ratios, not a
cumulative allocator-byte trace; neither runtime exposes a portable cumulative
allocated-byte counter in these owned runs.

## Reproduction

Environment used: Node `v20.5.1`, pinned Bun `1.5.0` at
`/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun`, Linux x86-64
(one sequential run per process; full run ~10.6 s here).

```sh
cd ozma/scripts/intent_pilot/claude_bench/acquire/attribution
python3 run.py                     # writes report.json with raw samples
python3 -m unittest discover -s tests -v
python3 lint.py
```

Direct host examples:

```sh
node --expose-gc host.mjs --mode self-test
/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun --expose-gc host.mjs --mode self-test
node --expose-gc host.mjs --mode retention --case token_arrays --turns 650 --lines 1000
node --expose-gc host.mjs --mode alloc --body code_block --rep token_arrays --target-bytes 1048576
```

`run.py` accepts `--node`, `--bun`, `--turns`, `--lines`, `--width`,
`--viewport`, `--checkpoint-every`, `--target-bytes` and `--output` for smaller
local runs.

## Files

- `host.mjs` — deterministic generator, five representation cases, tokenizers,
  layout/wrap helper, exact per-turn verification, GC/memory sampling and
  allocation sub-experiment.
- `run.py` — separate-process orchestration, independent Python reference,
  parity/report validation, writes `report.json`.
- `tests/test_attribution.py` — reference, report-invariant and host self-test
  checks.
- `lint.py` — syntax/static checks, self-tests, report invariants and tests.
- `report.json` — raw incremental samples plus summaries and parity results.

## Limits

- Owned synthetic host only; not an installed Claude/Copilot measurement and not
  evidence about proprietary JS object layouts, parser caches or terminal UI.
- One sequential run per case/runtime; sampled checkpoints are after GC, so
  short-lived peaks between checkpoints are not captured.
- Layout wrap uses deterministic UTF-16 code-unit columns, not terminal
  `wcwidth`; the generated workload does not wrap at width 120.
- Token arrays intentionally include whitespace tokens so reconstruction is
  exact; their cost is dominated by JS object/array overhead, not highlighting
  semantics.
- `viewport_only` streams the transcript digest rather than reconstructing the
  dropped history; this is explicitly marked `reconstruction_mode: streaming`.
