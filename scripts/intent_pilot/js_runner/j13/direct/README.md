# J13 direct construction: owned synthetic fixed-format reply

Step 5 of `internal/specs/ozma-js-context-j13.md` only, under
`ozma/scripts/intent_pilot/js_runner/j13/direct/`. This is an owned synthetic
fixed-format operation, **not** a Copilot change. There is no Copilot
injection, preload hook, monkey-patching, object interception, file
intermediate, JS intermediate, external data, network access, sibling edit, or
commit. All work is synthetic and local.

## Operation and implementation

`reply(turn, lines)` in `direct.node` takes **only** bounded integer
`turn` and `lines` as primitive JS numbers (strict: no string/object
coercion, no `valueOf`/`toString` trap, no extra/missing arguments):

- `turn`: integer `0..=9999` (four-digit `ENDREPLY`/marker format);
- `lines`: integer `0..=1000`;
- maximum reply: 53,056 ASCII bytes; per-reply bound 64 KiB;
- `TypeError` for non-number/wrong argument count; `RangeError` for
  non-integer/out-of-range/capacity.

The exact `pty_engine24.synthetic_reply(turn, lines)` format is generated
**directly in Rust into one final owned `Box<[u8]>`** (ASCII bytes, no
file, no JS intermediate), then exposed as an immutable JS primitive via
`node_api_create_external_string_latin1` (Latin-1/one-byte representation for
ASCII). There is no mutable view exposed. The Node-API finalizer drops the
boxed `OwnedReply` (freeing the `Box<[u8]>`) and releases atomic counters; it
performs no N-API calls.

Atomic process-wide accounting/caps:

- `MAX_LIVE_BYTES = 40 MiB` (`41,943,040 B`) reserved with compare-exchange
  **before** allocation/generation; capacity exhaustion throws `RangeError`
  without creating/charging a reply;
- `MAX_LIVE_STRINGS = 4096` additional live-reply cap;
- `live_bytes`, `live_strings`, `total_generated`, `total_generated_bytes`,
  `total_released`, `copied_events` exposed via `stats()`;
- `capabilities()` reports limits, fixture id, module API version 10, and
  `external_string_latin1=true`.

Worker teardown precautions: `addon/build.rs` links `-Wl,-z,nodelete`
(ELF `FLAGS_1: NOW NODELETE`), so Node cannot unload the addon before V8
disposes a live external string during worker-isolate teardown and invokes the
finalizer. `tests/worker_only.cjs` verifies a worker-only load exits cleanly
with a live reply. No file descriptors, files, or shared mutable state exist
beyond atomic counters.

## Validation results

All result files are sanitized aggregates under `results/` (no private paths,
no raw payloads, no heap snapshots).

| Test | Result |
|---|---|
| Rust tests (`cargo test --offline --workspace`) | 4/4 pass (exact format/lengths, invalid bounds, atomic live cap, thread-safe counters) |
| `tests/equivalence.cjs` | **680,591 checks** across 78 turn/line cases vs stock JS join: strict equality, every UTF-16 code unit, slices, SHA-256, JSON, Buffer bytes, Map/Set keys, concat, exceptions, v8 serialize/structuredClone; 78/78 released; final live 0 |
| `tests/invalid.cjs` | **98 checks, 27 rejected inputs**: missing/extra args, strings, booleans, null/undefined, bigint, symbol, arrays/functions/objects with `valueOf`/`toString` traps (trap calls 0), NaN/Infinity/fractions/negatives, turn 10000, lines 1001; errors leave all counters unchanged; exact `reply(0,0)`, `reply(7,1)`, max `reply(9999,1000)` verified |
| `tests/lifetime.cjs` | **34 checks**: live-byte/count accounting, GC keeps live value valid, duplicate content charged separately, 650 replies release, atomic cap reached at **41,899,192 / 41,943,040 B** (807 live 1000-line replies), failed capacity call leaves counters unchanged, final live 0 |
| `tests/workers.cjs` | 4 workers ready, 96 worker replies + 16 main replies + 1 transferred check = **113 generated / 113 released**, 2 cross-isolate `postMessage` checks, 2 graceful GC drops, 2 terminated with live strings, final live bytes/strings 0, no crash |
| `tests/worker_only.cjs` | addon loaded only inside worker, worker exits 0 with live reply; no main dlopen crash |
| `tests/verify_hashes.cjs` | 650 turns x 1000 lines: **650 distinct SHA-256 hashes**, exact equality to ordinary JS join and efficient `Buffer.toString('latin1')` controls, viewport slice/checksum equal for every turn, final live 0 |
| `tests/test_python_fixture.py` | **40 cases exact byte match** against the actual `pty_engine24.synthetic_reply` fixture (`turn` 0,1,7,12,42,99,100,649,999,9999 x `lines` 0,1,10,1000); max reply 53,056 bytes SHA-256 `f58d61fd…` |
| `tests/run_all.py` | `ok=true`, 12/12 steps (`cargo_fmt`, `cargo_clippy`, `cargo_test`, `build_addon`, `equivalence`, `invalid`, `lifetime`, `workers`, `worker_only`, `validation`, `python_fixture`, `benchmark`), sanitized result check clean |

## Benchmark: 650 turns x 1000 unique lines, retained vs 8-turn bounded

Fresh `ozma-js` process per scenario; each turn generates the exact fixed
reply for that unique turn (`ENDREPLY0000`..`ENDREPLY0649`), performs a
bounded 1,920-code-unit viewport slice/checksum, and retains all 650 turns
(`retained`) or a ring of the last 8 (`bounded`). No GC is forced inside the
turn loop; one cleanup GC runs after turns. `/proc/self/smaps_rollup`,
`process.memoryUsage()` and V8 heap statistics are sampled each turn. One
process per scenario on a shared host; single exploratory run, not a balanced
multi-block or live-release claim.

Controls:

- `js_join`: ordinary JS array of 1,000 line strings + `join('')` + wrapper.
- `js_flat`: flat JS string concatenation loop + wrapper.
- `js_buffer`: efficient stock JS writing ASCII into a reusable `Buffer` and
  calling `Buffer.toString('latin1')`; same output semantics.

Charge model: native generates directly into final owned slice (33,726,400 B
generated/charged once, no intermediate); `js_join`/`js_flat` charge line
strings + final output (~67,438,500 B); `js_buffer` charges buffer write +
string copy (67,452,800 B). Engine-internal rope/temporary copies not
separately observable are excluded from JS controls. Native live bytes =
addon atomic Box accounting peak (not just PSS).

| Retention | Impl | Peak PSS KiB | Peak anon KiB | Peak heapUsed B | Native live bytes peak B | Charged bytes | Turns ms |
|---|---|---:|---:|---:|---:|---:|---:|
| retained | native | 63,608 | 47,292 | 6,094,208 | 33,726,400 | 33,726,400 | 618 |
| retained | js_join | 123,753 | 107,572 | 61,129,944 | n/a | 67,438,500 | 855 |
| retained | js_flat | 120,599 | 104,412 | 61,829,024 | n/a | 67,438,500 | 832 |
| retained | js_buffer | 90,750 | 74,560 | 39,517,696 | n/a | 67,452,800 | 868 |
| bounded | native | 67,054 | 50,756 | 6,261,560 | 33,726,400 | 33,726,400 | 588 |
| bounded | js_join | 63,246 | 47,084 | 22,490,632 | n/a | 67,438,500 | 610 |
| bounded | js_flat | 63,484 | 47,352 | 22,500,808 | n/a | 67,438,500 | 614 |
| bounded | js_buffer | 37,556 | 21,364 | 9,217,000 | n/a | 67,452,800 | 675 |

Native vs control reductions (positive = native lower):

| Retention | Control | Peak PSS reduction | Peak anon reduction | Peak heapUsed reduction | End-after-GC PSS native/control | Turns time ratio native/control | Memory advantage? | Time advantage? |
|---|---|---:|---:|---:|---:|---:|---|---|
| retained | js_join | **+48.60%** | +56.04% | +90.03% | 63,648 / 126,177 | 0.723 | yes | yes |
| retained | js_flat | **+47.26%** | +54.71% | +90.14% | 63,648 / 126,075 | 0.743 | yes | yes |
| retained | js_buffer | **+29.91%** | +36.57% | +84.58% | 63,648 / 91,214 | 0.712 | yes | yes |
| bounded | js_join | **-6.02%** | -7.80% | +72.16% | 67,090 / 63,374 | 0.964 | **no** | yes |
| bounded | js_flat | **-5.62%** | -7.19% | +72.17% | 67,090 / 63,756 | 0.958 | **no** | yes |
| bounded | js_buffer | **-78.54%** | -137.58% | +32.07% | 67,090 / 37,696 | 0.872 | **no** | yes |

Native generated 33,726,400 bytes and charged one write per output byte; all
controls charged ~2x output bytes by the model. Native `external_memory`
accounting still reports each external string's range length; PSS/RSS and
native live bytes are the memory metrics. Native bounded peak live bytes was
still the full 33,726,400 B: V8 did not finalize the dropped bounded strings
during the 650-turn loop, so the atomic Box bytes accumulated until cleanup;
after cleanup `live_bytes=0/live_strings=0`, but end-after-release PSS remained
~60,090 KiB because the allocator retained freed Rust/Box pages. Native
bounded PSS was worse than all three controls in this run; bounded-viewport
memory savings are **absent**.

## Decision / explicit abstention

- **No automatic Copilot substitution is authorized or recommended.** This
  operation is valid only for the owned synthetic fixed-format fixture;
  Copilot model output and arbitrary JS formatting lack that guarantee.
- **Explicit abstention on a general memory win:** retained 650-turn native
  construction shows clear PSS/heap/time advantages over the JS controls in
  this synthetic run, but bounded 8-turn retention is worse than
  `js_join`/`js_flat`/`js_buffer` in peak PSS (though still faster in time),
  `Box` pages were not returned quickly, and capacity is a hard 40 MiB cap.
  Do not present this as a general advantage or release optimization.
- No live-release claim; no real application, provider, credentials,
  Compaction, or external inference was touched. No Copilot injection exists
  in this directory.

## Layout and reproduction

```text
j13/direct/
  Cargo.toml / Cargo.lock
  src/lib.rs                     direct generator, bounds, atomic live cap, counters, Rust tests
  addon/Cargo.toml
  addon/build.rs                 -Wl,-z,nodelete
  addon/src/lib.rs               raw Node-API reply/stats/capabilities + Latin1 external string finalizer
  build.sh                       cargo release build -> direct.node
  direct.node                    built addon
  tests/common.cjs               memory sampler, stats helpers, GC helpers
  tests/emit_reply.cjs           raw byte emitter for Python differential test
  tests/equivalence.cjs          differential JS primitive checks
  tests/invalid.cjs              strict input rejection/trap tests
  tests/lifetime.cjs             GC/lifetime/atomic cap tests
  tests/workers.cjs              concurrent isolates, transfer, GC/terminate cleanup
  tests/worker_only.cjs          worker-only addon load/teardown regression
  tests/verify_hashes.cjs        650-turn distinct SHA-256 + join/buffer/viewport differential
  tests/test_python_fixture.py   actual pty_engine24 fixture byte comparison
  tests/run_all.py               all checks + benchmark + sanitization verification
  bench/scenario.cjs             one fresh-process scenario
  bench/run_bench.py             8 scenarios -> sanitized benchmark.json
  results/*.json                 sanitized aggregate results (all ok)
```

From this directory (`.../js_runner/j13/direct`):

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
"$ENGINE" --expose-gc tests/worker_only.cjs --out results/worker_only.json
"$ENGINE" --expose-gc tests/verify_hashes.cjs --out results/validation.json
python3 tests/test_python_fixture.py
python3 bench/run_bench.py --engine "$ENGINE" --out results/benchmark.json
```

Or run everything sequentially with `python3 tests/run_all.py` (optionally
`--skip-bench`). Latest `results/run_summary.json`: `ok=true`, 12/12 steps,
0 sanitization problems. No Copilot or sibling files were edited; no network
was used; no work was run under external data.
