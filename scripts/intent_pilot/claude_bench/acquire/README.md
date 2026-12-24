# E1–E10: graph-selected Claude Code acquisition

**[F1–F12: long-session attribution, ownership, mmap store, virtualized host and restore](F_SERIES.md)** covers the follow-on memory-first implementation and qualification.

**[Single-session memory measurements](CONTEXT.md)** cover live Claude Code
and GitHub Copilot terminals, including a 650-turn session and a resume test.

## Results

[Six balanced comparisons](summary.json) passed all 772 cases per arm.

| Arm | Wall (s) | CPU (s) |
|---|---:|---:|
| Original | 24.996 | 77.905 |
| Diff alone | 18.762 | 48.788 |
| Three validated entries | 18.643 | 48.103 |

Median paired reductions for three entries were 25.57% wall and 38.55%
CPU. The extra entries won four of six comparisons against diff alone, with
only 78 ms median savings. The [Rust selector](place/README.md) prefers diff
alone in all three acquisition scenarios based on worst-pair savings. This
is advisory. Some timing runs overlapped independent local experiments.

The [graph](graph/README.md) matched backend file sets for all four non-policy
entries. The acquisition extractor used conservative text fallback on 254
files, separate from the prior compiler-based syntax census. Exact shared
regions are review candidates; byte equality alone cannot establish binding
or initialization equivalence. Graph discovery through Rust analysis took
824 ms before report writing. [Pack acquisition](report.json) took 443 ms
cold after discovery, 60 ms after process restart and 60 ms median resident.
The full three-entry cold charge plus staging leaves a median paired 23.79%
wall reduction before graph discovery. A resident catalog still verifies
inputs and bytes. Its latency advantage over reopening was negligible.

For the three accepted entries, [source packs](reuse.json) held 2,220 unique
blobs across 2,229 paths. Only 565 source bytes were saved. Median whole
build was 242 ms from direct files versus 234 ms through the pack loader,
excluding 144 ms initial packing. [Incremental rebuild](incremental.json)
after a single leaf edit took 56 ms versus 210 ms rebuilding all three. The
[persistent catalog](store/README.md) separately exercises concurrent clients,
independent snapshots, transitive invalidation and restoration.

The [mapping control](memory/REPORT.md) compared eight owned processes mapping
the same eight immutable module archives with eight processes using distinct
copies. Aggregate pack PSS fell from 22,144 to 2,752 KiB. This measures shared
file backing across identical archives. It does not imply a corresponding
reduction in a CLI's private heap. See [real process data](footprint.json).

These experiments use Anthropic's public mod tests and the pinned CLI described
in the [baseline](../README.md). They exercise the application plugin loader.
Model serving, complete interactive sessions and the private test suite are
outside the measured workload. No install or production promotion is performed.

## Protocol

1. Derive entries from hook manifests and follow local module dependencies.
   The policy modules remain inventory-only. The graph identifies candidate
   boundaries. Independent tests and backend checks determine eligibility.
2. The [Rust adapter](build/src/main.rs) checks the manifest, graph coverage,
   output edges and export signature. esbuild 0.25.12 emits one ESM module per
   entry. Moving the sole export to the original declaration preserves the
   parameter list and statement order. Only four pinned output digests are
   accepted for qualification; any other bytes require fresh review. [CLI
   validation](validation.json) passed with warnings for agents-md, diff and
   easel. Both representations of telemetry failed the external plugin check
   for its built-in-only stream. Preserve that mod byte-for-byte even though
   its preliminary tests passed. Original helper sources
   remain available to tests that import them directly.
3. [Qualification](qualify.py) verifies matching case identities for each
   changed mod, samples process-tree PSS separately and checks rejection of
   disabled, policy, incomplete and foreign closures. The [order fixture](order.cjs)
   checks an import cycle, a re-export, shared initialization and repeated
   registration with different arguments. These are scoped tests; bundling
   arbitrary modules can change evaluation, live bindings and diagnostics.
4. [Trials](trials.py) check TypeScript on the original sources. Emitted JS
   in a separate `packed.js` is selected via the scratch `hooks.json`. Earlier
   `.ts` replacement caused extra TypeScript warnings. The JS path leaves the
   original TS intact and avoids those warnings. The pack
   store runs as a resident subprocess. Acquisition includes hashing tools,
   verifying inputs and reading the resulting entry bytes. A cold trial uses
   an empty store, restart opens the populated store in a new process, and
   five live lookups reuse that process. Timings exclude toolchain builds,
   prior graph discovery, offline qualification, cloning and typechecking.
   The separately recorded graph time must be added for an unseen application.
5. All six orders of original, diff-only and automatic packaging are used
   once each. Trials run on the same scratch path. All measured arms launch
   one fresh CLI per mod, compare every test identity and outcome, then check
   test bytes against the pinned checkout. Staging is timed separately. The
   advisory placement comparison adds acquisition and median staging to each
   arm. The summary charges the automatic arm its full overhead against the
   original command time without credit for control staging.

## Reproduction

Prepare the clean checkout and tools from [the baseline](../README.md).
Use Linux, Python 3.11+ with psutil, Rust with offline dependencies, and the
Ozagia environment. Set `D` to the prepared scratch directory, `CC` to the
Claude Code executable, and use the workspace root as the current directory.

```sh
A=ozma/scripts/intent_pilot/claude_bench/acquire
E=ozagia/web/node_modules/.bin/esbuild
export TMPDIR=/tmp/opencode
node "$A/order.cjs" "$E"
python3 "$A/validate.py" --repo "$D/repo" --claude "$CC" --esbuild "$E"
python3 "$A/qualify.py" --repo "$D/repo" --claude "$CC" --esbuild "$E"
node "$A/incremental.cjs" "$D/repo" ozagia/web/node_modules/esbuild
node "$A/reuse.cjs" "$D/repo" ozagia/web/node_modules/esbuild
python3 "$A/trials.py" --repo "$D/repo" --claude "$CC" --tsc "$D/tools/node_modules/.bin/tsc" --esbuild "$E"
python3 "$A/summarize.py"
```

Use the recorded graph for this revision or regenerate it before qualification.
Qualification writes local trial pins; they are not deployment credentials.
The incremental test changes and restores one Unicode constant only in a
disposable clone, compares raw esbuild bytes across three build modes and
never dispatches the edited code. Its build measurements omit the independent
closure checks and catalog writes used by the full acquisition benchmark.

`reuse.cjs` independently drives esbuild from verified per-file byte packs.
The loader keeps the original importer directory for each input, so identical
barrel bytes can resolve to different dependencies. The memory cache shares
only immutable contents. Every generated entry must match its reviewed output
digest. The final negative control corrupts a disposable input, drops the
in-memory copy and requires the loader to reject it. The JS plugin incurs a
callback per input, and should be compared with direct file reads separately
from a cache hit that serves a complete entry without invoking esbuild.
