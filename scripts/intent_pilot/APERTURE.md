# Ordered effects as a second aperture over the component graph

The original Ozagia graph retains token spelling, syntax positions and
`binds_to` edges. The semantic aperture reads those same nodes with additional
grammar metadata. Ocelot projects an ordered sequence for each supported
function body. A match is evidence for review only. The byte pin and structural
test remain independent, including their original negative results.

## Scope

- **S1–S3:** Preserve control and data dependencies. A local reference names
  its declaration by lexical order. Preserve property names, receivers, calls,
  literals, operators, callback arguments, return values and throw order.
  Flow diagnostics refer back to individual input node IDs. IDs are local to
  a single graph and cannot be compared directly across builds.
- **S4:** In discarded-value positions, lower comma expressions to ordered
  steps, and `&&`/`||` to guarded steps. Split a return sequence into effects
  and its final value. Treat a bare function-tail exit as guarding the remaining
  steps. Compare `typeof x` to string literals under a common equality form.
  Group adjacent declarations only when their order is preserved. Treat an
  initialized, locally unmodified lexical binding as fixed. A write through a
  captured reference counts as a write.
- **S5–S6:** Compare the list and pager to both candidates in the optimized
  bundle, then run the separate disclosure control. Keep dependency changes
  visible even when the browser outcomes agree. These examples do not cover
  arbitrary reflective code, proxies, asynchronous interleavings or exceptions
  caught across function boundaries. This is a structured projection, not a
  general JavaScript equivalence proof or whole-program control-flow analysis.
- **S7:** A separate native terminal pager executes bounded navigation commands.
  It can be disabled without replaying input. The parity check compares the
  same commands with JavaScript in two browsers. The native control has no
  browser authority. No automatic in-page substitution is enabled.

### Interpreting the comparison

[Recorded aperture and flow results](results/semantic-check.json). The Rust
diagnostic pass still marks two calls through a local binding in the list and
one caller-provided callback in the pager as dynamic. The ordered match keeps
these references; it cannot prove their runtime targets. No live promotion.
The diagnostic pass reports potential effects by source node and branch, not
the actual sequence of asynchronous events in a browser.

| Reference | Optimized span `[6, 870)` | Optimized span `[870, 1970)` |
|---|---|---|
| Message list | Same ordered view | Different |
| Pager | Different | Same ordered view |

The offsets are bytes in the jointly optimized fixture. The scanner supplies
spans without prior labels. The comparison does not use those offsets as
features. Both original structural fingerprints still miss. Changing the
rendering sink, author field, pagination label or event type in optimized
bytes separately produces a distinct ordered view.

The [original bundle report](results/bundle-check.json) retains zero structural
matches for full esbuild optimization. Compare both discovered candidates to
each reference, including the off-diagonal pairs. A unique ordered-view match
for each component is useful only if the two spans are distinct. The runner
also checks 30 negative pairs, eight positive pairs and 36 variations on guard
direction and callback order. Four additional compiler snippets exercise
sequences, conditions, early exits and discarded ternaries. The last initially
missed and informed the projection. Those are development controls, not an estimate of
precision on arbitrary sites.

The Rust pager and both JS builds agreed on 514 commands per browser and build,
with 315 callbacks per sequence. The last two protocol commands tested explicit
disable followed by a further input; both returned `engine`. This tests a
standalone replacement for the pager's state transitions. The fixture host
restored the last confirmed page in JS with zero callbacks. A fresh Enter on
Next produced exactly one callback, in both builds on both engines. It does not establish
graphical or screen-reader parity between terminal and web controls.

## Reproduce

Use the [bundle setup](BUNDLES.md) from the workspace root with a fresh build
directory and `--with-index`. Set `P`, `BIN`, `BUILD`, `CHROME` as there.

```bash
python3 "$P/disclosure_behavior.py" --chrome "$CHROME" --esbuild "$BIN/esbuild"
ozagia/.venv/bin/python "$P/semantic_check.py" --binary "$BUILD/target/debug/component_aperture" --esbuild "$BIN/esbuild" --rollup "$BIN/rollup"
cargo test --offline --manifest-path "$P/view/Cargo.toml"
cargo build --release --offline --manifest-path "$P/view/Cargo.toml" --bin pager
python3 "$P/pager_parity.py" --chrome "$CHROME" --esbuild "$BIN/esbuild"
"$P/view/target/release/pager" --terminal --page 2 --total 5
```

Use `n` and `p` to move, `d` to disable and `q` to quit. Protocol results
include a callback only on an effective page change. `mode: engine` signals
handoff to a host; the CLI does not launch a browser. The [pager measurements](results/pager-parity.json)
include Rust command parsing and the pipe round trip, excluding painting,
terminal handling and browser work. No end-to-end speedup is implied.
The Linux process-only PSS samples at commands 10 and 514 were both 566 KiB
in this run. They exclude the host, renderer, display and graph processing.
The warm protocol median was 8.98 µs and p95 11.93 µs. The measurements are
specific to the local release binary and headless development host.

### Residual: a dependency that disappeared

The [disclosure panel](results/disclosure.json) passed ordinary keyboard,
ARIA and callback comparisons in Firefox and Chromium. esbuild replaced
`Boolean(value)` with `!!value`. With an instrumented `Boolean` forwarding to
the original implementation, one toggle still opened both panels, but the
original invoked the global once and the optimized build never invoked it.
The changed dependency is therefore observable. Keep this candidate on the
engine path even though its visible state agreed on the ordinary trace.
