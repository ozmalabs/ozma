# Component discovery in bundled JavaScript

**Finding:** Both components retained their behavior under full esbuild
optimization, but neither graph matched. The optimized list uses sequence
expressions and changes declaration forms. The pager also converts conditionals
to short-circuit expressions. Treat both as unresolved. Relaxing token checks
without modeling evaluation order, side effects and closure capture could
silently accept an incorrect replacement.

| [Recorded build cases](results/bundle-check.json) | Candidates for review |
|---|---|
| Joined, reordered, nested, unrelated sibling scope | Both |
| esbuild identifier/whitespace minification, separate module imports | Both |
| Rollup with and without tree shaking | Both; tree-shaken spans require inherited strictness |
| esbuild full optimization | Neither, despite browser parity |
| Changed author field, local shadow, later hoisted shadow, duplicate, export overwrite | Pager only |
| Shared shadow | Neither |

The reference index has two entries. Static tests recovered one true list
among 1, 8 and 24 altered siblings. The largest case originally exhausted the
scope budget. Ozagia now skips building irrelevant sibling function scopes
while continuing to scan for dynamic scope hazards within the same budgets.
The largest test is 40,353 bytes. No web-scale recall, performance advantage,
production safety or automatic substitution is established.

The experiment asks whether the same graph index can find the list and pager
when their byte offsets, wrapper scopes, module order and private variable
names change. Inputs are two authored fixtures and installed local bundlers.
No third-party site is captured. Do not run browser controls on unknown code.

## Reproduce

From the workspace root, use the pilot's [browser and graph prerequisites](README.md#optional-workspace-graph-check).
Set `CHROME` to the installed Chromium executable. The two engines use fresh
pages and a loopback origin. The browser runner executes known builds only.
The static scanner receives no source maps or expected component offsets.

```bash
P=ozma/scripts/intent_pilot
BIN=ozagia/web/node_modules/.bin
BUILD=/tmp/opencode/ozma-bundle-repro
ozagia/.venv/bin/python "$P/build_graph_runtime.py" ocelot "$BUILD" --with-index
INDEX_BIN="$BUILD/target/debug/component_index"
TOOLS=(--esbuild "$BIN/esbuild" --rollup "$BIN/rollup")
python3 "$P/bundle_behavior.py" --chrome "$CHROME" "${TOOLS[@]}"
ozagia/.venv/bin/python "$P/bundle_check.py" ocelot "${TOOLS[@]}" --index-bin "$INDEX_BIN"
```

Choose an unused `BUILD` directory for a new build. To reuse an existing build,
skip the build command. Pass `--native` to the last command with
`PYTHONPATH="$BUILD/py"` for a reference graph storage round trip. The comparison runs in
Ocelot's Rust `component_index` binary. The Python graph digest provides a
separate check on reference drift. To review a source change, inspect `--print-index`
and fresh browser output before replacing any evidence. Verification requires
the recorded `bundle-index.json` and `results/bundle-behavior.json` to agree
with the current sources. Keep tool versions fixed for reproducibility.

## What counts as a match

1. Ozagia finds immediate function invocations at statement boundaries and
   reports byte spans and free identifiers. The pilot checks those spans
   against the original bytes. Unsupported syntax cannot be promoted.
2. The Ocelot Rust index uses hash buckets keyed by the full canonical graph
   and dependency set. The sorted descriptor positions replace temporary
   node IDs in edges. An ambiguous key returns no selection.
3. Reject shadowed dependencies, duplicate definitions and conflicting direct
   writes to the two known exports. An unknown dynamic property, prototype
   mutation, imported helper or global replacement can still change runtime
   behavior. This is a controlled experiment, not a proof of script safety.
4. Independently compare the behavior of the whole bundle in both engines.
   The scanner checks the exact bundle digest against both reports. Browser
   equality cannot override a scope rejection. All hits stay **review-only**.

This is an offline Rust graph operation on exported snapshots. The one-shot
CLI accepts at most 32 MiB of JSON. It rebuilds the two-entry index per call;
timings would include process startup and serialization. There is no live agent
state, learning rule or production cache in the adapter. The input budget is
256 KiB per script, with at most 32 candidates in this pilot.

The reverse dependency exercise models `channel-view` as consuming both
components. Changing the list stylesheet invalidates the list and the view.
Changing the shared `document` dependency invalidates both and the view. This
models invalidation; no production browser cache is modified.

## Browser controls and strict mode

[Recorded browser runs](results/bundle-behavior.json) cover 15 builds per
engine using Chrome 159, Firefox 146, esbuild 0.25.12 and Rollup 4.70.2.
The independently authored pager produced the callback sequence
`2, 3, 2, 1, 3, 2` including pointer, keyboard and boundary checks. The changed
author field altered the list while the pager stayed stable. These are traces
from two specific components, not a compatibility percentage for the web.

Rollup tree shaking exposed a boundary problem. It removed both local strict
directives under an enclosing strict wrapper. Detached syntax alone missed
both components. The runner now records when a comparison uses inherited
strictness and still reports the unmodified source span and digest. Removing a
directive without a strict parent is a negative control. The hosted build and
the detached comparison representation are never interchanged.
