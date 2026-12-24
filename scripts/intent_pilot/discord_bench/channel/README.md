# R4–R9 owned-host experiments: Discord-like channel hosts (baseline vs optimized)

Self-contained experiment under `ozma/scripts/intent_pilot/discord_bench/channel/` (no upstream or sibling directories touched).

**Result in one line:** on a deterministic 6,000-message / 39,264-display-row synthetic Discord corpus, the optimized disk-backed, lazily-rendering host passes every budget criterion on both runtimes; **selection = `node-optimized`** (load-phase incremental PSS **12.52 MiB** vs baseline **50.44 MiB**, 4.03× lower; cold-open steady PSS **31.46 MiB** parsing only **128 / 6,000** messages for all 140 reference cases). Runner-up **`bun-optimized`** is faster per scroll (**0.243 ms** vs **0.283 ms** p50) but holds more allocator dirty pages (+26.69 MiB load-phase PSS, +14.84 MiB cold-open steady delta). Both baselines fail the budget.

---

## 1. Contents

```
channel/
  README.md                     this file
  package.json                  ESM package + scripts
  repro.sh                      full reproduction pipeline (corpus -> verify -> 4 hosts -> report -> tests -> lint)
  src/
    host_baseline.mjs           Host A: client-style store retaining all records + eagerly derived content
    host_optimized.mjs          Host B: disk transcripts + byte-offset/row index, lazy viewport parse, byte-capped LRUs
    reference.mjs               independent oracle renderer (no shared renderer/metrics/host imports)
    verify.mjs                  oracle parity runner -> results/parity.json, results/expected.json
    run_host.mjs                measured host process (one variant per --expose-gc process)
    cold_open.mjs               separate --expose-gc child: cold open/reload + steady-state memory
    controls.mjs                negative + corruption controls (run inside every measured process)
    make_report.mjs             aggregates raw results, memory budget, selection -> results/report.json
    shared/                     prng, crc32, errors, width tables, validation, renderer, row-height counter,
                                byte-capped LRU, metrics, memory/timing helpers, metadata loader
    corpus/gen_corpus.mjs       deterministic corpus generator
    corpus/corpus/              generated corpus (channels.json, users.json, messages.jsonl, manifest.json)
  results/
    raw/node-baseline.json      raw per-process measurements
    raw/node-optimized.json
    raw/bun-baseline.json
    raw/bun-optimized.json
    parity.json                 oracle parity evidence (cases, digests, samples)
    expected.json               140 reference cases (text/metrics SHA-256) re-checked inside host processes
    report.json                 aggregated report: raw results + samples + memoryBudget + selection
  tests/run_tests.mjs           self-contained tests (corpus, width/clip, wrap, LRU, mini end-to-end parity, report invariants)
  tools/lint.mjs                dependency-free lint (node --check, style, import resolution, digests, JSON validity)
```

## 2. Corpus (deterministic synthetic Discord-like chat)

* Generator: `src/corpus/gen_corpus.mjs`, **seed `0x5eed2026` (decimal 1592598566)**, mulberry32 PRNG.
* 6 channels, message counts and SHA-256 of each channel's canonical JSONL lines (in corpus order):

| channel | msgs | bytes | channel SHA-256 |
|---|---:|---:|---|
| general | 2000 | 602,711 | `0fb8cf4209081d6c27bc225830aab02a2443b76eb5ba9b30ac6594cdbee16044` |
| dev | 1500 | 520,008 | `5f4c0cbdfc834ce61676e35b3fe53a14c724b77d582bac7cc577f080b4c0b861` |
| unicode-zoo | 1000 | 387,778 | `6ffdb0436b02a8c69ac1ca7f468db7bd4607791489d1d3d5ffe7ea1d3dfcbc30` |
| media | 700 | 228,129 | `04a10ce5a3870c3316397aa25e33fe05d85444fd9d17ca766c287b8273a6b699` |
| random | 500 | 148,983 | `b94d2ece5a45eab766830a740dec8773306f8971d5077697c9278bc3f5025e77` |
| announcements | 300 | 106,299 | `f819618089a59068c82062ea3dbc85b491c7ad3da8ea259c3c46b6f3cbc4954c` |

* `messages.jsonl`: **6,000 messages, 1,993,908 bytes, SHA-256 `e93640df78b6a351178fbb5329568bdd3d5289b8e8525455f51174aebf894dd2`**. Seed + all digests are in `src/corpus/corpus/manifest.json`; every measured process re-verifies the corpus SHA-256 before running.
* Interleaved deterministic schedule (50 cycles × 120 messages, each cycle a shuffled multiset of channel weights 40/30/20/14/10/6) so checkpoints at 100/500/1000/2000/5000 cover all channels.
* Mix: `plain` 1938, `markdown` 1624, `code` 891, `embed` 782, `attachment` 765; 1,141 replies (always to an earlier message in the same channel, incl. replies to code/embed/attachment/wide-char targets), 2,150 messages with reactions (1–7 distinct emoji), 682 with resolved mentions, 705 with channel refs, 1,150 non-ASCII, 1,145 wide-character messages, 85 messages > 512 chars (4–9 paragraphs, up to ~2.6 KB), 770 multi-line, 1,972 flagged edited/pinned.
* Renderer features: inline markdown (`**bold**`, `*italic*`, `~~strike~~`, `` `code` ``, `[label](url)`, `<@id>`/`<@!id>` mentions, `<#channel>` refs, malformed markers), fenced code blocks highlighted per line (js/py/rust/sh/json/txt keyword/string/number/comment/ident/ws/punct tokens; 3–45 lines), embeds (title/description/fields/footer, CJK/RTL/emoji variants), attachments (image previews with dims, non-image ext previews, FNV-1a preview pattern, unicode/space filenames, sizes 512 B–1.4 GiB), reactions sorted by code unit, replies with a 40-cell snippet of the target's rendered preview.
* Unicode zoo (`unicode-zoo`, 1,000 msgs): CJK/Japanese/Korean unbroken text, Hangul, fullwidth forms (incl. U+3000), emoji + ZWJ families + skin-tone + keycap + VS16, combining marks (`e\u0301`), RTL Arabic/Hebrew, zero-width space, long unbroken URLs, 40+ emoji reaction rows, embeds with mixed scripts.

## 3. Hosts (compatible ES modules)

Both export `export async function createHost(options)` with the same result shapes:

```js
const host = await createHost({ corpusDir, dataDir?, mode?, cacheCaps? }); // optimized requires dataDir; baseline mode 'fresh' only
await host.appendMessage(msg);      // validates first; atomic on rejection (HostError.code)
const fin = host.finalize();        // { channels, totalMessages, totalRows, perChannel }
await host.switchChannel(id);       // { channel, messageCount, totalRows, indexBytes, cold }
host.renderViewport(channel, scrollLine, rows, cols); // -> { text, metrics }
host.getStats(); host.close();
// optimized extra: host.verifyChannel(id) full-file CRC check
```

**Layout contract (shared by both hosts and mirrored independently in `reference.mjs`):**
* Every message renders to display rows wrapped at a canonical **72-cell** width (`WRAP_WIDTH`); each message yields: optional 1-row reply line (`↳ @handle: "snippet"`, proven ≤ 67 cells), header (`HH:MM @handle [BOT][ [edited]][ [pinned]]`), wrapped body rows, code block (head/gutter-wrapped highlighted lines/footer), embed rows, attachment preview rows, reaction rows.
* `renderViewport(channel, scrollLine, rows, cols)` returns the slice `[scrollLine, min(totalRows, scrollLine+rows))` of rows, each **clipped to `cols` cells** (if a row overflows, prefix within `cols-1` cells + `…`; wide chars are never split and combining marks stay attached). `rows ∈ 1..200`, `cols ∈ 8..400`, `scrollLine ∈ 0..totalRows-1` (validated, typed `INVALID_ARGUMENT` / `RANGE_SCROLL` / `UNKNOWN_CHANNEL`).
* Returned `metrics`: `{ channel, scrollLine, rows, cols, totalRows, channelMessages, firstLine, lastLine, clippedRows, maxRowCells, textChars, textBytes, digest (sha256 of text), counts { codeLines, tokens, embeds, attachments, reactionTypes, reactionTotal, replies, mentions } }` where `counts` sum over all messages overlapping the visible line range.

**Host A — baseline client-style store (`host_baseline.mjs`).** Mimics a Discord client whose DOM is **already virtualized**: it never compares full-DOM nodes. At ingest it validates and retains every parsed record and eagerly derives: body/code token arrays per message (`bodyTokenArrays 6000`, `tokenSpans 92702`, `codeLines 7920`), all rendered rows (`39264` rows, `rowBytes 2,045,649` estimated), embed parts (`782`), attachment previews (`1004` previews / `2008` lines), reaction maps (`2150` maps / `5535` entries), reply links (`1141`), per-channel message index, row-start index, previews and ID maps. `renderViewport` slices retained rows, clips them to `cols`, sums retained counts, hashes text. `switchChannel` is a validated pointer change.

**Host B — optimized lazy host (`host_optimized.mjs`).**
* **Disk transcripts:** at ingest, validated records are serialized and appended to `<dataDir>/t/<channel>.log` (JSONL, one record per line) with per-record CRC-32. No parsed records or derived content are retained. Row heights are computed transiently by an allocation-light counter (`shared/rowheight.mjs`, verified equal to full rendering for all 6,000 messages) to build a cumulative row index.
* **Binary byte-offset index** `<dataDir>/i/<channel>.idx` (28-byte header: magic `OZMACH01`, version, n, totalRows, payloadBytes, transcriptCrc32; then `offsets[n] u32`, `lengths[n] u32`, `rowStarts[n+1] u32`, `crcs[n] u32`, sorted ID table `n × (8-byte id + u32 idx)`, CRC-32 trailer over the whole index). Sizes: general 56,036 B (2,000 msgs), dev 42,036, unicode-zoo 28,036, media 19,636, random 14,036, announcements 8,436; transcripts total 1,993,908 B. Manifest at `<dataDir>/manifest.json`.
* **Lazy channel switching:** at most one active channel: transcript fd + validated index copy. Switching loads and CRC-validates the target index (magic/version/header vs manifest, trailer CRC, offset chain, monotonic rowStarts, sorted ID table), closes the previous fd, and drops the previous index. `renderViewport` auto-switches if needed.
* **Viewport parsing:** binary search on `rowStarts` finds messages overlapping `[scrollLine, end]`; only those are read via `pread` (offset+length), CRC-checked, JSON-parsed, validated, and rendered. Bounded **read-ahead = 4** following messages are parsed into the message cache. Rendering checks rendered row count against the index and fails `CORRUPT_INDEX` on mismatch.
* **Five byte-capped LRU caches** (`shared/lru.mjs`) keyed by channel + message/target ID: `messages` (raw record; 64 KiB / 256 entries), `tokens` (body blocks + code token spans; 64 KiB / 512), `rows` (rendered rows + counts; 128 KiB / 256), `embeds` (embed rows; 32 KiB / 128), `replies` (resolved reply line per target; 32 KiB / 256). Every set enforces byte and entry caps, tracks `hits, misses, puts, evictions, oversizeSkips, peakBytes, peakEntries, budgetViolations`. Reply targets are resolved by binary search of the sorted ID table + record read, so reply previews are cached by target ID (not eagerly retained).
* **Counters:** `parsedMessages`, `rowsComputed`, `viewportCalls`, `readAheadMessages`, `maxMessagesParsedPerViewport`, `diskReads`, `diskBytesRead`, `indexLoads`, `channelSwitches`, `replyLookups`.

## 4. Independent reference (`src/reference.mjs`)

Does **not** import `shared/render.mjs`, `shared/metrics.mjs`, or either host (only the Unicode width range *data* and corpus files). It implements its own width lookup, inline markdown scanner, per-language code highlighter, wrapper, clipping, embed/attachment/reaction/reply rendering, counts and metrics, using the naive path: load the entire corpus, render every row eagerly, slice and clip for viewports. `src/verify.mjs` compares baseline vs optimized vs reference on **9,378 cases**:

* 432 grid-fixed cases (all channels × cols {24,40,64,72,80,120} × rows {24,30,36,40} × fixed scroll positions 0, 1, 7, 35, 36, rows-1, 25%, 50%, 75%, total-rows, total-2, total-1);
* 144 grid-random cases; 2,313 stride-17 cases across every channel with rotating shapes;
* **6,489 exhaustive cases = every single scrollLine (0…6488) of `unicode-zoo`** at rows=24, cols=48.

Result: `textMatched = 9,378 / 9,378`, `metricsMatched = 9,378 / 9,378`, `rowHeightHelperMismatches = 0`, `allEqual = true`, oracle verify time ≈ 2.06 s (includes host loads). Digest of the 1,695 viewport-benchmark digests is identical for all four variants: `7913e68cc08f4d663e03aadb01ac223e04ba37ccfd2b100bb7bcd6d4eb753ef1`.

## 5. Measurement method

* Runtime versions used: **Node v20.5.1** (`/usr/bin/node`), **Bun 1.5.0** (`/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun`, reports node-compat v26.12.1). Linux x64.
* Every measured host variant runs in its **own process launched with `--expose-gc`** (`run_host.mjs`), so baseline/optimized never share a heap. `src/cold_open.mjs` is a further separate `--expose-gc` child per variant for cold-open/reload and steady-state memory. `measureMemory()` forces two GCs, reads `process.memoryUsage()` (RSS/heapTotal/heapUsed/external/arrayBuffers) and `/proc/self/smaps_rollup` (`Pss`, `Private_Dirty`, `Anonymous`). Memory unit MiB (1024²).
* Ingest reads `messages.jsonl` (2.0 MB) once in the harness and calls `appendMessage(JSON.parse(line))` for all 6,000 messages; checkpoints are taken after messages **100, 500, 1000, 2000, 5000, 6000** (6,000 = end of ingest, before finalize). The harness's corpus Buffer is released before the "final" sample taken after `finalize()`.
* **Final PSS/RSS/heap** = after finalize + GC. "Load-phase incremental PSS" = final PSS − PSS immediately after host creation (excludes runtime/modules baseline).
* **Cold open** (`cold_open.mjs`): baseline re-ingests the whole corpus into a fresh process (no on-disk snapshot); optimized opens `manifest.json`, loads no index at create, switches to `general` (index load), renders one viewport, then renders all 140 expected reference cases and verifies SHA-256 text+metrics. "Steady-state" memory is sampled after GC following those 140 cases.
* **Scroll benchmark** (`run_host.mjs`): after 48 warm-up renders, 1,695 timed renders: 480 random (channels/positions uniform, rows {30,36,40}, cols {36,40,64,72,80,120}), 1,095 sequential paging calls (every channel, step 36 rows, cols alternating 80/40), 120 narrow cases (cols {24,28,32}). Median reported overall and by phase; raw per-call timings are in `results/raw/*.json` and `report.json`.
* **Channel switches:** 240 timed `switchChannel` calls (random channels) each followed by a viewport render verified against channel totals; plus a full round-trip control (every channel twice).
* **Controls** (inside every measured process, `src/controls.mjs`): 12 argument/unknown-channel errors (`UNKNOWN_CHANNEL`, `INVALID_CHANNEL` incl. `../general`, `RANGE_SCROLL` for -1 / totalRows / beyond, `INVALID_ARGUMENT` for non-integer scroll, rows 0/201, cols 7/401); channel-switch round trip with digest stability; **17 atomic-ingest negative cases** on a separate tiny host (duplicate id, unknown channel/author, invalid kind, missing text, unexpected field, control char, bad code lang, >60 code lines, missing embed, >6 embed fields, image attachment missing dims, path separator, reply to unknown/self, reaction count 0, bad ts, optimized-only cross-channel reply) verifying typed errors and unchanged retained rows / transcript byte size; **optimized corruption controls on copied data dirs**: flipped byte inside a record (untouched viewport at row 0 still renders; viewport covering target fails `CORRUPT_RECORD`; full `verifyChannel` fails `CORRUPT_TRANSCRIPT`), truncated transcript, missing transcript, flipped index byte, truncated index, index swapped from another channel, invalid manifest JSON, manifest missing channel, clean reopen sanity.
* **Correctness inside measured processes:** 140 reference cases (from `results/expected.json`) are rendered by the main host after final-memory sampling and compared by SHA-256 of text and metrics (140/140 for all four variants).

## 6. Results (from `results/report.json`)

### 6.1 Memory (MiB) — checkpoints are PSS after GC at N ingested messages; `dCreate` = PSS − PSS after host creation

| variant | start PSS | afterCreate PSS | 100 | 500 | 1000 | 2000 | 5000 | final ckpt | **final PSS** | final RSS | final heapUsed | **dCreate PSS** |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| node-baseline | 46.36 | 46.40 | 51.45 | 54.92 | 59.97 | 70.27 | 96.81 | 98.73 | **96.84** | 99.38 | 23.71 | **50.44** |
| node-optimized | 46.31 | 46.43 | 48.70 | 51.87 | 52.37 | 51.80 | 53.11 | 58.25 | **58.95** | 61.47 | 3.97 | **12.52** |
| bun-baseline | 26.30 | 26.57 | 39.48 | 50.70 | 55.04 | 64.05 | 86.27 | 88.03 | **87.19** | 87.39 | 22.15 | **60.62** |
| bun-optimized | 26.19 | 26.50 | 38.25 | 45.29 | 46.85 | 48.41 | 54.48 | 54.50 | **53.19** | 53.68 | 3.63 | **26.69** |

Per-checkpoint dCreate PSS (MiB): node-baseline 5.05 / 8.53 / 13.58 / 23.88 / 50.42 / 52.34; node-optimized 2.26 / 5.44 / 5.94 / 5.36 / 6.67 / 11.82; bun-baseline 12.91 / 24.13 / 28.47 / 37.48 / 59.70 / 61.46; bun-optimized 11.75 / 18.79 / 20.35 / 21.91 / 27.98 / 28.00.

Notes: heapUsed stays tiny for optimized (3.6–4.0 MiB at final) while Node/Bun allocator + JIT dirty pages explain most of its PSS delta; Bun in particular retains more dirty pages during ingest (+26.69 MiB total, +11.75 MiB already at 100 messages) even with 3.6 MiB live heap. Baseline retains 6,000 records + 92,702 token spans + 39,264 rows (2.0 MB row bytes est.) etc. Node baseline saving = **39.1%** final PSS, load increment **4.03×** lower; Bun = **39.0%**, **2.27×** lower.

### 6.2 Cold open / steady state (separate `--expose-gc` child)

| variant | mode | open/load | first switch | first viewport | start PSS | afterOpen PSS (Δ) | steady PSS (Δ from start) | steady RSS Δ | expected cases | messages parsed |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| node-baseline | reingest | 265.2 ms | — | — | 26.89 | 81.48 (+54.60) | 81.57 (+54.69) | +54.35 | 140/140 | 6000 |
| node-optimized | open | 0.60 ms | 2.55 ms | 4.26 ms | 26.85 | 28.13 (+1.28) | **31.46 (+4.61)** | +4.10 | 140/140 | **128** |
| bun-baseline | reingest | 178.3 ms | — | — | 14.84 | 81.47 (+66.64) | 82.63 (+67.80) | +71.42 | 140/140 | 6000 |
| bun-optimized | open | 0.65 ms | 1.62 ms | 3.15 ms | 14.92 | 21.03 (+6.11) | **29.76 (+14.84)** | +18.34 | 140/140 | **128** |

Optimized cold-open rendered all 140 reference cases after 2 index loads with 128 record parses, 80 row-set computations, 432 read-ahead calls, 42,095 bytes read from disk (median render 0.045 ms Node / 0.042 ms Bun; first switch/viewport include one-time JIT warm-up). Baseline "cold open" is a full re-ingest (6,000 parses, 39,264 rows).

### 6.3 Ingest / load / scroll / switch time (ms)

| variant | create | ingest 6000 | finalize | total load | append mean | scroll n | scroll p50 | scroll p95 | scroll p99 | random p50 | sequential p50 | narrow p50 | switch p50 | switch p95 | cold switches |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| node-baseline | 0.36 | 318.6 | 0.09 | 319.1 | 0.053 | 1695 | **0.036** | 0.049 | 0.070 | 0.038 | 0.036 | 0.033 | **0.000** | 0.002 | 0 |
| node-optimized | 2.66 | 274.8 | 31.5 | 309.0 | 0.046 | 1695 | **0.283** | 0.719 | 1.409 | 0.521 | 0.254 | 0.400 | **0.097** | 0.218 | 197 |
| bun-baseline | 0.34 | 235.6 | 0.10 | 236.0 | 0.039 | 1695 | **0.037** | 0.057 | 0.067 | 0.041 | 0.037 | 0.032 | **0.000** | 0.001 | 0 |
| bun-optimized | 1.44 | 197.5 | 35.1 | 234.1 | 0.033 | 1695 | **0.243** | 0.680 | 1.286 | 0.470 | 0.216 | 0.410 | **0.134** | 0.365 | 197 |

Baseline is intentionally fast at scrolling (it precomputed everything and only slices/clips strings), so the optimized host pays a modest 0.24–0.28 ms median scroll for its much smaller footprint. Optimized append includes transcript write + row-height index computation; finalize writes the six indexes + manifest and fsyncs transcripts. Optimized channel switch reloads and CRC-validates the target index lazily (197 cold + 43 same-channel no-ops over 240 calls). Main-process workload totals for both optimized hosts: 2,147 viewports, 15,583 record parses (caches evict under load), 5,309,579 bytes read from disk, 763 index loads, max **19** messages parsed in any single viewport.

### 6.4 Cache peaks / eviction stats — identical on Node and Bun optimized (1,695 timed + warm-up/expected workloads)

| cache | cap bytes / entries | final bytes / entries | peak bytes / entries | hits | misses | evictions | oversize skips | budget violations |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| messages | 65,536 / 256 | 64,839 / 152 | 65,536 / 204 | 19,987 | 15,583 | 15,431 | 0 | 0 |
| tokens | 65,536 / 512 | 65,457 / 61 | 65,536 / 246 | 1,006 | 12,316 | 12,255 | 0 | 0 |
| rows | 131,072 / 256 | 128,912 / 256 | 130,890 / 256 | 2,008 | 11,503 | 11,247 | 0 | 0 |
| embeds | 32,768 / 128 | 32,221 / 76 | 32,768 / 86 | 66 | 1,615 | 1,539 | 0 | 0 |
| replies | 32,768 / 256 | 20,876 / 256 | 21,696 / 256 | 473 | 1,819 | 1,563 | 0 | 0 |

All five caches are exercised past their caps with zero budget violations; cache contents/peaks depend only on corpus/access sequence, hence identical across runtimes.

### 6.5 Controls

All four variants: `controls.pass = true` (13/13 argument & channel-switch controls = 12 error cases + round trip; 17/17 atomic-ingest negative cases, or 18/18 on optimized including cross-channel reply; optimized additionally 9/9 corruption controls = 8 corruption cases + clean-reopen sanity):
`transcript_flip_record → CORRUPT_RECORD` (untouched viewport row 0 still renders; `verifyChannel → CORRUPT_TRANSCRIPT`), `transcript_truncate → CORRUPT_TRANSCRIPT`, `transcript_missing → CORRUPT_TRANSCRIPT`, `index_flip_byte → CORRUPT_INDEX`, `index_truncate → CORRUPT_INDEX`, `index_swapped → CORRUPT_INDEX`, `manifest_bad_json → CORRUPT_MANIFEST`, `manifest_missing_channel → CORRUPT_MANIFEST`, clean reopen sanity OK.

## 7. Memory budget and selection

Explicit criteria (all in `report.json → memoryBudget.criteria`, per-variant evaluation in `memoryBudget.variants`):

| # | criterion | node-baseline | node-optimized | bun-baseline | bun-optimized |
|---|---|---|---|---|---|
| 1 | 100% viewport parity + 140/140 expected + controls pass + oracle allEqual | pass | pass | pass | pass |
| 2 | final PSS ≤ 70 MiB | 96.84 **fail** | 58.95 pass | 87.19 **fail** | 53.19 pass |
| 3 | load-phase incremental PSS (final − afterCreate) ≤ 32 MiB | 50.44 **fail** | 12.52 pass | 60.62 **fail** | 26.69 pass |
| 4 | final PSS ≥ 35% lower than baseline (same runtime) | n/a | 39.1% lower, pass | n/a | 39.0% lower, pass |
| 5 | baseline load increment ≥ 2.0× optimized | n/a | 4.03×, pass | n/a | 2.27×, pass |
| 6 | cold-open steady PSS ≤ 40 MiB | 81.57 (reingest) | 31.46 pass | 82.63 (reingest) | 29.76 pass |
| 7 | cold-open parses ≤ 250 / 6000 messages | n/a (6000) | 128 pass | n/a (6000) | 128 pass |
| 8 | cache caps invariant (0 violations, peaks within caps) + evictions > 0 in all 5 | n/a | pass | n/a | pass |
| 9 | max messages parsed per viewport ≤ 40 | n/a | 19 pass | n/a | 19 pass |
| 10 | scroll p50 ≤ 2.0 ms; switch p50 ≤ 2.0 ms | pass (0.036 / 0.000) | pass (0.283 / 0.097) | pass (0.037 / 0.000) | pass (0.243 / 0.134) |

**Budget result:** `passed = [node-optimized, bun-optimized]`; `anyPassed = true`; both baselines rejected for criteria 2 and 3.

**Selection:** `selectedVariant = "node-optimized"`, `selectedHost = "optimized"`, `selectedRuntime = "node"`.
Rule: among budget-passing variants rank by lowest load-phase incremental PSS, then lowest cold-open steady-state PSS delta, then lowest scroll median, then lowest ingest time:
1. `node-optimized`: load Δ 12.52 MiB, cold-open Δ 4.61 MiB (steady 31.46), scroll p50 0.283 ms, ingest 274.8 ms.
2. `bun-optimized`: load Δ 26.69 MiB, cold-open Δ 14.84 MiB (steady 29.76), scroll p50 0.243 ms, ingest 197.5 ms.

`bun-optimized` is the runner-up / lower-latency alternative: it wins on scroll p50 (0.243 vs 0.283 ms), ingest (197.5 vs 274.8 ms) and absolute cold-open steady PSS (29.76 vs 31.46 MiB), but its allocator retains roughly twice the load-phase PSS increment and 3.2× the cold-open steady delta, so it ranks second under the memory-first rule.

## 8. Reproduce

Environment: Linux x64, `/usr/bin/node` v20.5.1, Bun 1.5.0 at `/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun` (override with `NODE_BIN` / `BUN_BIN`). Scratch data goes under `/tmp/opencode/ozma-discord-bench/`.

```bash
cd ozma/scripts/intent_pilot/discord_bench/channel
./repro.sh                 # corpus -> parity -> 4 host processes -> report -> tests -> lint (about 15 s)
# or individually:
node src/corpus/gen_corpus.mjs
node src/verify.mjs
node --expose-gc src/run_host.mjs --host baseline  --runtime node --out results/raw/node-baseline.json
node --expose-gc src/run_host.mjs --host optimized --runtime node --out results/raw/node-optimized.json
BUN=/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun
$BUN --expose-gc src/run_host.mjs --host baseline  --runtime bun  --out results/raw/bun-baseline.json
$BUN --expose-gc src/run_host.mjs --host optimized --runtime bun  --out results/raw/bun-optimized.json
node src/make_report.mjs
node tests/run_tests.mjs
node tools/lint.mjs
```

`repro.sh` regenerates the corpus byte-identically (digest checked by tests and lint). Memory/latency numbers will vary by a few percent between runs; correctness/digests/cache accounting are deterministic. Tests cover corpus determinism & manifest digests, Unicode width tables, wide/combining/surrogate clipping, greedy wrapping, reply-row width invariant, LRU caps/eviction/oversize skip, mini-corpus end-to-end host/reference parity, negative arguments/atomic ingest, and report invariants (budget, selection, cache caps, controls). Lint runs `node --check` on all 22 `.mjs` files, style checks, relative import resolution, corpus SHA-256, and JSON validity.
