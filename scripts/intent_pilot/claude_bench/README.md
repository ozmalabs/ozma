> Publication copy: external executables, upstream checkouts, generated `layout` and `kernel` Rust modules, session captures and raw evidence are omitted. Files ending in `.summary.json` contain selected fields only. Regenerate full reports before running evidence validators. Set `WORKSPACE` to the workspace root and activate the Ozagia Python environment for the examples.

# Claude Code upstream performance baseline

[E-series acquisition](acquire/README.md), [live long-context memory](acquire/CONTEXT.md)
and [F-series memory-first work](acquire/F_SERIES.md) cover automatic packaging,
concurrent processes, session retention, virtualized rendering and restore.

**[D1–D10: module loading and residency](RESIDENCY.md)** supersedes the
initial coverage and integration limitations below. The bundled diff entry
passed the unchanged suite and improved all four matched full-suite runs.

The benchmark runs the public [Anthropic mod-test workflow](https://github.com/anthropics/claude-code/blob/c0b4966359f4063b7c3fbf190e8fa3aa31c10c60/.github/workflows/mod-tests.yml)
using the published Claude Code executable. The [mod sources](https://github.com/anthropics/claude-code/tree/c0b4966359f4063b7c3fbf190e8fa3aa31c10c60/mods)
ship inside Claude Code. Six of the seven mods have upstream test directories.
The CLI launches its own child processes and supplies `claude-code/testing`.
Running these files with a generic JS test runner would change the environment.
The public suite covers built-in mods and the plugin test machinery. It does
not measure interactive model responses, a full agent session or the entire
internal application test suite.

## Bootstrap the layout and kernel generators

From `scripts/intent_pilot/claude_bench`, with the locked Cargo dependencies
cached, disable the default `generated` feature to build both generators
without upstream files or either `src/generated.rs`:

```sh
set -eu
export CARGO_TARGET_DIR="$(mktemp -d /tmp/opencode/claude-generators.XXXXXX)"
cargo build --offline --locked --no-default-features --manifest-path layout/rust/Cargo.toml --bin layout-generate
cargo build --offline --locked --no-default-features --manifest-path kernel/rust/Cargo.toml --bin kernel-gen
```

For optional generation, set `CLAUDE_CODE` to a clean external checkout of
`anthropics/claude-code`. In the same shell, use Python with `tree_sitter`
and `tree_sitter_typescript` installed. These commands keep all outputs
outside the publication tree:

```sh
test "$(git -C "${CLAUDE_CODE:?set an external checkout path}" rev-parse HEAD)" = c0b4966359f4063b7c3fbf190e8fa3aa31c10c60
test -z "$(git -C "$CLAUDE_CODE" status --porcelain --untracked-files=all)"
src="$CLAUDE_CODE/mods/diff/hooks/views/layout"
out="$CARGO_TARGET_DIR/candidates"
mkdir -p "$out/layout" "$out/kernel"
"$CARGO_TARGET_DIR/debug/layout-generate" --source "$src" --out "$out/layout/generated.rs" --graph-out "$out/layout/graph.json"
python kernel/generate.py --source "$src" --out "$out/kernel/generated.rs" --graph-out "$out/kernel/graph.json"
```

For full benchmarks in a disposable local copy, omit `--out` and `--graph-out`
to populate each crate's `src/generated.rs` and sibling `results/graph.json`.
Then use the default Cargo features. Keep these outputs out of publication.

## Recorded baseline

Claude Code 2.1.357, TypeScript 5.9.3. All 772 tests in 58 files passed
in all three timed runs and the separate memory pass. Wall times were 24.2694,
24.6434 and 23.9031 seconds. Median aggregate CPU time was 76.4057 seconds.
The largest sampled process-tree PSS was 830.17 MiB during `diff`. A separate
preliminary pass observed 763.25 MiB; treat peaks as approximate. The final
harness uses Linux pidfds to avoid polling delay in short timing samples.

| Mod | Tests | Median seconds |
|---|---:|---:|
| agents-md | 7 | 0.234 |
| diff | 402 | 13.154 |
| easel | 3 | 0.674 |
| hipaa-default | 6 | 0.124 |
| sec-default | 291 | 8.094 |
| telemetry | 63 | 2.028 |

## Reproduce on Linux x86-64

Use Python 3.11+ with psutil, Node/npm, Git and a fresh scratch directory.
The runner verifies the clean revision before and after execution. No sign-in
or user configuration is required. A temporary HOME and TMPDIR are shared
across runs, with a minimal environment and nonessential traffic disabled.
This is not a network sandbox. Only run trusted code.

```sh
S=ozma/scripts/intent_pilot/claude_bench
D=$(mktemp -d)
git clone https://github.com/anthropics/claude-code.git "$D/repo"
git -C "$D/repo" checkout --detach c0b4966359f4063b7c3fbf190e8fa3aa31c10c60
npm install --prefix "$D/tools" --ignore-scripts @anthropic-ai/claude-code@2.1.357 typescript@5.9.3
python3 "$S/run.py" --repo "$D/repo" --claude "$D/tools/node_modules/@anthropic-ai/claude-code-linux-x64/claude" --tsc "$D/tools/node_modules/.bin/tsc" --output "$D/repeat.json"
python3 "$S/compare.py" --candidate "$D/repeat.json"
```

`run.py` checks TypeScript separately. It starts one CLI per mod in the same
order as upstream, recording process wall time, aggregate child CPU time and
page faults. The suite time is the sum of the six command durations. Memory
is profiled in a separate pass, sampling Linux process-tree PSS approximately
every 50 ms. Short peaks may be missed. Per-test durations are CLI-reported
milliseconds aligned with sorted test names within each mod. Concurrent files
overlap; adding test durations does not give suite wall time.

`compare.py` requires the same revision, files, test identities, outcomes and
TypeScript version. A different candidate CLI can be supplied via `--claude`.
Keep the machine, run count and environment fixed and report binary digests.
These results are an unmodified baseline. Attribution to a representation or
copying change requires a separate instrumented build and matched candidate.

## Candidate protocol

All five configurations passed the same 772 cases in 58 files, three timed
passes and one memory pass each. Times are medians in seconds; PSS is a
single sampled peak in MiB. The full-suite runs were grouped by configuration.
Background experiments overlapped some samples, including the combined arm.

| Configuration | Suite wall | Suite CPU | Diff wall | Peak PSS |
|---|---:|---:|---:|---:|
| [Control](control.json) | 24.814 | 77.455 | 13.579 | 702 |
| [Parser](parse.json) | 24.821 | 77.747 | 13.477 | 674 |
| [Width](view.json) | 25.102 | 78.733 | 13.760 | 792 |
| [Both](combined.json) | 26.642 | 80.272 | 13.766 | 531 |
| [Suffix scan alone](tail.json) | 25.226 | 78.522 | 13.760 | 795 |

No full-suite improvement was established. The unchanged `sec-default`
suite alone took 9.60 s in the first combined run. Treat the PSS spread as
inconclusive because worker concurrency varies across runs.

A [follow-up](paired.json) restricted to the 402 diff tests alternated the
order of control and combined on one path for four pairs. Combined finished
32–504 ms sooner in each pair. Median within-pair savings were 1.45% wall
and 0.63% CPU. A single application of the two transforms took 2.14 ms,
including revision checking, excluding cloning and typechecking. Four pairs
are a preliminary signal. In [four additional full-suite pairs](paired-full.json),
the parser plus width scan won twice and lost twice. Median wall times were
25.052 s control and 25.137 s combined. Median paired elapsed change was
+117 ms. Even the diff portion favored control in three of those four pairs.
Keep the original implementation. No repeatable end-to-end gain was found.

### Graph inventory and native experiment

The [Ozagia census](graph/README.md) inventoried 2,890 TS/TSX files. It parsed
2,636, excluded 254 parser failures, and found 109 repeated structural groups
among 2,398 functions. Rust grouping produced three opportunities for review;
none authorize substitution. This is syntax coverage; binding checks for the
individual [suffix kernel](kernel/REPORT.md) use a separate 12-file closure.
The kernel recognizer is a Python tree-sitter prototype with pinned algorithms,
outside the Rust placement pipeline. It requires a Rust port before integration.

The standalone Rust `truncateStart` borrowed 101 of 512 outputs. Its UTF-8
contract covers valid Unicode scalar text. It does not accept lone UTF-16
surrogates. The [original Bun comparison](kernel/results/benchmark.json)
measured 12,445 ns/op vs 81 ns/op Rust. An [algorithm control](tail-check.json)
used the same backward scan in TypeScript and measured 1,525 ns/op vs 82 ns/op
Rust. Both comparisons matched all 512 outputs. The TS scan removes repeated
suffix reconstruction and rescanning; the difference cannot be assigned to
copying alone. Rust allocator counts and Bun runtime counters have different
scopes. Timing excludes input conversion, CLI startup and dispatch. Only the
TypeScript version of this algorithm ran in the upstream test environment.

The updated runner copies the pinned `mods/` tree to a disposable workspace.
It rejects unexpected differences outside `mods/diff/hooks`, checks test
hashes before launch, and checks the complete copied tree again after execution.
Use the new [control](control.json) for comparisons under this protocol. The
original baseline above used the clean checkout directly. The individual
reports retain raw samples and outcomes; [attribution](attribution.json)
groups the times by file. The sum of medians for individual files can exceed
elapsed time because the CLI runs files concurrently.

The [parser candidate](parse.py) keeps offsets into the immutable original
string and slices each arriving patch once. It avoids building an array of
every line and joining slices back into strings. The engine chooses whether
substrings share backing memory. The experiment does not assume zero physical
copies. [A negative control](reachability.py) inserted a deliberate throw in
the changed parser in a separate scratch copy. The unchanged diff suite failed
with the marker, confirming execution of the candidate code path.

The [Bun parser check](parse-check.json) compared 546 cases, including
truncated listings, Unicode, embedded NULs, malformed records and duplicate
headers. With 32 paths and 4,225 lines, 100 parses took median 42.08 ms in the
original and 32.53 ms in the candidate. A separate instrumented invocation
observed 33 versus zero array joins and 8,547 versus 4,256 split result
elements. These are API materialization proxies, not allocator byte counts.
The 18 dedicated parser tests accounted for only 78 ms of summed case time
in the control. The diff registration tests alone summed to 12.8 seconds.

An exploratory attempt to bundle and re-export the diff registration entry
was refused by Claude Code's hook loader. The failing variant was discarded.
The benchmark leaves the engine's hook validation and policy modules intact.

The [indexed width scan](view.py) advances by a UTF-16 surrogate pair only
for a code point above U+FFFF. It keeps the original tables and avoids a
per-iteration callback in source. [Bun comparison](view-check.json) matched
all 1,114,112 possible code point values including lone surrogates, plus five
mixed lines. Median time for 50,000 line measurements fell from 34.03 to
6.34 ms. This synthetic loop measures a pure function outside Claude Code.

The [I/O profile](io.json) is a separate pass over the diff suite. An initial
`strace` attempt exceeded 200 seconds and was discarded. Linux `/proc/self/io`
deltas include the adapter and waited-for children. The control and combined
arms both recorded about 81 MB read and 14 MB written at the syscall level,
with about 1.76 million writes. These counters include pipes and internal
runtime activity. They cannot identify JS heap copies, serialized payloads,
or which code issued each call. Disk read bytes were zero in both passes.

To repeat the experiments after preparing the scratch directory above:

```sh
CC="$D/tools/node_modules/@anthropic-ai/claude-code-linux-x64/claude"
for arm in base parse view combined tail; do
  python3 "$S/run.py" --repo "$D/repo" --claude "$CC" --tsc "$D/tools/node_modules/.bin/tsc" --variant "$arm" --output "$D/$arm.json" || exit 1
done
python3 "$S/attribution.py" "$D/base.json" "$D/parse.json" "$D/view.json" "$D/combined.json" "$D/tail.json"
python3 "$S/io_profile.py" --repo "$D/repo" --claude "$CC"
python3 "$S/paired.py" --repo "$D/repo" --claude "$CC"
python3 "$S/paired.py" --full --repo "$D/repo" --claude "$CC"
python3 "$S/reachability.py" --repo "$D/repo" --claude "$CC"
# Bun 1.5.0 on PATH or supply --bun /absolute/path/to/bun
python3 "$S/parse_check.py" --repo "$D/repo"
python3 "$S/view_check.py" --repo "$D/repo"
python3 "$S/tail_check.py" --repo "$D/repo" --bun "$(command -v bun)"
```
