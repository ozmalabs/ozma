# J13 copy control: engine-copy vs external ownership vs stock Buffer

Isolated diagnostic only under `j13/direct/copy_control/`. No edits outside
this directory, no application injection, no Copilot substitution, no tuning,
no external network, and no rerolls. `results/benchmark.json` comes from one
run per configuration (12 fresh processes); the test suite was verified with
`--skip-benchmark` so the benchmark was not repeated.

## Purpose and implementation

This isolates **compute from ownership**: all three implementations produce the
same `pty_engine24.synthetic_reply(turn, lines)` value for 650 turns x 1000
lines:

1. **copy** (`copy.node`, new): depends on the sibling Rust crate
   `j13_direct` (`path = "../.."`), calls the same `LiveReply::generate(turn,
   lines)` formatter producing one final owned `Box<[u8]>`, then uses **stable
   `napi_create_string_latin1`** to copy the bytes immediately into V8 and drops
   the Box **before returning**. There is no external string, no finalizer, no
   file backing, and no retained native Box after `reply()` returns.
2. **external** (existing `../direct.node`, unmodified): same sibling Rust
   formatter, but exposes a Latin-1 external string and retains the Box behind
   the V8 external-string finalizer.
3. **stock** (`js_buffer`): efficient stock JS writing ASCII into a reusable
   Buffer then `Buffer.toString('latin1')`.

`copy.node` exports:

- `reply(turn, lines) -> primitive string`: same strict primitive-number input
  contract (`turn 0..=9999`, `lines 0..=1000`, exactly two args, no
  coercion/object traps; `TypeError` for type/count, `RangeError` for
  non-integer/out-of-range/capacity);
- `stats() -> JSON`: copy accounting
  `live_box_bytes`, `live_box_strings`, `peak_temp_box_bytes`, `copy_calls`,
  `total_copied_bytes`, `total_generated`, `total_generated_bytes`,
  `total_released`, `copied_events`, caps;
- `capabilities() -> JSON`: `module_api_version=8`,
  `copy_api="napi_create_string_latin1"`, `copied_into_v8=true`,
  `external_string=false`, `file_backing=false`, `sibling_formatter="j13_direct"`.

Own build target: `.cargo/config.toml` sets `target-dir = "target"` and
`build.sh` sets `CARGO_TARGET_DIR="$PWD/target"`, keeping all artifacts in
`copy_control/target`. The build has no third-party crates and no `nodelete`
external-finalizer requirement because no native callback is retained.

## Verification results

All results are sanitized aggregates under `results/`.

| Test | Result |
|---|---|
| `cargo fmt`, `cargo clippy -D warnings`, `cargo test`, build | pass (workspace copy_napi; own target) |
| `tests/equivalence.cjs` | **680,117 checks / 78 cases** against existing external addon, ordinary JS join and stock Buffer: all code units, slices, SHA-256, JSON, Buffer bytes, Map/Set keys, concat, encode/normalize exceptions, v8 serialize/structuredClone selected; copy stats after every call: `live_box_bytes=0`, `copy_calls +1`, `total_copied_bytes +len`, generated/released +1, peak temp Box exact |
| `tests/invalid.cjs` | **101 checks / 26 rejected inputs**: missing/extra args, strings, booleans, null/undefined, bigint, symbol, arrays/functions/objects with `valueOf`/`toString` traps (trap calls 0), NaN/Infinity/fractions/negatives, turn 10000, lines 1001; copy counters unchanged by errors; valid boundaries `(0,0)`, `(7,1)`, max `(9999,1000)` exact |
| `tests/lifetime.cjs` | **7,831 checks**: retained 650x1000 and bounded-8 650x1000; live Box bytes 0 after every call, peak temporary Box **52,056 B**, generated/released **650/650** per batch, copied **33,726,400 B** per batch, final live Box 0; total 1,300 calls / 67,452,800 copied bytes |
| `tests/workers.cjs` | 2 workers + main: 40 worker + 5 main replies, live Box 0 after every call, `copy_calls=45` observed across isolates, no native finalizer dependency |
| `tests/test_python_fixture.py` | **40 cases exact bytes match** against actual `pty_engine24.synthetic_reply` (turns 0,1,7,12,42,99,100,649,999,9999 x lines 0,1,10,1000); max reply 53,056 bytes |
| `tests/run_all.py --skip-benchmark` | `ok=true`, 11/11 steps, `benchmark_rerun=false`, existing single-run benchmark checked and sanitized clean |

## Benchmark: 650 turns x 1000 lines, one `setImmediate` per turn

Bounded 8 and retained 650. Fresh `ozma-js --expose-gc` process per scenario.
**Timing-only** runs contain generation + viewport/content checks + exactly one
`setImmediate` yield per turn, with **no stats, no /proc smaps, no
process.memoryUsage and no forced GC inside the timed loop**; post-loop stats
and cleanup GC happen after timing. Memory runs sample stats/smaps every turn
and are kept separate from timing claims. No forced GC in turns.

### Clean timing-only (no stats/smaps in timed loop)

| Retention | copy ms | external ms | stock ms | copy/external ratio | copy vs external time reduction | copy/stock ratio | copy vs stock time reduction | external/stock ratio |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| bounded 8 | 42.471 | 59.131 | 207.840 | 0.718 | 28.17% | 0.204 | 79.57% | 0.285 |
| retained 650 | 73.349 | 56.277 | 242.668 | 1.303 | **-30.34%** | 0.302 | 69.77% | 0.232 |

Qualification: timing-only single fresh-process runs, one run each, no rerolls
or exclusions, fixed immediate yield, immediate-only scheduling, shared host.
Copy was faster than external in bounded mode but **slower than external in
retained mode**; copy was faster than stock in both. Memory-sample loop times
(~546-893 ms) include per-turn sampling overhead and are not used for timing
comparisons. No production or live-release claim.

### Memory-sample runs (not for timing comparison)

| Retention | Impl | Peak PSS KiB | Peak anon PSS KiB | Peak heapUsed B | End-after-GC PSS KiB |
|---|---|---:|---:|---:|---:|
| bounded 8 | copy | 39,968 | 23,892 | 12,056,744 | 39,988 |
| bounded 8 | external | 63,820 | 47,764 | 5,593,864 | 63,906 |
| bounded 8 | stock | 40,605 | 24,520 | 12,122,784 | 40,593 |
| retained 650 | copy | 79,881 | 63,804 | 42,939,416 | 79,897 |
| retained 650 | external | 63,785 | 47,700 | 5,600,648 | 56,845 |
| retained 650 | stock | 80,175 | 64,096 | 42,823,176 | 80,151 |

Copy vs controls peak PSS:

| Retention | copy vs external | copy vs stock |
|---|---:|---:|
| bounded 8 | **-37.37% (copy lower)** | -1.57% (copy slightly lower) |
| retained 650 | **+25.23% (copy higher)** | -0.37% (approximately equal) |

### Copy accounting and ownership isolation

Copy accounting across all copy runs (timing post-loop + memory per-turn):

- **Peak temporary Box backing = 52,056 B** (the single largest 1000-line reply
  in turns 0..649); Box bytes are not retained across turns.
- In memory runs, **live Box bytes after every call = 0**, nonzero samples = 0
  (`box_released_before_return=true`); generated 650 / released 650 during
  turns, after-cleanup releases 0; live Box final = 0; final generated bytes =
  released bytes = **33,726,400 B**.
- **Copied into V8 = 33,726,400 B per run**, copy calls = 650; copied events
  flag = 0; capacity errors during 650 turns = 0; no fallback path exists
  (direct addon throws `RangeError` at its 40 MiB cap if reached).
- Existing external control: live bytes peak/end of turns = **33,726,400 B /
  650 strings** in both bounded and retained memory runs; **released during
  turns = 0**, released after cleanup = **650**, final live = 0; external
  finalizer ownership held the Box bytes through the 650 turns even in bounded
  mode.
- Stock control has no native Box accounting; retained PSS/heap is essentially
  the same as copy (both are V8 one-byte heap strings), while copy avoids JS
  formatting work (time table above).

Interpretation: RUST formatting compute is common to copy and external. In
bounded mode copy releases each Box immediately and V8 reclaims bounded heap
strings over yields, giving lower PSS than external (which holds all Boxes to
cleanup) and timing close to external; in retained mode copy's synchronous V8
copy retains ~33.7 MB of JS heap strings, making it use more PSS than external
ownership and slightly slower than external in this single run. Copy's memory
essentially matches the efficient stock Buffer copy, while remaining much
faster than stock in both retention modes. No tuning, no rerolls, no
application substitution is claimed.

## Layout / reproduction

```text
j13/direct/copy_control/
  Cargo.toml / Cargo.lock / .cargo/config.toml   own target dir
  addon/Cargo.toml                               sibling dependency j13_direct = path ../..
  addon/src/lib.rs                               stable napi_create_string_latin1 copy + stats
  build.sh                                       own target release build -> copy.node
  copy.node                                      built copy-control addon
  lib.cjs                                        addon loaders, memory sampler, stock controls
  bench/scenario.cjs                             one fresh-process copy/external/stock scenario
  bench/run_benchmark.py                         12 single-run scenarios -> results/benchmark.json
  tests/emit_copy.cjs                            raw bytes emitter for Python fixture
  tests/equivalence.cjs                          exact values vs external/stock + copy accounting
  tests/invalid.cjs                              invalid types/args/traps, counter stability
  tests/lifetime.cjs                             retained 650 + bounded 8 copy accounting/release
  tests/workers.cjs                              cross-isolate copy use
  tests/test_python_fixture.py                   exact pty_engine24 bytes (copy addon)
  tests/run_all.py                               build/test/sanitize check (benchmark not rerun)
  results/{equivalence,invalid,lifetime,workers,python_fixture,benchmark,run_summary}.json
  README.md
```

From `.../j13/direct/copy_control`:

```sh
./build.sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo test --offline --workspace

ENGINE=/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js
"$ENGINE" --expose-gc tests/equivalence.cjs --out results/equivalence.json
"$ENGINE" --expose-gc tests/invalid.cjs --out results/invalid.json
"$ENGINE" --expose-gc tests/lifetime.cjs --out results/lifetime.json
"$ENGINE" --expose-gc tests/workers.cjs --out results/workers.json
python3 tests/test_python_fixture.py
python3 bench/run_benchmark.py --engine "$ENGINE" --out results/benchmark.json
python3 tests/run_all.py --skip-benchmark   # verify without rerunning benchmark
```

No files outside `copy_control/` were edited. No external network, no Copilot
injection, no tuning, no rerolls.
