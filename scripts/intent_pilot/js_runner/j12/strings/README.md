# J12 strings: bounded kernel-sealed memfd backing for immutable UTF-16 JS strings

This directory is the follow-up to the historical ordinary-file mmap run.
It implements bounded native storage for immutable UTF-16 JavaScript strings
in the pinned embedded Node 24.22.1 host (`ozma-js`) using Node-API external
strings backed by a **sealed private memfd**:

- `memfd_create(name, MFD_CLOEXEC | MFD_ALLOW_SEALING)`;
- `F_ADD_SEALS` with `F_SEAL_WRITE | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL`
  (mask `15`), then `F_GET_SEALS` verified to contain all required bits **before**
  any JS string is exposed;
- `mmap(PROT_READ, MAP_SHARED)` of the sealed memfd, then the descriptor is
  closed. No writable fd, writable mapping, mutable slice or JS buffer view is
  retained or exposed;
- `open(path)` copies the private synthetic input fixture into the sealed memfd
  once and closes the input; the input fixture is never mapped or modified.
  Inputs are still validated as regular, owner-only mode `0400`, one-link,
  nonzero/even, bounded files. Mutation or truncation of the input after `open`
  cannot affect live or future strings from that handle;
- `fromString(value)` converts a primitive JS string into bounded UTF-16 copied
  into a fresh sealed memfd; non-strings throw `TypeError` without coercion or
  object interception; capacity/runtime exhaustion returns the original JS
  primitive unchanged (fail-safe), and empty strings return unchanged with no
  backing allocation.

No application injection, preload hook, runtime monkey-patching, user-object
wrapper, external data, sibling edit, or commit was made. RC2 remains
unchanged. Only synthetic private files/directories are used.

## Result and honest limits

**Kernel immutability and lifecycle tests pass:**

- Rust tests: 6/6 (`cargo test --offline --workspace`), including copy into
  sealed memfd, source overwrite/truncate after open isolation, seal-bit check,
  unlink lifetime and multi-thread reads.
- `qualify.cjs`: **9,819 checks** across 14 cases, plus source mutation and
  truncation after open while live strings and new range reads remain byte- and
  hash-identical, input fixture unchanged by `open`, `/proc/self/maps` shows
  only `r--s` mappings for `/memfd:ozma-j12-strings` and **no mapping of the
  input path**, and final `live_backings=0/mapped_bytes=0/live_external=0`.
- `from_string.cjs`: **4,732 checks**; lone surrogates, equality/slices/SHA-256/
  JSON/exception parity, non-string `TypeError` without coercion, empty string
  unchanged, **process-wide handle cap 64**: 64 conversions external, 65th
  returns the original primitive and increments `from_string_fallbacks_capacity`;
  **process-wide live-byte cap 96 MiB**: a 32 Mi code-unit (64 MiB) string fits,
  a second such conversion returns the original primitive without allocating or
  charging another sealed copy. Final counters: `total_backings=77,
  unmapped_backings=77, sealed_copy_bytes=67,119,450, from_string_external=77,
  from_string_fallbacks_capacity=2, from_string_fallbacks_error=0,
  live_backings=0, mapped_bytes=0, live_external=0`.
- `workers.cjs`: 4 workers, 52 worker strings (including 4 `fromString`
  conversions), 2 graceful drops, 2 terminated with live strings, unlinked input
  while mapped; all 60 strings finalized, all 9 backings unmapped, all counters
  zero, no crash. `worker_only.cjs`: addon loaded only inside a worker and exits
  cleanly with a live external string and open handle.

**Engine copies absent (pinned runtime):** `copy_probe.cjs` shows the 4 MiB
(2,097,152-code-unit) `fromString`/external path grows V8 `heapUsed` by only
`12,752 B` on conversion; a stock JS reference grows `heapUsed` by
`4,199,504 B`. External string finalizers ran for every tested length 1..65,536
and 2,097,152, `live_external` returned to 0, and the API `copied` flag stayed
0 (Node 24.22.1 also sets `copied=false` unconditionally, so the conclusion is
based on heap/PSS/finalizer evidence, not the flag alone). Re-qualify on any
engine change.

**Sealed copy and resident costs are charged explicitly:**

- `open(path)` copies every backing byte into the memfd: `sealed_copy_bytes`
  equals file size; a 4 MiB fixture costs **4,194,304 B copied and
  4,194,304 B charged as resident shmem backing**, including untouched pages.
  `Pss_Shmem` in `/proc/self/smaps_rollup` only counts pages actually faulted
  into the process mapping (observed `+0 KiB` immediately after open, `+3,968
  KiB` for the 4 MiB fixture after full read), so `sealed_resident_bytes_charged`
  is reported separately and not replaced by PSS. `input_fixture_unchanged=true`.
- `fromString` charges the sealed UTF-16 copy bytes (4,194,304 B for the 4 MiB
  test) and temporarily holds a bounded Rust UTF-16 buffer; it never claims a
  zero-copy conversion. Its backing is released only when the converted
  primitive is collected (`live_backings` remains 1 while live, returns to 0
  after drop/GC).
- Process-wide strict caps are **96 MiB live sealed bytes** and **64 live
  sealed backings/handles**. Per-backing cap remains 256 MiB and per-range cap
  32 Mi code units; effective live capacity is therefore 96 MiB. Capacity is
  reserved atomically before copying; concurrent isolates cannot overshoot.
  `open` throws on capacity exhaustion; `fromString` returns the original JS
  primitive.

**Savings are real versus per-turn stock construction, but absent or negative
against the efficient repeated-reuse and bounded-viewport baselines.** See the
corrected benchmark below. This is an explicit limitation, not a live-release
claim.

## API

Plain synchronous Node-API exports (no generated bindings, no dependencies):

```text
open(path: string) -> handle: number       # copy private fixture into sealed memfd
external(handle, offsetUnits, lengthUnits) -> primitive string
fromString(value: string) -> primitive string  # bounded sealed-copy conversion; original on fallback
stats(handle) -> JSON string
global_stats() -> JSON string
capabilities() -> JSON string
close(handle) -> undefined
```

`stats(handle)` includes `bytes`, `units`, `sealed`, `seals` (`15`),
`sealed_copy_bytes`, string/finalizer counters and live count. `global_stats()`
adds `live_backings`, `mapped_bytes`, `total_backings`, `unmapped_backings`,
`sealed_copy_bytes`, `from_string_calls/external/fallbacks_capacity/fallbacks_error/empty/copied_bytes`.
`capabilities()` reports `sealed_memfd=true`, `required_seals=15`,
`max_live_sealed_bytes=100663296`, `max_live_backings=64`,
`max_backing_bytes=268435456`, `max_range_units=33554432`.

Raw UTF-16 code units are passed through unchanged: lone high/low surrogates,
reversed pairs, NULs, noncharacters, combining/RTL/ZWJ text and page-boundary
ranges preserve stock JS primitive results. `fromString` uses
`napi_get_value_string_utf16` into a bounded temporary `Vec<u16>` and writes
little-endian units to the memfd; it never performs UTF-8 round-trips.

### Worker teardown safety (preserved fixes)

- `addon/build.rs` links `-Wl,-z,nodelete` (`FLAGS_1: NOW NODELETE`) so Node's
  worker teardown cannot unload the shared object before V8 disposes a live
  external string resource and invokes its finalizer.
- `napi_add_env_cleanup_hook` removes each environment's open handles from the
  process-wide registry on teardown; external finalizers only drop an
  `Arc<Backing>` and update atomics. `Backing::drop` calls `munmap` only after
  the last handle/string user is gone. Hidden `fromString` backings have no
  handle and release through the same finalizer refcount.

## Corrected synthetic benchmark

The historical ordinary-file mmap results are preserved unmodified under
`results/ordinary-mmap/` with `INVALID-NOTE.md`. That prior run's `unique` label
was **invalid**: its generator repeated every 251 turns (`% 251`), and its stock
baseline used high-allocation `String.fromCharCode.apply` chunks plus
concatenation. The new run corrects both:

- Each unique block is genuinely distinct: the first code unit encodes
  `seed * 251 mod 4096` (invertible for 650 turns), and setup verifies **650
  distinct SHA-256 hashes** (`content_hashes.requested_distinct=650,
  verified_distinct=650, verified=true`). Repeated content has one verified
  hash.
- Stock construction uses efficient `Buffer.toString('utf16le')` per turn.
- A `stock-reuse` baseline builds the repeated primitive once and reuses the
  same JS reference for all 650 turns.
- Sealed backing copy bytes and full resident shmem bytes are charged
  separately; PSS_Shmem is shown alongside but does not include untouched
  memfd pages.

Workload: 650 turns x 1,000 lines x 64 UTF-16 units = 64,000 units = 128,000
bytes per turn (total logical content 83,200,000 bytes). Each turn performs a
bounded 1,920-unit slice/viewport read and checksum. `retained` keeps all 650
references; `bounded` keeps the last 8. Fresh `ozma-js` process per scenario;
`/proc/self/smaps_rollup`, `process.memoryUsage` and V8 heap stats sampled each
turn; no GC forced in the turn loop; one cleanup GC after turns. Values in KiB
unless noted; peak values include setup baseline.

| Content / retention | Impl | Peak PSS | Peak anon | Peak file | Peak shmem | Peak heapUsed (B) | Sealed resident charged (B) | Total logical copies (B) | Turns ms |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| repeated / retained | stock | 131,670 | 127,472 | 4,198 | 0 | 118,696,488 | 0 | 83,200,000 | 1,251 |
| repeated / retained | stock-reuse | 21,878 | 17,680 | 4,198 | 0 | 6,075,736 | 0 | 128,000 | 497 |
| repeated / retained | native | 22,760 | 18,288 | 4,346 | 128 | 5,973,712 | 128,000 | 256,000 | 502 |
| unique / retained | stock | 131,037 | 127,332 | 4,206 | 0 | 118,683,168 | 0 | 83,200,000 | 1,316 |
| unique / retained | native | 63,659 | 19,996 | 3,798 | 39,936 | 6,107,376 | 83,200,000 | 166,400,000 | 645 |
| repeated / bounded | stock | 38,358 | 34,764 | 3,595 | 0 | 23,228,720 | 0 | 83,200,000 | 682 |
| repeated / bounded | stock-reuse | 21,305 | 17,704 | 3,601 | 0 | 6,067,968 | 0 | 128,000 | 499 |
| repeated / bounded | native | 22,127 | 18,268 | 3,731 | 128 | 5,971,352 | 128,000 | 256,000 | 512 |
| unique / bounded | stock | 39,019 | 35,420 | 3,599 | 0 | 23,335,952 | 0 | 83,200,000 | 720 |
| unique / bounded | native | 61,211 | 19,660 | 3,731 | 39,936 | 6,104,808 | 83,200,000 | 166,400,000 | 643 |

Comparisons against per-turn stock (`stock` -> `native`):

| Content / retention | Peak PSS change | Peak anon change | Peak heapUsed change | End-after-GC PSS change | Turn output copies | Setup ms (stock/native) | 25% PSS target |
|---|---:|---:|---:|---:|---:|---:|---:|
| repeated / retained | -82.71% | -85.65% | -94.97% | -87.19% | -100% | 1.2 / 22.7 | met |
| repeated / bounded | -42.31% | -47.45% | -74.29% | -47.65% | -100% | 1.2 / 18.3 | met |
| unique / retained | -51.42% | -84.30% | -94.85% | -60.11% | -100% | 99.0 / 383.0 | met |
| unique / bounded | **+56.87% (regression)** | -44.49% | -73.84% | **+56.67% (regression)** | -100% | 88.7 / 375.3 | **not met** |

Comparisons against the repeated single-primitive reuse baseline:

| Retention | Stock-reuse peak PSS | Native peak PSS | Native vs reuse | Savings absent? | Sealed resident charged (B) | Copies stock-reuse/native | Time ratio |
|---|---:|---:|---:|---|---:|---:|---:|
| retained | 21,878 | 22,760 | **+4.03% (regression)** | **yes** | 128,000 | 128,000 / 256,000 | 1.012 |
| bounded | 21,305 | 22,127 | **+3.86% (regression)** | **yes** | 128,000 | 128,000 / 256,000 | 1.025 |

**Interpretation (no cherry-picking):**

- `native` repeated is ~85-95% lower peak PSS than per-turn `stock`, because
  stock copies a new 128 KB JS primitive every turn; but the efficient
  `stock-reuse` baseline already achieves this by reusing one primitive, and
  native is **~2.1% higher PSS (4.03%/3.86% lower reduction / slight regression)**
  and copies 256 KB (fixture write + sealed copy) versus 128 KB once for reuse.
  For repeated content, savings versus reuse are **absent**.
- `native` unique retained is 51.4% lower peak PSS than per-turn stock, but it
  charges **166,400,000 B** total logical copies (fixture write + sealed memfd
  copy) versus 83,200,000 B stock, and 83,200,000 B full resident shmem backing
  versus 39,936 KiB PSS_Shmem faulted; the 83.2 MB fixture and 83.2 MB memfd
  remain until cleanup.
- `native` unique bounded is **56.9% higher peak PSS** than stock-bounded
  (61,211 vs 39,019 KiB): the sealed memfd holds/faults the full 83.2 MB backing
  while stock-bounded releases old strings naturally. **Savings are absent and
  this combination is a regression.** Native bounded unique has 84.3% lower
  anon PSS and 94.9% lower heapUsed, but charged resident backing (83.2 MB)
  and PSS_Shmem make total memory worse.
- Native `open` copied 4,194,304 / 83,200,000 B into sealed memfd; `copy_probe`
  showed immediate `Pss_Shmem` delta `+0 KiB` after open (untouched kernel
  memfd pages are not in process PSS), confirming the need for the separate
  `sealed_resident_bytes_charged` field. After bounded viewport reads unique
  PSS_Shmem was 39,936 KiB; untouched pages remain charged in the 83.2 MB
  sealed backing charge.
- Setup time includes fixture write, SHA-256 distinctness verification, and
  sealed memfd copy (`native unique` setup ~375-383 ms vs stock ~89-99 ms).
  Turn time excludes setup; with setup included, unique native total is
  comparable/lower because stock copies every turn, while unique bounded native
  still fails the memory gate.
- V8 `external_memory` counts every external string by its full range length
  even when 650 ranges share one 128 KB sealed mapping; use PSS/RSS plus
  `sealed_resident_bytes_charged`, not `external_memory`, as a saving metric.
- One process per scenario on a shared host; no balanced repeated-block or
  live-release claim.

## Copy/transfer probe (`tests/copy_probe.cjs`)

4 MiB fixture/string (2,097,152 code units), sealed-memfd run:

| Measurement | Native external | Stock JS reference |
|---|---:|---:|
| `open` sealed copy / full resident charge | 4,194,304 B / 4,194,304 B | n/a |
| `open` immediate PSS_Shmem delta | +0 KiB | n/a |
| Full-read heapUsed delta | -1,408 B (noise) | +4,199,504 B |
| Full-read PSS_Shmem delta | +3,968 KiB | 0 |
| Full-read PSS_anon delta | +660 KiB | +14,400 KiB |
| `fromString` conversion heapUsed delta | +12,752 B | n/a |
| `fromString` sealed copy bytes delta | +4,194,304 B | n/a |
| Finalizer / live after drop | 1 / 0 | n/a |

`copy_probe` also confirms `fromString` is not a free conversion: it charges
the sealed copy and resident bytes; after dropping the original stock primitive,
the converted external primitive remains live in the sealed memfd
(`live_backings=1`), then unmaps after drop/GC.

## Layout

```text
j12/strings/
  Cargo.toml / Cargo.lock       offline no-dependency workspace
  src/lib.rs                    sealed memfd validation/copy/seals/mmap, caps, refcounts, tests
  addon/src/lib.rs              raw Node-API exports, fromString, finalizers, cleanup hook
  addon/build.rs                -Wl,-z,nodelete
  build.sh                      release build -> strings.node
  tests/qualify.cjs             primitive parity, files/seals/maps, mutation/truncate/GC lifetime
  tests/from_string.cjs         fromString parity, fail-safe caps, sealed mappings
  tests/workers.cjs             workers/open+fromString/GC/terminate/unlink
  tests/worker_only.cjs         worker-only addon load/teardown regression
  tests/copy_probe.cjs          copy/resident/heap/fromString probe
  tests/run_all.py              fmt, clippy, tests, build, JS tests, benchmark, sanitize check
  bench/scenario.cjs            fresh-process distinct-hash scenarios incl stock-reuse
  bench/run_bench.py            runs 10 scenarios, writes sanitized benchmark.json
  results/qualify.json          new run, ok (9,819 checks)
  results/from_string.json      new run, ok (4,732 checks)
  results/workers.json          new run, ok
  results/worker_only.json      new run, ok
  results/copy_probe.json       new run, ok
  results/benchmark.json        new run, ok (10 scenarios, distinct hashes verified)
  results/run_summary.json      new run, ok
  results/ordinary-mmap/        UNMODIFIED historical ordinary-file mmap evidence
                                + INVALID-NOTE.md documenting prior invalid unique label and high-allocation stock
```

## Reproduction

From `.../js_runner/j12/strings`:

```sh
./build.sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo test --offline --workspace

ENGINE=/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js
"$ENGINE" --expose-gc tests/qualify.cjs --out results/qualify.json
"$ENGINE" --expose-gc tests/from_string.cjs --out results/from_string.json
"$ENGINE" --expose-gc tests/workers.cjs --out results/workers.json
"$ENGINE" --expose-gc tests/worker_only.cjs --out results/worker_only.json
"$ENGINE" --expose-gc tests/copy_probe.cjs --out results/copy_probe.json
python3 bench/run_bench.py --engine "$ENGINE" --out results/benchmark.json
```

Or all checks with sanitization verification:

```sh
python3 tests/run_all.py
# optionally: python3 tests/run_all.py --skip-bench
```

`tests/run_all.py` checks result JSON files contain no `/tmp/`,
`/applications/`, or private temp-directory strings. Latest summary
`results/run_summary.json`: `ok=true`; all 10 steps passed
(`cargo_fmt`, `cargo_clippy`, `cargo_test` 6/6, `build_addon`, `qualify`,
`from_string`, `workers`, `worker_only`, `copy_probe`, `benchmark`), no
sanitization problems. Synthetic backing files and memfds are removed after
each test/scenario; no raw heap snapshots exist. Historical
`results/ordinary-mmap/` files were not edited or erased.
