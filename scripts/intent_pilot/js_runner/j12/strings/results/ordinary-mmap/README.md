# J12 strings: bounded read-only mmap backing for immutable UTF-16 JS strings

This directory contains an independent, synthetic qualification of a bounded
native representation for immutable large UTF-16 JavaScript strings in the
pinned embedded Node 24.22.1 host (`ozma-js`). It uses
`node_api_create_external_string_utf16` and a Rust-owned read-only mapping of a
private synthetic file.

It does not modify RC2, the Copilot 1.0.63 package, the host binary, or any
sibling directory. There is no application injection, preload hook, runtime
monkey-patching, user-object interception, or wrapper object: callers receive
an ordinary primitive JS string. Only synthetic private files in disposable
temporary directories are used; no external data is read, and no commits were
made.

## Result

- **Supported:** embedded Node `24.22.1`, N-API `10`, `libnode.so.137` exports
  `node_api_create_external_string_utf16`; every tested length from 1 through
  2,097,152 UTF-16 code units worked.
- **Engine copies absent in this runtime:** independent heap/PSS/finalizer
  probes show no string copy for a 4 MiB (2,097,152 code units) external
  string. The addon API's `copied` out flag was always `false`; Node 24.22.1
  also sets that flag to false unconditionally in the binary, so the
  qualification does not rely on the flag alone. Native full read: heap delta
  `-448 B` (noise), anonymous PSS delta `+1,008 KiB`, file PSS delta
  `+4,007 KiB`, finalizer ran, live refs returned to 0. A stock JS string of
  the same length (`String.fromCharCode` + `join`) grew `heapUsed` by
  `4,192,424 B` and anonymous PSS by `14,272 KiB`.
- **Savings present for the synthetic 650 x 1,000 workload, with limits
  below:** peak tree PSS fell 89.7% (repeated/retained), 73.3%
  (unique/retained), 75.0% (repeated/bounded viewport) and 31.7%
  (unique/bounded viewport), against the same synthetic JS primitive results.
  All four synthetic combinations exceed 25% lower peak PSS. This is not a
  live Copilot, account, compaction, or release claim.
- **Safety:** finalization and unmapping are reference-counted across GC and
  workers; 4 concurrent workers, 48 worker strings, abrupt termination with
  live external strings, and unlinking the backing file while mapped passed
  with all 56 strings finalized and all 5 backings unmapped. A worker-only
  launch (addon never loaded by the main isolate) also exits 0.

### Important limits / honest accounting

- For **unique** content the 83,200,000-byte private backing file is built once
  before the turns. That setup copy is charged (`copies.backing_write_bytes`),
  so total logical copies for native unique equal the stock total
  (83,200,000 bytes); the per-turn copies are zero. The saving comes from
  keeping the bytes in the file mapping rather than retained V8 heap, not from
  free construction.
- Native unique still leaves an 83,200,000-byte file on disk until cleanup and
  faults `44,711 KiB` of file-backed PSS for a bounded 1,920-code-unit viewport
  per turn. The native bounded unique PSS reduction is therefore only 31.7%
  versus stock-bounded, not the ~73% seen when retained.
- V8 `process.memoryUsage().external` / `external_memory` counts every external
  string by its range length even when 650 ranges share one 128,000-byte
  mapping (observed 85,151,333 B for native repeated). Use PSS/RSS for actual
  memory; `external_memory` is not a saving metric here.
- The backing file is validated as private (owner-only mode `0400`, one link,
  regular, O_RDONLY/O_NOFOLLOW) and mapped `PROT_READ | MAP_SHARED`; the addon
  never creates a writable mapping or JS buffer view. On ext4 this is not a
  kernel-enforced seal against a malicious same-owner `chmod`+write after
  open. The private synthetic-file scope is enforced by the API and tests; an
  application using an untrusted mutable path would need file seals or a
  controlled private filesystem before release.
- Pinned to embedded Node 24.22.1 / N-API 10. The addon requires N-API 10.
  No raw heap snapshots were written; results files contain aggregates only.

## Layout

```text
j12/strings/
  Cargo.toml / Cargo.lock       offline no-dependency workspace
  src/lib.rs                    Backing validation, read-only mmap, refcounts, stats, Rust tests
  addon/Cargo.toml
  addon/build.rs                links addon with -Wl,-z,nodelete
  addon/src/lib.rs              raw Node-API exports and external-string finalizer
  build.sh                      cargo release build + strings.node copy
  strings.node                  built addon
  tests/common.cjs              private temp helpers, stock UTF-16 constructor, PSS/heap sampler
  tests/qualify.cjs             primitive equivalence, errors, files, mapping, lifetime
  tests/workers.cjs             worker concurrency/GC/terminate/unlink test
  tests/worker_only.cjs         worker-only addon load/teardown regression
  tests/copy_probe.cjs          engine-copy heap/PSS/finalizer probe
  bench/scenario.cjs            one fresh-process 650x1000 scenario
  bench/run_bench.py            runs 8 scenarios, writes sanitized benchmark.json
  tests/run_all.py              fmt, clippy, cargo test, build, JS tests, benchmark, sanitize check
  results/qualify.json          9805 checks, ok
  results/workers.json          worker result, ok
  results/worker_only.json      worker-only teardown result, ok
  results/copy_probe.json       copy probe result, ok
  results/benchmark.json        sanitized 8-scenario aggregates, ok
  results/run_summary.json      sanitized run summary, ok
```

## API and representation

The addon exposes only plain synchronous functions:

```text
open(path: string) -> handle: number
external(handle, offsetUnits, lengthUnits) -> string (primitive)
stats(handle) -> JSON string
global_stats() -> JSON string
capabilities() -> JSON string
close(handle) -> undefined
```

- `open` accepts only a regular, effective-uid-owned, one-link file with exact
  mode `0400`, nonzero even size up to **256 MiB**, opened
  `O_RDONLY | O_NOFOLLOW | O_CLOEXEC`. It maps the whole file once with
  `PROT_READ | MAP_SHARED` (no writable alias; `/proc/self/maps` test requires
  `r--s` only). It does not create or modify backing files.
- `external` validates `offsetUnits + lengthUnits` inside the mapping, length
  in `1..=32 Mi` code units (64 MiB range cap), keeps the mapping alive, and
  calls `node_api_create_external_string_utf16` with the 2-byte-aligned pointer
  into the read-only mapping. Raw code units are passed through unchanged, so
  lone high/low surrogates, reversed pairs, NULs, noncharacters and page
  boundary ranges are preserved exactly like stock JS strings. The C API's
  non-const pointer parameter is cast from a read-only mapping; the addon never
  writes through it.
- Every external string finalizer holds a boxed `Arc<Backing>`; the handle
  registry holds another `Arc`. `close` drops only the handle's reference.
  The finalizer makes no N-API calls: it updates atomics and drops the boxed
  `Arc`; `Backing::drop` calls `munmap` only when the last user (handle or
  live external string) is gone. Mapping survives `close` and file unlink,
  then unmaps and increments `unmapped_backings` after finalization.
- The finalizer callback receives the string pointer as `finalize_data` and our
  hint as `finalize_hint`; the addon uses `finalize_hint` only (verified by
  behavior and disassembly of the pinned `libnode.so.137`). It never frees
  `finalize_data`.
- `copied` handling follows the Node-API contract: if `copied` were true, the
  addon drops its hint reference immediately because a copied string does not
  own the finalizer hint. On this runtime `copied` is always false; the
  independent copy probe confirms the engine kept the external resource rather
  than copying.

### Worker and concurrent-isolate lifecycle

Two issues found during prototyping were fixed and regression-tested:

1. **Addon unload during worker teardown.** If only a worker loaded the addon
   and exited with a live external string, Node released its dlopen reference
   before V8 disposed the worker isolate, so the external-string finalizer
   callback pointed into an unmapped `.so` and segfaulted. `addon/build.rs`
   links `-Wl,-z,nodelete` (ELF `FLAGS_1: NOW NODELETE`), keeping the addon
   mapped for the process lifetime. `tests/worker_only.cjs` exercises the
   exact worker-only case and exits 0.
2. **Per-environment handle cleanup.** Handles are stored in a `Mutex`
   registry shared by isolates and tagged with their `env`. The addon registers
   `napi_add_env_cleanup_hook` at module init; on env teardown it removes and
   drops that environment's handle references outside the lock, so an exited
   worker cannot leak a mapping in the process-wide registry. External-string
   finalizers remain safe from any thread: the finalizer only touches atomics
   and an `Arc`, and `munmap` happens after the last reference.

`tests/workers.cjs` runs four workers against one backing file, cross-checks
slices/SHA-256 against the raw file bytes, sends a main-isolate external string
through `postMessage`, unlinks the backing file while both isolates still read
it, closes the main handle while strings stay live, gracefully drops two
workers, and terminates two workers with live strings. Final counters:
`strings=56, external=56, finalized=56, live_external=0, open_handles=0,
live_backings=0, mapped_bytes=0, unmapped_backings=5, copied=0`.

## Qualification (`tests/qualify.cjs`)

**9,805 checks passed** across 14 synthetic cases including ASCII, NUL,
noncharacters, combining/RTL/ZWJ text, lone high surrogate, lone low surrogate,
reversed pair, valid/bad JSON, URI encoding errors, line text, all 0..255 code
units, and a 262,145-code-unit non-page-aligned large range. Each case is
compared against an independently constructed stock JS primitive
(`String.fromCharCode` chunks) for:

- type, strict/loose equality, `Object.is`, length, `charCodeAt`,
  `codePointAt`, `at`; slices/substrings/substrs at exhaustive small and
  sampled large offsets (including negative indices);
- concatenation, template literals, repeat, padding, split, spread/iterator,
  `indexOf/lastIndexOf/includes/startsWith/endsWith`, search/replace/replaceAll,
  trim/case/locale/collation, normalization forms, `isWellFormed`/`toWellFormed`;
- Unicode/backreference/global regex matches, sorting and code-unit ordering;
- `Map`/`Set` equality and hash-key behavior, object property keys, descriptors,
  `hasOwn`, `in`;
- `JSON.stringify` (including lone-surrogate escaping), nested JSON and
  `JSON.parse` round-trip; `Buffer` utf16le/utf8/latin1, `TextEncoder`/
  `TextDecoder`; SHA-256 over `utf16le` and default UTF-8;
- `v8.serialize`/`deserialize`, `structuredClone`, throw/catch identity,
  `new Error(string)`, and exception name/message parity for invalid JSON,
  URI encoding/decoding, normalization and invalid RegExp construction.

Also verified: range/handle argument validation (missing/wrong types,
negative, fractional, NaN, Infinity, overflow, zero length, >32 Mi unit cap,
past-end, closed/unknown handles); invalid backings (modes 0600/0440/0404,
odd, empty, directory, symlink, hardlink, >256 MiB sparse, missing, NUL path);
stats arithmetic; read-only shared `/proc/self/maps` permissions; mapping
survival after handle close and file unlink; finalization and unmapping after
the last user; and zero leaked refs at the end (`total_backings=3,
unmapped_backings=3, strings=16, finalized=16, live_external=0, copied=0`).

## Engine-copy probe (`tests/copy_probe.cjs`)

Tested lengths `1, 2, 4, 8, 12, 13, 16, 32, 64, 128, 256, 1024, 4096, 65536`
and a full 2,097,152-unit (4,194,304-byte) string. Every length passed content
sampling, reported finalizer delta `1`, returned `live_external=0`, and never
set the `copied` flag. For the 4 MiB string, after full code-unit verification
and a GC while the string stayed live:

| Measurement | Native external string | Stock JS copy reference |
|---|---:|---:|
| String bytes | 4,194,304 | 4,194,304 |
| `heapUsed` delta | -448 B (noise) | +4,192,424 B |
| Anonymous PSS delta | +1,008 KiB | +14,272 KiB |
| File PSS delta | +4,007 KiB | +23 KiB |
| Finalizer / live after drop | 1 / 0 | n/a |

This is evidence against an engine copy in this pinned runtime. It would need
re-qualification if the embedded Node/V8 runtime changes.

## 650 x 1,000 synthetic benchmark (`bench/run_bench.py`)

Each turn contains 1,000 lines x 64 UTF-16 code units = 64,000 units =
128,000 bytes (non-Latin1 units force two-byte V8 strings). Each turn performs
a bounded 1,920-unit viewport slice and checksum. `retained` keeps all 650
strings; `bounded` keeps the last 8. Each scenario runs in a fresh `ozma-js`
process with a disposable private directory, sampling `/proc/self/smaps_rollup`
every turn and measuring `process.memoryUsage()` / V8 heap stats. No GC is
forced inside the turn loop; one cleanup GC runs after the workload. Values are
KiB unless noted; `PSS` is process peak sampled PSS.

| Content / retention | Impl | Peak PSS | Peak anon PSS | Peak file PSS | Peak heapUsed (B) | Total logical copies (B) | Turn time (ms) |
|---|---|---:|---:|---:|---:|---:|---:|
| repeated / retained | stock | 221,710 | 215,968 | 5,742 | 134,531,080 | 83,200,000 | 1,867 |
| repeated / retained | native | 22,762 | 16,768 | 5,994 | 5,549,280 | 128,000 | 454 |
| unique / retained | stock | 221,640 | 216,716 | 5,730 | 134,621,952 | 83,200,000 | 2,424 |
| unique / retained | native | 59,163 | 17,092 | 44,711 | 5,574,392 | 83,200,000 | 623 |
| repeated / bounded | stock | 86,520 | 81,912 | 4,608 | 41,480,968 | 83,200,000 | 916 |
| repeated / bounded | native | 21,640 | 16,780 | 4,860 | 5,544,432 | 128,000 | 479 |
| unique / bounded | stock | 87,506 | 82,912 | 4,595 | 41,505,840 | 83,200,000 | 1,069 |
| unique / bounded | native | 59,780 | 16,948 | 45,664 | 5,578,464 | 83,200,000 | 604 |

Summary reductions (stock -> native):

| Content / retention | Peak PSS | Peak anon PSS | Peak heapUsed | End-after-GC PSS | Turn output copies | Setup ms (native) |
|---|---:|---:|---:|---:|---:|---:|
| repeated / retained | -89.73% | -92.24% | -95.88% | -91.05% | -100% | 4.4 |
| unique / retained | -73.31% | -92.11% | -95.86% | -73.71% | -100% | 144.9 |
| repeated / bounded | -74.99% | -79.51% | -86.63% | -78.12% | -100% | 5.4 |
| unique / bounded | -31.68% | -79.56% | -86.56% | -31.68% | -100% | 136.5 |

All native scenarios released their mappings (`mapped_bytes=0,
live_external=0, copied=0`) after close/finalization. Native unique setup
wrote an 83,200,000-byte backing file; bounded viewport still had 45,664 KiB
file-backed PSS and the file remains until handle cleanup. End-after-release
PSS (after dropping strings, final GC and close for native) was 18,796-20,038
KiB native vs 86,484-225,246 KiB stock. Stock turn timings include per-turn
string construction; native setup time is reported separately and was
136-145 ms for unique files. A single process per scenario on a shared host is
exploratory, not a balanced repeated-block release benchmark. The
`external_memory` accounting caveat above applies.

## Reproduction

From this directory (`.../js_runner/j12/strings`), on Linux x86-64 with the
existing embedded host:

```sh
./build.sh

cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo test --offline --workspace

ENGINE=/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js
"$ENGINE" --expose-gc tests/qualify.cjs --out results/qualify.json
"$ENGINE" --expose-gc tests/workers.cjs --out results/workers.json
"$ENGINE" --expose-gc tests/worker_only.cjs --out results/worker_only.json
"$ENGINE" --expose-gc tests/copy_probe.cjs --out results/copy_probe.json
python3 bench/run_bench.py --engine "$ENGINE" --out results/benchmark.json
```

Or run everything with sanitization checks:

```sh
python3 tests/run_all.py
# optionally: python3 tests/run_all.py --skip-bench
```

`tests/run_all.py` also checks that result JSON files contain no `/tmp/`,
`/applications/`, or private temp-directory strings. Latest run summary:
`results/run_summary.json` reports `ok=true`; all 9 steps passed
(`cargo_fmt`, `cargo_clippy`, `cargo_test` 4/4, `build_addon`, `qualify`,
`workers`, `worker_only`, `copy_probe`, `benchmark`), with no sanitization
problems. Raw synthetic temp files/backing files are deleted after each test
and benchmark scenario; no raw heap snapshots or provider traffic exist.
