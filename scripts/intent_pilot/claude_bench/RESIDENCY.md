# D1–D10: Claude Code module loading and residency

## End-to-end decision

For the public mod test workload, prefer bundling the diff hook entry. Keep
width computation in JavaScript. No changes were installed into Claude Code.
These experiments cover its plugin test runner and published mods; they
cannot predict interactive agent or model-request latency.

[Four full-suite pairs](paired-bundle-full.json) alternated order on the same
path with Claude Code 2.1.357. Every arm passed 772 identical cases in 58 files.
The compiler and harness ran outside the timed commands. Each value below is
a median across four runs; percentages are medians of the within-pair changes.

| Scope | Original seconds | Bundled seconds | Reduction |
|---|---:|---:|---:|
| Suite wall | 24.967 | 19.681 | 20.5% |
| Suite CPU | 77.872 | 51.512 | 33.8% |
| Diff wall | 13.613 | 8.440 | 38.2% |
| Diff CPU | 56.696 | 29.829 | 47.9% |

The [packager](bundle.py) uses esbuild 0.25.12 on the reviewed diff tree,
preserves a direct `export function register` declaration and checks the
result SHA-256. An earlier re-export wrapper was rejected by the loader.
568 inputs (316,406 bytes) yielded a 194,656-byte entry. Build and checks
took 149 and 201 ms on two runs, excluding checkout and source typechecking.
Even charging 201 ms per suite leaves every pair ahead by over four seconds.
Bundling changes the module graph, tree shaking and code shape together.
The measured gain cannot be assigned to any one of those effects. Tests that
directly import helpers still see the original sources; runtime hook loading
uses the bundled entry. Original sources passed full TypeScript checks. The
emitted JS occupying the `.ts` entry was transpiled with `--noCheck` and
exercised by the runner. No tests or policy modules were transformed.

[Separate qualification runs](attribution.json) used three timed passes and
one memory pass each. Median suite wall time: indexed width + suffix 24.730 s,
bundle 19.869 s, bundle + Wasm 21.040 s. Single sampled PSS peaks varied; in
the [second profile](phases.json) the control reached 696,387 KiB PSS
(90,563 file, 605,824 anonymous) and the bundle reached 818,884 KiB
(84,496 file, 734,388 anonymous). Sampling is sequential and misses short
processes. File-backed PSS covers all mappings, including runtime libraries.
No memory reduction or physical sharing of specific JS modules is established.

## Why loading matters

[Synthetic phase probes](phases.py) use separate scratch tests. Six trials of
eight cases per command measured median 162 ms with fixtures alone, 217 ms
with a session and empty registration, 886 ms loading the real entry with an
early return from registration, 941 ms including registration and session
behavior, and 537 ms for bundled sessions. `--version` alone took 10 ms.
These are contrasts between commands, not internal profiler spans. The
profile also records observed process lifetimes and concurrent memory samples.

## Native and Wasm boundaries

The [graph census](graph/README.md) now covers 2,890/2,890 files: 2,636 with
tree-sitter and 254 via TypeScript 5.9.3. Cross-parser checks covered all
2,398 previously recognized function regions. 109 structural groups and three
review candidates remain. Rust [kernel recognition](kernel/REPORT.md) now
owns the graph decisions and emits the same suffix kernel and graph digest.

The [layout kernels](layout/REPORT.md) borrow UTF-16 slices and handle lone
surrogates. On the isolated workload Rust took 416 ns/op versus 4,554 ns/op
Bun, with zero Rust allocations. Cold acquisition took 8.79 s. The
[Wasm adapter](width_wasm.rs) uses a bounded 4,096-unit private scratch area
and the documented `$.wasm.compile` API. JS writes UTF-16 once per call;
Rust borrows that region synchronously. Longer inputs and pre-session calls
use JS. No shared memory or WASI. Building the 1,142-byte module took 65 ms.

[Call counters](calls.json) on two isolated fixture sessions record the same
zero initial counts followed by two cell and three charged calls per observed
pane render, totaling 40 input units per render. This separate diagnostic uses
an initial discovery assertion followed by an exact replay; it does not count
as an upstream test. [Four alternating suite pairs](paired-wasm-full.json)
found bundled JS faster every time: median 19.188 s versus 20.808 s, 8.1%
median paired overhead. This includes session compilation and instantiation.

The [owned resident host](resident/README.md) exercises Node-API in Node and
Bun outside the Claude runner. Persistent batched suffix sessions took 4.22
and 3.56 ms respectively versus 44.81 and 49.36 ms fresh. All six configurations
passed mutation/reset and digest probes. These are logical resets of the owned
state, not a substitute for process isolation across untrusted workloads.

## Reproduction

Prepare the pinned clean checkout and CLI per [baseline](README.md); set
`S`, `D`, `CC` as there. Use esbuild 0.25.12 and rustc with wasm32-unknown-unknown.
The paired and call probes verify hashes from recorded reports. Regenerate
the individual arms first if changing the toolchain; review changed bytes.

```sh
E=ozagia/web/node_modules/.bin/esbuild
for arm in bundle wasm; do
  python3 "$S/run.py" --repo "$D/repo" --claude "$CC" --tsc "$D/tools/node_modules/.bin/tsc" --esbuild "$E" --variant "$arm" --output "$D/$arm.json" || exit 1
  python3 "$S/compare.py" --candidate "$D/$arm.json"
done
python3 "$S/paired.py" --full --repo "$D/repo" --claude "$CC" --esbuild "$E"
python3 "$S/paired.py" --full --repo "$D/repo" --claude "$CC" --esbuild "$E" --wasm
python3 "$S/phases.py" --repo "$D/repo" --claude "$CC" --esbuild "$E"
python3 "$S/calls.py" --repo "$D/repo" --claude "$CC" --esbuild "$E"
```
