# F5/F6: owned long-context terminal/transcript host

This directory is an owned benchmark of two compatible transcript hosts for
Node 20 and Bun 1.5.0. It does not modify the upstream Claude Code host or any
other `acquire/` files. Both hosts consume the deterministic 650-turn workload
shaped like `acquire/terminal.py`: each turn has a `CTXMARK_####` user line and,
after turn 0, a ```` ```ts ```` code block with 1,000 generated `const record_*`
lines and an `ENDREPLY####` marker. The HTTP/terminal emulator from the
upstream experiment is not started here; the measured unit is the transcript
host's append/scroll behavior.

## Files

| File | Role |
|---|---|
| `workload.mjs` | Deterministic 650-turn generator matching the terminal.py response shape |
| `core.mjs` | Shared Unicode width, tab expansion, wrapping, tokenizer, ANSI renderer, viewport canonicalization and metrics |
| `baseline.mjs` | Baseline host: keeps every message, parsed code block, token, wrapped layout row, rendered row and the full transcript string in JS memory |
| `optimized.mjs` | Disk transcript with CRC-framed records and byte-offset index, on-demand viewport + bounded read-ahead, incremental line layout, byte-capped LRUs |
| `lru.mjs` | Byte-accounted LRU with explicit max bytes, peak bytes, hit/miss/eviction/oversized counters |
| `reference.mjs` | Independent direct viewport renderer from regenerated workload turns used to check both hosts |
| `measure.mjs` | One measurement process (`--host baseline|optimized`), with `--expose-gc`, `/proc/self/smaps_rollup`, `process.memoryUsage()` after `gc()`, per-append/per-scroll timing and checkpoint digests |
| `run.mjs` | Spawns separate test and measurement processes for Node and Bun, compares all digests/cache bounds/assertions, writes `report.json`, runs lint |
| `test.mjs` | Edge-case parity, cache-bound/eviction, reference parity and negative tests |
| `lint.py` | Node syntax checks, source style checks, Python AST/style checks and report invariant validation |
| `report.json` | Full measurements, growth records, digests, assertions, tests and lint result |
| `results/` | Raw per-process measurement/test/lint records |

## Optimized host design

- **Disk transcript + byte-offset index.** Each appended turn is one CRC32-
  framed UTF-8 JSON record (`magic`, payload length, checksum) in a temporary
  `transcript.otp`. The in-memory index stores only `{turn, byteOffset,
  byteLength, payloadLength, startGlobalLine, lineCount}` per turn. No message,
  parsed block, token or rendered transcript is retained in JS memory.
- **Visible viewport + bounded read-ahead.** A scroll resolves its turn/global
  line, reads only that turn's record (plus a bounded turn LRU), materializes
  at most `rows + READ_AHEAD_LINES` (`40 + 16 = 56`) logical lines, and scans
  fence state without parsing code line content. Only the visible rows are
  rendered; read-ahead geometry is bounded to 16 extra lines.
- **Incremental layout.** Wrapping geometry, expanded wrapped rows, tokens and
  ANSI rendered strings are computed per line and cached independently.
- **Explicit LRU caps.** `tokens`, `layout`, `wrapped` and `rendered` each have
  a 128 KiB cap (`maxCacheBytes = 524,288` aggregate), with byte-estimated
  entries, LRU eviction, peak tracking and oversized-entry refusal. A separate
  bounded turn-record cache is capped at 256 KiB. `report.json` records hits,
  misses, evictions, current/peak/max bytes per cache.
- **No full transcript concatenation.** The optimized host never builds the
  full rendered transcript string; the baseline does.

The baseline precomputes all wrap/highlight/render work at append time, so its
scroll is a fast slice of resident rows (about 0.02–0.05 ms) while its memory
grows with the whole session. The optimized host trades that for bounded
on-demand disk/parse/layout work at scroll time (about 0.45–0.6 ms) and a
bounded cache footprint. Both produce byte-identical rendered viewport text
and line metrics (widths, cells, kinds, row spans, line references).

## Measured results (`report.json`, 650 turns × 1,000 lines, 120×40)

All measurements are from separate child processes, each run with
`--expose-gc`. Memory is sampled after `gc()` from `/proc/self/smaps_rollup`
(PSS/RSS KiB) and `process.memoryUsage()`; times use `process.hrtime.bigint()`
around host append/scroll calls. Node `v20.5.1`, Bun `1.5.0`.

| Runtime / host | Final PSS | Final RSS | Live heap | Append total (650) | Scroll median | Sweep median |
|---|---:|---:|---:|---:|---:|---:|
| Node baseline | 2,594,536 KiB (2,533.7 MiB) | 2,614,328 KiB | 2,415.0 MiB | 5,134.9 ms (8.1 ms median) | 0.025 ms | 0.046 ms |
| Node optimized | 73,285 KiB (71.6 MiB) | 93,112 KiB | 5.51 MiB | 243.8 ms (0.35 ms median) | 0.453 ms | 0.586 ms |
| Bun baseline | 3,980,940 KiB (3,887.6 MiB) | 3,983,228 KiB | 3,442.7 MiB | 4,054.6 ms (5.7 ms median) | 0.023 ms | 0.047 ms |
| Bun optimized | 53,177 KiB (51.9 MiB) | 55,456 KiB | 2.79 MiB | 150.4 ms (0.20 ms median) | 0.448 ms | 0.658 ms |

Growth checkpoints (`turns` 0, 100, …, 650) are recorded with PSS, RSS,
anonymous/file PSS, heap bytes, a canonical viewport digest over the sampled
scroll positions, and the independent reference digest. All 8 checkpoints match
across all four processes; final sweep digests also match. Node and Bun
optimized hosts parsed only 4,110 logical lines total versus 651,598 document
logical lines (max 56 parsed lines per scroll, equal to `rows + read-ahead`).

Baseline retention at final (Node): 650 messages, 649 code blocks
(33,661,417 code characters), 10,386,598 tokens, 651,598 wrapped/rendered rows
and a 103,807,337-byte full rendered transcript. Optimized disk transcript:
35,675,894 bytes across 650 indexed records; 63 record reads / 3,064,271 bytes
read (the rest served from the bounded cache).

Cache counters were identical across Node and Bun (deterministic inputs):
4,183 hits, 11,089 misses, 9,155 evictions, 0 oversized entries; peak aggregate
cache bytes 523,888 ≤ 524,288, each per-cache peak ≤ 131,072, turn-cache peak
209,196 ≤ 262,144. Each cache ended within its byte cap.

## Correctness and negative checks

- `test.mjs` passes 9/9 tests in both Node and Bun:
  - Unicode widths: CJK/emoji wide, combining/ZWSP/ZWJ/variation selector
    zero-width, surrogate pairs, tab stops and tab-induced wrapping.
  - Edge-case parity: wide/invisible characters, long lines, empty lines,
    tabs, fences, unicode code, with column widths 1, 2, 7, 10, 80, 120 and
    multiple row counts. Viewport text and every line metric are identical.
  - Workload reference parity across sampled scroll positions.
  - LRU cap/eviction/oversized tests and host-level cache hit/miss/eviction and
    aggregate byte-cap tests.
  - Negative controls: invalid dimensions/scroll/append arguments, duplicate
    or non-sequential turns, scroll on empty host, cache argument errors,
    closed host, corrupted record checksum/magic, truncated record and bad
    byte-offset index.
- `run.mjs` asserts all 35 report invariants (separate-process parity, reference
  matches, growth checkpoints, cache caps, bounded read-ahead, disk index,
  baseline retention, memory reduction, tests). `lint.py` passes 51 checks.

## Reproduction

From the repository root (Linux; `/proc/self/smaps_rollup` required):

```sh
P=ozma/scripts/intent_pilot/claude_bench/acquire/presentation
BUN=/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun

# Full tests + four measurement processes + report.json + lint
node "$P/run.mjs" --turns 650 --lines 1000 --rows 40 --cols 120

# Or individual checks
node --expose-gc "$P/test.mjs"
"$BUN" --expose-gc "$P/test.mjs"
python3 "$P/lint.py" --report "$P/report.json"
```

`run.mjs` defaults to 650 turns, 1,000 lines, 40 rows, 120 columns and invokes
`node --expose-gc measure.mjs` / `$BUN --expose-gc measure.mjs` separately for
baseline and optimized. Raw child results are under `results/`; the summary and
all embedded measurements are in `report.json`.
