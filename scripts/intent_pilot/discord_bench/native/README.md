> Publication copy: the original offline vendor tree and Cargo source override are omitted. Populate the Cargo cache with `cargo fetch --locked` before offline reproduction. Regenerate the synthetic channel corpus with the sibling channel benchmark.

# Native full-native candidate — Discord-like channel host in Rust (zero JS runtime)

Primary candidate for the Ozma Discord-like chat benchmark: **the complete workload runs in Rust**
(validation, persistent framed transcripts + byte-offset/row indexes, lazy record decode, Markdown/
mentions/code/embeds/attachments/replies/reactions, Unicode-aware wrap/clip, metrics/counts/SHA-256
digest, byte-capped LRUs, channel switching, batch JSONL viewport requests, benchmarks, controls,
concurrency). **No JavaScript runtime is loaded, linked, or spawned inside any measured process**.
Node 20 is used only as an out-of-band oracle/tooling generator and to read the channel report for
context (never in a measured Rust process).

All results below are from the checked-in measured run (`results/report.json`, `results/raw/*.json`).

---

## 1. Layout

```
native/
  Cargo.toml                      workspace (release: opt-level=3, lto=thin, codegen-units=1)
  .cargo/config.toml              offline vendored-sources replacement, target-dir=target
  vendor/                         vendored cached crates (serde_json 1.0.157, sha2 0.10.9, memmap2 0.9.12 + deps)
  Cargo.lock                      locked dependency graph
  crates/ozchat-core/             PURE std library: NO OS APIs (no fs/net/process/thread/mmap/unsafe)
    src/width_data.rs             Unicode ZERO/WIDE range DATA extracted from channel/src/shared/width.mjs
    src/width.rs                  cell width, binary search, clipRow (trailing … with 1 cell reserved)
    src/message.rs                strict message validation (mirrors shared/validate.mjs) + Message model
    src/meta.rs                   channels.json/users.json validation (from JSON strings; caller supplies bytes)
    src/render.rs                 inline Markdown, mentions/channels, code highlight, embeds, attachments
                                  (FNV-1a over UTF-16 + exact JS toFixed(1) rounding), reactions (UTF-16 sort),
                                  replies, wrapping, lean row-height counter, canonical metrics JSON
    src/lru.rs                    byte-capped O(1) LRU with caps/hits/misses/evictions/peaks accounting
    src/crc32.rs, hash.rs         CRC-32 IEEE, SHA-256 (sha2), FNV-1a UTF-16
    src/index.rs                  binary index build/validate/view + compact active decode
    src/manifest.rs               manifest parse/serialize (strict CORRUPT_MANIFEST codes)
    src/engine_lazy.rs            optimized engine over TranscriptSource trait (+ MemSource for tests/wasm)
    src/engine_eager.rs           eager baseline engine (retains messages/tokens/rows/parts/counts/indexes)
  crates/ozchat-host/             Linux host binary `ozchat` + library
    src/alloc.rs                  counting GlobalAlloc (heap allocated / peak bytes)
    src/mem.rs                    /proc/self/smaps_rollup (PSS/RSS/Private_Dirty/Anonymous/Pss_Anon/Pss_File/...)
                                  + /proc/<pid>/... sampler for concurrency
    src/source.rs                 MmapSource: mmap transcripts (zero-copy active mapping) + mmap index load
    src/host.rs                   fresh ingest writers -> transcript/index/manifest; open-mode lazy Host
    src/rng.rs                    exact mulberry32 Rng port (same sequence as shared/prng.mjs)
    src/bench.rs                  optimized/eager measured benchmark, cold-open child, scroll/switch benches
    src/controls.rs               argument, atomic-ingest, corruption controls
    src/concurrency.rs            1/4/8 concurrent isolated native workers + parent sampler/orchestrator
    src/main.rs                   CLI: ingest | batch | parity | check-expected | bench | cold-open |
                                  controls | concurrency | worker | version
  tools/gen_parity_cases.mjs      oracle case generator (uses ../channel/src/reference.mjs; tooling only)
  tools/make_report.py            report.json builder (stdlib only; reads raw JSON + channel context)
  tools/lint.sh                   fmt/clippy/wasm/tests/core-OS-API/no-JS-linked/rust-no-JS-invocation gate
  tests/ (in crates)              11 core tests + 3 host integration tests (full corpus row-count + 140/140)
  repro.sh                        full offline reproduction
  results/
    report.json                   assembled report with explicit budgets, parity, concurrency, context
    parity.json                   9,378-case parity summary
    raw/native-optimized.json     measured optimized process (bench + embedded cold-open child + controls)
    raw/native-eager.json         measured eager baseline process
    raw/native-concurrency.json   1/4/8 concurrent optimized process runs
    raw/native-expected-open.json 140 expected.json cases (open mode)
    raw/native-controls-standalone.json  standalone controls run
    lint.json                     build/lint/wasm/no-JS evidence
    work/                         persistent data snapshot + generated parity cases (regenerated by repro)
```

The core library uses only `std` + vendored `serde_json`/`sha2`; it compiles offline for
`wasm32-unknown-unknown` (`cargo check --target wasm32-unknown-unknown -p ozchat-core --offline`).
All file I/O, mmap, process spawning, `/proc` sampling and allocator hooks live in `ozchat-host`.

---

## 2. Persistent format (mmap-preferred, lazy decode)

Fresh mode validates every record (same rules/codes as `shared/validate.mjs`, including unknown-field
rejection, UTF-16 length limits, control chars, code lines, embed/attachment/reaction/reply rules and
cross-channel reply rejection), computes the transient lean row height (`rowCountLean` equivalent)
and writes per channel:

- **Transcript** `<data>/t/<channel>.log`: framed records = raw JSON bytes + `0x0a`; index stores
  `offset`, `length` (excluding newline), CRC-32 of JSON bytes.
- **Index** `<data>/i/<channel>.idx`: same binary layout as `../channel/src/host_optimized.mjs`:
  - 28 B header: magic `OZMACH01`, version `1`, `messageCount u32`, `totalRows u32`,
    `payloadBytes u32`, `transcriptCrc32 u32` (all little-endian)
  - `offsets u32[n]`, `lengths u32[n]`, `rowStarts u32[n+1]`, `crcs u32[n]`
  - sorted id table `n * (8-byte zero-padded ASCII id + index u32)` for O(log n) reply-target lookup
  - trailer `crc32` over the index body
- **Manifest** `<data>/manifest.json`: format `ozma-discord-channel-host/1`, wrap width 72, reply
  snippet 40, read-ahead 4, per-channel counts/rows/payload/transcript CRC/index bytes/index CRC,
  totals.

Open mode reads the manifest, and on first use/switch of a channel:
`File::open` -> `fstat` size check -> `mmap` transcript (kept mapped zero-copy while active) ->
`mmap` index -> CRC/header/offset-chain/rowStarts-monotonic/sorted-table validation -> decode into
compact active arrays (≤ ~56 KB for the largest channel). Switching closes the previous mapping.
Only the active channel transcript is mapped.

Lazy decode semantics (`ozchat-core::engine_lazy`):

- find visible message range from `rowStarts` by binary search;
- parse/decode only messages overlapping the viewport, plus **READ_AHEAD = 4** following records;
- caches keyed by `(channel, kind, idx|targetId)` in five byte-capped LRUs with the same numeric
  caps as `shared/lru.mjs`: messages 64 KiB/256, tokens 64 KiB/512, rows 128 KiB/256,
  embeds 32 KiB/128, replies 32 KiB/256; every put is checked for byte/entry cap and violations.
  Byte sizes are conservative deterministic Rust estimates (text bytes + 16-24 B overhead/span/row;
  not identical to JS `JSON.stringify` byte lengths — caps and accounting invariants are identical,
  output parity is unaffected);
- replies resolve target by binary search in sorted id table, parse target message + body, compute
  preview/reply line, cache;
- metrics counts sum all messages overlapping visible rows; digest is SHA-256 of viewport text;
  canonical compact metrics JSON has the exact JS key order so hashing matches byte-for-byte.

---

## 3. Reference parity — **9,378 / 9,378 exact**

Oracle: `tools/gen_parity_cases.mjs` replicates `channel/src/verify.mjs` case generation exactly and
uses the independent `channel/src/reference.mjs` (naive full eager render) to emit expected
`sha256(viewport text utf8)` and `sha256(JSON.stringify(metrics))` for every case. The measured Rust
`parity` command opens the native persistent data (open mode, mmap) and renders every case.

| Metric | Result |
|---|---|
| Total reference cases | **9,378** |
| Text SHA-256 matched | **9,378 / 9,378** |
| Metrics SHA-256 matched | **9,378 / 9,378** |
| `allEqual` | **true** |
| Mismatches | **0** |
| Exhaustive `unicode-zoo` sweep (every scroll line, 24x48) | **6,489 / 6,489** |
| By channel | general 772/772, dev 834/834, unicode-zoo 6967/6967, media 344/344, random 260/260, announcements 201/201 |
| By tag | grid-fixed 432/432, grid-random 144/144, stride17 2313/2313, unicode-exhaustive 6489/6489 |
| `expected.json` cases (open + eager + cold-open) | 140/140 each |
| Unsupported / intentional divergences | **none (`unsupportedDivergences: []`)** |
| Parity max messages parsed / viewport | 17 |
| Parity disk reads / bytes read | 8,386 / 2,852,031 |

Extra cross-check: the 1,695-viewport scroll benchmark digest (RNG seed 0x5c2011 warmup + 480 random
+ sequential paging + 120 narrow) is

```
native optimized : 7913e68cc08f4d663e03aadb01ac223e04ba37ccfd2b100bb7bcd6d4eb753ef1
native eager     : 7913e68cc08f4d663e03aadb01ac223e04ba37ccfd2b100bb7bcd6d4eb753ef1
channel node opt : 7913e68cc08f4d663e03aadb01ac223e04ba37ccfd2b100bb7bcd6d4eb753ef1
channel bun opt  : 7913e68cc08f4d663e03aadb01ac223e04ba37ccfd2b100bb7bcd6d4eb753ef1
```

so the generated viewport stream itself is identical to the JS controls.

---

## 4. Measured native results (separate Rust processes)

All numbers from `results/raw/native-optimized.json` / `native-eager.json` (release binary
`target/release/ozchat`, x86_64 Linux, RSS/PSS from `/proc/self/smaps_rollup`, heap bytes from a
counting `GlobalAlloc`; the 1.99 MB corpus buffer is loaded before the start sample and dropped after
finalize, mirroring the JS harness).

| Metric | native-optimized | native-eager baseline |
|---|---:|---:|
| Final PSS after ingest/finalize | **2.502 MiB** | 23.686 MiB |
| Final RSS after ingest/finalize | **4.012 MiB** | 25.195 MiB |
| Final heap allocated (counting allocator) | **0.056 MiB** | 17.690 MiB |
| Peak heap (whole process) | 2.879 MiB | 19.595 MiB |
| PSS after create | 3.314 MiB | 3.299 MiB |
| Load-phase PSS delta (final − afterCreate) | **−0.812 MiB** (corpus buffer freed) | +20.387 MiB |
| Ingest 6,000 msgs (fresh, validate + write) | 106.400 ms | 85.730 ms |
| Finalize (fsync + index/manifest build) | 28.521 ms | 0.007 ms |
| Create | 1.049 ms | 0.062 ms |
| Total load | 135.971 ms | 85.799 ms |
| Cold reopen (separate process) | **open 0.117 ms**, first switch 0.293 ms, first viewport 0.147 ms | re-ingest 85.435 ms |
| Cold reopen steady PSS after 140 expected cases | **1.897 MiB** (afterOpen 1.046 MiB) | 25.342 MiB |
| Cold reopen steady heap | 0.379 MiB | 19.571 MiB |
| Scroll p50 / p95 / p99 (1,695 viewports) | **0.092 / 0.275 / 0.313 ms** | 0.015 / 0.020 / 0.024 ms |
| Scroll mean / max / total | 0.124 / 0.421 / 209.627 ms | 0.015 / 0.042 / 25.440 ms |
| Scroll random p50 / p95 / p99 | 0.193 / 0.303 / 0.360 ms | — |
| Scroll sequential p50 / p95 / p99 | 0.082 / 0.112 / 0.181 ms | — |
| Scroll narrow p50 / p95 / p99 | 0.188 / 0.289 / 0.309 ms | — |
| Channel switch p50 / p95 / p99 (240 calls) | **0.074 / 0.163 / 0.176 ms** | 0.000 / 0.000 / 0.000 ms |
| Switch cold/warm | 197 cold / 43 warm | 0 cold / 240 warm (all in memory) |
| Max messages parsed per viewport | **19** | 6000 (all retained) |
| Disk reads / bytes read (lazy hot path) | 15,583 / **5,309,579 B** (~2.66× corpus) | 0 / 0 |
| Cache evictions total (all 5 caches) | **42,078** | n/a |
| Correctness against expected.json | 140/140 (cold-open 140/140) | 140/140 |
| Controls pass | **true** (args 13, ingest 18, corruption 9) | **true** (args 13, ingest 17) |

Note the eager baseline is faster at pure slicing (0.015 ms vs 0.092 ms p50) because it retains every
rendered row and index in memory and never parses/clips from disk; that is the deliberate memory vs.
latency trade-off. Optimized stays well inside the latency budget while using ~9.5× less final PSS.

### Ingest memory checkpoints (PSS / RSS / heap allocated MiB)

| messages | optimized PSS / RSS / heap | eager PSS / RSS / heap |
|---:|---|---|
| 100 | 3.424 / 4.934 / 1.930 | 3.799 / 5.309 / 2.248 |
| 500 | 3.572 / 5.082 / 1.953 | 5.486 / 6.996 / 3.487 |
| 1,000 | 3.615 / 5.125 / 1.981 | 7.377 / 8.887 / 5.005 |
| 2,000 | 3.682 / 5.191 / 2.033 | 10.986 / 12.496 / 7.988 |
| 5,000 | 3.846 / 5.355 / 2.173 | 21.799 / 23.309 / 17.001 |
| 6,000 (pre-drop) | 3.900 / 5.410 / 2.216 | 25.580 / 27.090 / 19.583 |
| final (corpus buffer dropped) | **2.502 / 4.012 / 0.056** | **23.686 / 25.195 / 17.690** |

### LRU caches (byte/entry caps identical to `shared/lru.mjs`)

| cache | cap bytes / entries | peak bytes / entries | final bytes / entries | hits | misses | evictions | budget violations |
|---|---|---:|---:|---:|---:|---:|---:|
| messages | 65,536 / 256 | 65,536 / 204 | 64,839 / 152 | 20,016 | 15,583 | 15,431 | 0 |
| tokens | 65,536 / 512 | 65,536 / 247 | 64,523 / 63 | 1,009 | 12,313 | 12,250 | 0 |
| rows | 131,072 / 256 | 130,890 / 256 | 128,912 / 256 | 2,008 | 11,503 | 11,247 | 0 |
| embeds | 32,768 / 128 | 32,768 / 68 | 32,482 / 60 | 34 | 1,647 | 1,587 | 0 |
| replies | 32,768 / 256 | 21,696 / 256 | 20,876 / 256 | 473 | 1,819 | 1,563 | 0 |

Total budget invariant violations **0**; every cache stays under both caps and records evictions.

---

## 5. Concurrency — 1 / 4 / 8 isolated native optimized processes

`ozchat concurrency` copies the persistent data directory per worker so no transcript mmap pages or
page-cache pages are shared, spawns N `ozchat worker` child processes (each running the same
1,695-viewport scroll sequence), waits for all to reach a post-workload barrier, samples each
`/proc/<pid>/smaps_rollup` (+ `/proc/<pid>/status`, `/proc/<pid>/maps`, `/proc/<pid>/exe`,
`/proc/<pid>/cmdline`) while all are alive, then releases them. Each worker is single-threaded, uses
its own data copy (own data dir mapped, no other worker's data dir mapped), links only
`libc`/`libgcc_s`, and has no JS runtime maps. All workers produce the same viewport digest as the
single-process and JS optimized runs.

| processes | aggregate PSS | mean PSS / proc | aggregate RSS | wall (to all ready) | viewports/s | PSS ratio vs n=1 | isolation |
|---:|---:|---:|---:|---:|---:|---:|---|
| 1 | **2.253 MiB** | 2.253 MiB | 4.332 MiB | 232.121 ms | 7,302 | 1.000× | pass |
| 4 | **7.238 MiB** | 1.810 MiB | 17.309 MiB | 234.037 ms | 28,970 | 3.213× | pass |
| 8 | **13.535 MiB** | 1.692 MiB | 34.852 MiB | 246.469 ms | 55,017 | 6.008× | pass |

All isolation checks pass (distinct PIDs, unique data dirs, single thread each, exe match, cmdline
contains worker + own data dir, own data dir mapped, no other worker data dir mapped, zero JS
runtime map hits, exit 0). Per-worker PSS at 8 processes: 1.668–1.737 MiB. Wall includes process
spawn/startup; n=8 wall is 1.06× n=1.

---

## 6. Explicit memory budgets (13/13 pass, `results/report.json → memoryBudget`)

1. Optimized final PSS ≤ 8 MiB → **2.502 MiB**.
2. Optimized final heap ≤ 2 MiB → **0.056 MiB** (eager 17.690 MiB).
3. Optimized final PSS ≤ 0.25× eager final PSS → **2.502 vs 23.686 MiB (0.106×)**.
4. Optimized load-phase PSS growth ≤ 4 MiB; eager ≥ 10 MiB and ≥ 4× optimized → **−0.812 vs +20.387 MiB**.
5. Cold reopen: open ≤ 25 ms, afterOpen & steady PSS ≤ 8 MiB, 140/140 expected → **0.117 ms, 1.046 / 1.897 MiB, 140/140**.
6. Optimized cold open ≥ 50× faster than eager re-ingest → **0.117 ms vs 85.435 ms (730×)**.
7. Lazy decode: max parsed/viewport ≤ 40 and disk bytes ≤ 4× corpus (8 MiB) → **19, 5,309,579 B (2.66×)**.
8. All 5 caches within caps, 0 violations, each evictions > 0 → **pass (min evictions 1,563)**.
9. Scroll p50 ≤ 0.5 / p95 ≤ 1.0 / p99 ≤ 1.5 ms over 1,695 viewports; switch p50 ≤ 0.5 ms → **0.092 / 0.275 / 0.313 ms; 0.074 ms**.
10. Ingest ≤ 500 ms and finalize ≤ 100 ms → **106.4 ms / 28.5 ms**.
11. Parity: 9,378/9,378 exact + 6,489 unicode sweep + 140/140 expected + all controls → **pass**.
12. Concurrency 1/4/8 isolation, digest consistency (single-process + JS), n=8 aggregate PSS ≤ 8× single, wall ≤ 2× single → **pass**.
13. Core compiles wasm32-unknown-unknown; binary links no JS runtime; fmt/clippy/tests → **pass**.

---

## 7. Negative & corruption controls (all pass)

Argument/switch controls (13): unknown channel render/switch `UNKNOWN_CHANNEL`; path traversal
`INVALID_CHANNEL`; negative/at-end/past-end scroll `RANGE_SCROLL`; non-integer scroll, rows 0/201,
cols 7/401 `INVALID_ARGUMENT`; channel switch round trip over all channels twice with stable
viewport digests at first/last row.

Atomic ingest validation: tiny fresh host; valid base record; 17 bad records (duplicate id, unknown
channel/author, invalid kind, missing text, unexpected field, control char, bad code lang, 61 code
lines, missing embed, 7 embed fields, image attachment missing dims, attachment path separator,
unknown/self reply, zero reaction count, bad ts) + cross-channel reply (optimized); each must throw
the expected code and leave message count, transcript byte size and stats unchanged.

Corruption controls (optimized open mode on copied data dirs): flip a byte in a mid-file transcript
record (`random`, 80% index) → untouched viewport still renders lazily, affected viewport fails
`CORRUPT_RECORD`, full `verifyChannel` fails `CORRUPT_TRANSCRIPT`; transcript truncated 17 B / missing
→ `CORRUPT_TRANSCRIPT` at switch; index byte flipped / truncated / swapped → `CORRUPT_INDEX` at switch;
manifest invalid JSON / missing channel → `CORRUPT_MANIFEST` at open; clean reopen sanity digest/rows.

---

## 8. Context only — comparison with `../channel` JS controls

Read-only from `../channel/results/report.json`; **not** part of native measurements and not a
like-for-like memory comparison (Node/Bun carry multi-MiB runtime/GC baselines). Included only as
requested context.

| variant | final PSS | final RSS | load ΔPSS | cold steady PSS | cold open | ingest | scroll p50 / p95 / p99 | switch p50 | max parsed/VP |
|---|---:|---:|---:|---:|---:|---:|---|---:|---:|
| node-baseline | 96.836 MiB | 99.383 MiB | 50.441 | 81.570 | 265.226 ms | 318.631 ms | 0.036 / 0.049 / 0.070 ms | 0.000 ms | 6000 |
| node-optimized | 58.954 MiB | 61.465 MiB | 12.520 | 31.459 | 0.600 ms | 274.777 ms | 0.283 / 0.719 / 1.409 ms | 0.097 ms | 19 |
| bun-baseline | 87.187 MiB | 87.387 MiB | 60.618 | 82.632 | 178.292 ms | 235.585 ms | 0.037 / 0.057 / 0.067 ms | 0.000 ms | 6000 |
| bun-optimized | 53.187 MiB | 53.684 MiB | 26.688 | 29.760 | 0.653 ms | 197.546 ms | 0.243 / 0.680 / 1.286 ms | 0.134 ms | 19 |
| **native-optimized** | **2.502 MiB** | **4.012 MiB** | **−0.812** | **1.897** | **0.117 ms** | **106.4 ms** | **0.092 / 0.275 / 0.313 ms** | **0.074 ms** | **19** |
| **native-eager** | **23.686 MiB** | **25.195 MiB** | **+20.387** | **25.342** | **85.435 ms** (re-ingest) | **85.7 ms** | **0.015 / 0.020 / 0.024 ms** | **0.000 ms** | **6000** |

---

## 9. Tests, lint, wasm and reproduction

`bash repro.sh` runs everything offline in order:
1. `cargo build --release --offline`
2. `bash tools/lint.sh` → `cargo fmt --check`, `cargo clippy --release --all-targets -- -D warnings`,
   `cargo check --target wasm32-unknown-unknown -p ozchat-core --offline`, `cargo test --release --offline`,
   core no-OS-API grep, binary `ldd`/`readelf` no-JS check, Rust no-JS-invocation check → `results/lint.json`
3. `node tools/gen_parity_cases.mjs` (oracle 9,378 cases; tooling only)
4. `ozchat ingest` fresh corpus → persistent mmap data dir
5. `ozchat parity` (9,378), `ozchat check-expected` (140), `ozchat controls` standalone
6. `ozchat bench --variant optimized` and `--variant eager` (separate Rust processes; each spawns a
   separate `ozchat cold-open` child)
7. `ozchat concurrency --procs 1,4,8` (isolated data copies, per-pid `/proc` sampling, isolation checks)
8. `python3 tools/make_report.py` → `results/report.json` (13/13 budgets)

Tests: 11 `ozchat-core` tests (width/clip, JS toFixed(1) ties, time/hash/CRC vectors, inline/code
highlight, validation codes, lean vs full row counts over synthetic messages, LRU eviction/peaks,
index validation/corruption, manifest roundtrip/errors, lazy-vs-eager byte equality over every scroll
line + corruption codes, eager atomic append) and 3 `ozchat-host` tests (corpus 6,000-message lean
row-count parity = 0 mismatches, fresh ingest/finalize totalRows 39264 + 140/140 expected + reopen,
eager vs lazy 1,695-viewport scroll digest equality, negative append controls).

Manual batch request mode:

```bash
target/release/ozchat ingest   --corpus ../channel/src/corpus/corpus --data results/work/data
target/release/ozchat batch    --corpus ../channel/src/corpus/corpus --data results/work/data \
    --mode open --requests requests.jsonl --out responses.jsonl
```

Requests are JSONL `{"op":"viewport","channel":"general","scrollLine":0,"rows":36,"cols":80}` (also
`switch`, `verify`, `stats`); viewport responses are `{"ok":true,"text":"...","metrics":{...}}` with
metrics serialized in the exact JS key order, or `{"ok":false,"error":{"code":"...","message":"..."}}`.
`ozchat parity` uses the same host path as batch open mode.

---

## 10. Notes / boundaries

- Host binary is Linux x86_64 (uses `memmap2` + `/proc`); the core library is OS-independent and
  cross-checks for `wasm32-unknown-unknown`. A future wasm build can use `MemSource` / any
  `TranscriptSource` implementation and reuses the exact renderer, validator, index and LRU code.
- Transcripts are mmap'd zero-copy while active; the index file is mmap'd, validated and decoded
  into compact active arrays (≤ ~56 KB) rather than retaining the raw index mapping.
- Cache byte accounting uses conservative Rust payload estimates; numeric caps, eviction policy,
  peak tracking and zero-violation invariants match the JS LRU contract, while cache byte totals are
  not intended to equal JS `JSON.stringify` sizes.
- `openMs` in cold-open measures host manifest/meta load only; first channel switch (index validation
  + transcript mmap) and first viewport are reported separately.
- Eager baseline is intentionally an in-memory client-style store (all messages, token blocks, rows,
  embeds, attachments, reactions, previews, indexes retained) so the memory contrast is meaningful.
- No intentional unsupported parity divergence was found: all 9,378 reference cases match byte-for-byte
  on text and metrics, including the full exhaustive unicode-zoo sweep.
