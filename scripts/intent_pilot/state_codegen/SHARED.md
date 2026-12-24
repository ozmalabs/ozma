# M1–M8: sharing generated components across applications

## Three-runtime comparison

[Raw samples and trace hashes](shared/hosts.json) compare Node v20.5.1,
Bun 1.5.0 and generated Rust in the same run. The JavaScript runtimes use
identical files and Node-compatible APIs. All arms match the previous traces.
Each cell lists **Node / Bun / Rust** median milliseconds.

| Application | Fresh, 4,000 operations | Warm, 256 line writes | Warm, 256 results buffered |
|---|---:|---:|---:|
| Meter | 27.660 / 11.309 / 1.163 | 0.645 / 0.416 / 0.196 | 0.199 / 0.113 / 0.034 |
| Inventory | 27.049 / 11.218 / 1.152 | 0.493 / 0.382 / 0.195 | 0.171 / 0.127 / 0.037 |
| Tracker | 27.281 / 11.213 / 1.178 | 0.571 / 0.402 / 0.217 | 0.178 / 0.111 / 0.034 |
| Invoice | 28.301 / 11.405 / 1.154 | 0.616 / 0.419 / 0.203 | 0.197 / 0.113 / 0.036 |

Fresh trials include process launch and exit, with 12 samples per arm.
Warm trials use one warmup block and 24 measured blocks, rotating through
all six orders. In the buffered arm, JS accumulates one string per block and
`--shared-block` emits Rust that flushes after 256 results. Only the driver
changes; the helper library identities are checked. Timings include pipes,
parsing and serialization. They do not isolate engine or arithmetic speed.
The test uses the same JS implementation under Bun and Node; Bun-specific
I/O optimizations and newer Node versions are unmeasured.

Live PSS medians after 128 operations ranged from 37,666–37,675 KiB for
Node, 23,961–24,022 KiB for Bun and 327–412 KiB for generated Rust. Applying
the earlier graph and compilation costs to this run's fresh-process savings
against Bun yields 281 sessions for cold meter, 52 for inventory, 49 for
tracker and 59 for invoice. These estimates exclude qualification and assume
the same cache state as the earlier build experiment.

The L reducer also matched all 12 traces (12,773 lines) across Node, Bun,
manual and direct Rust. Across 24 balanced fresh runs each, medians in that
order were 41.371 / 24.313 / 4.298 / 3.705 ms saved, and 34.642 / 20.450 /
2.999 / 2.536 ms for seed 40009. Earlier two-arm reports remain unchanged.

## Reviewed reducer regions

The [direct generator](src/regions.rs) replaces the L-series whole-module
digest with signatures for globals, helper functions, the reducer header
and its ordered statements. Local bindings are represented by declaration
order. The generator checks external references, effects, exports and
inference evidence before emitting code. The reviewed set remains specific
to this reducer. It can accommodate independent helper declaration order,
local renaming and selected output changes. The [region trials](shared/regions.json)
compiled eight accepted variants and compared 2,002 lines each against their
own Node output. Renaming and reordering required no rebuilds. Twelve changes
to dispatch, guards, arithmetic and other semantics failed generation.
The separate integer-module path below needs no reviewed per-app signatures.

## Stateful modules

`state_codegen GRAPH NEW_DIRECTORY --shared` accepts a small JavaScript
module with integer `var` state, binary functions and a `step` entry (or ESM
alias). The [Rust analysis](src/shared.rs) follows lexical parameter bindings,
resolves module identifiers, and converts declarations into typed state slots.
It preserves the order of assignments, including comma sequences introduced
by minification. It accepts integer literals and `+`, `-`, `*` with checked
safe-integer intermediates. This scope excludes floating-point arithmetic,
object identity, observable signed zero, external effects and arbitrary JS.

The analyzer discovers pure helper boundaries and records direct dependencies.
Each helper's canonical Rust source includes the identities of its callees.
Parameter spelling, module identifiers and source offsets do not enter that
source. The builder checks `components.json`, source identities, dependency
lock, toolchain and artifact pins before reuse. Function pointers connect
independently built libraries at the application boundary. Use a trusted local
catalog. The generated manifest carries `authorized: false`; a cache match
does not authorize execution.

Workers accept up to 65,536 newline-terminated JSON integer pairs (128 bytes
per line), with at most 32 functions, 32 state slots and 256 expanded calls
per operation. The batch mode stages output until the full stream succeeds.
Interactive mode publishes one result at a time and aborts on errors. The
host must never replay a dispatched operation on an ambiguous failure.

## Measurements

The [report](shared/report.json) uses 4,000 operations per fresh process,
ten order-balanced samples per arm and three separate live Linux PSS samples
after 128 operations. Each arm includes startup, input, execution, output and
exit. Node reads a batch and uses JSON.parse/stringify. Native uses `--batch`.
Startup dominates this comparison; the figures cannot isolate arithmetic
throughput or predict savings with an already-running Node process.

| Module | Node / native ms | Node / native PSS KiB | Build ms | Estimated sessions to recover generation + build |
|---|---:|---:|---:|---:|
| Meter | 27.534 / 1.144 | 37,679 / 325 | 2,791 | 108 |
| Inventory | 27.487 / 1.121 | 37,688 / 329 | 463 | 20 |
| Tracker | 27.462 / 1.196 | 37,694 / 329 | 436 | 19 |
| Invoice | 28.922 / 1.177 | 37,690 / 329 | 549 | 22 |

Builds are individual trials in order. Meter starts with an empty cache.
The others benefit from the existing Cargo dependencies and common multiply
library. Break-even rounds up extraction, generation and compilation time
divided by the median process-time saving. It excludes qualification, catalog
publication and operational costs. Cache hits still invoke the offline builder.

A [separate warm comparison](shared/warm.json) keeps both processes running
and preserves application state across blocks. After one warmup, 24 alternating
blocks of 256 JSONL operations each produced identical output. Median Node /
native times were 0.635 / 0.219 ms (meter), 0.644 / 0.207 ms (inventory),
0.576 / 0.196 ms (tracker), and 0.576 / 0.214 ms (invoice). This smaller
2.7–3.1× ratio includes interactive pipe transport, parsing and serialization.
It is a different workload from the fresh-process batch benchmark.

All four authored modules, and their renamed, esbuild-minified, Rollup and
split-module esbuild variants, matched their Node traces. All 16 variants
reused the original artifacts. An inventory operator change rebuilt the leaf,
its dependent helper and the application. Three source-drift controls failed
before building. Six unsupported graphs were rejected, including recursion
and mutation of undeclared state. The division case ran locally in Node. Four
invalid arithmetic batches aborted without publishing partial output.

The [seeded holdout](shared/holdout.json) adds 12 generated programs with
one to five state slots, mixed signs and order-dependent updates. All 1,536
results matched Node, reusing the same library. These programs come from the
supported grammar. They do not measure coverage of arbitrary third-party apps.

## Browser and Node hosts

[Host traces](shared/browser.json) compare local execution, delegation,
disabled dispatch and three injected pre-dispatch failures over ten operations
in each of Firefox, Chromium and Node. The browser bridge uses offline Playwright
bindings and a local process. JS owns DOM changes and callbacks. Reconciliation
of skipped native updates relies on the additive meter's semantics. It cannot
be applied to arbitrary state transitions. The test checks the same executable
digest for every host. It measures behavior, not whole-browser memory savings.

## Persistent placement for the L reducer

The [resident experiment](direct-resident.json) separately exercises the L
worker's JSONL protocol. The dispatcher accepts `--persistent-candidate DIR
MANIFEST_SHA256` at startup. The supplied digest must come from a trusted
reviewer. The test prepares an unsigned package under `build/direct/resident-package`
and supplies the pin locally. The host revalidates graph, source, artifact,
qualification and reset evidence, stages the checked executable, and uses the
existing placement gate. The manual default and K opt-in remain available.
The integer modules above have a different protocol and no resident grant.

Repeated dispatch took 6.695 ms for the saved workload and 5.860 ms for seed
40009, including package checks, transport and reset. The latter has also
been used in earlier benchmarks; it exercises contract dispatch. Placement
uses cold readiness and standalone costs, which omit dispatcher overhead.
One child handled 63 sessions before recycling; its replacement handled two.
The host checks the next ready frame before releasing output, caps response
lines at 64 KiB and total output at 16 MiB, and applies a ten-second request
deadline. Invalid packages invalidate the child. Retained, disabled, expensive
bridge and outside-contract cases used Node. Exited and bad-ready children
aborted without replay.

## Reproduce

From the workspace root with the [L-series prerequisites](DIRECT.md), the
Ozagia web toolchain and local Playwright browsers installed:

```sh
S=ozma/scripts/intent_pilot/state_codegen
python3 "$S/regions_check.py" --python ozagia/.venv/bin/python
python3 "$S/shared.py" --python ozagia/.venv/bin/python
python3 "$S/shared_holdout.py" --python ozagia/.venv/bin/python
python3 "$S/shared_warm.py"
python3 "$S/shared_browser.py" --binary "$S/build/shared/meter" --source "$S/apps/meter.js" --catalog "$S/shared/report.json" --output "$S/shared/browser.json"
cargo build --offline --release --manifest-path ocelot/runners/component_host/Cargo.toml
# After preparing the L-series local artifacts with direct.py:
ozagia/.venv/bin/python "$S/resident_direct.py"
# With Bun 1.5.0 on PATH, or pass --bun /absolute/path/to/bun:
python3 "$S/compare_hosts.py" --python ozagia/.venv/bin/python
```
