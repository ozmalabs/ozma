# Channel intent pilot

The [Claude Code benchmark](claude_bench/README.md) runs the upstream
mod suites through the published CLI as a real application baseline.

The [specialization experiment](state_codegen/SPECIALIZATION.md) compares
generated row layouts, independently cached builds and an opt-in resident path.

[Stateful generation](state_codegen/README.md) covers the graph-derived Node
reducer, package verification, JIT and browser boundary experiments.

See [resident dispatch and generation](RESIDENT.md) for the cached Rust host,
bounded stream contract, independent workloads and measured cold/warm paths.

See [cross-host results](HOSTS.md) for Node.js, graphical substitution,
callback ownership, and the cost of retaining a JavaScript host.

Development experiment for the [browser plan](../../docs/ozma-web-client-intent-tiering.md).
Use a disposable, synthetic service bound to loopback. The server, web client
and Rust clients have no Discord or Slack dependencies. Do not point the
capture or replay tools at personal sessions.

Run from this directory with Cargo, Python 3.10+, Playwright (Firefox for
verification and Chromium for memory) and psutil on Linux. Pass
`--executable /path/to/chrome` to select a specific Chromium build.

```sh
cargo test --manifest-path rust/Cargo.toml
cargo build --manifest-path rust/Cargo.toml
cargo test --manifest-path view/Cargo.toml
cargo build --manifest-path view/Cargo.toml
python3 -m unittest discover
python3 verify.py
python3 memory.py --executable /path/to/chrome --seconds 3 --pairs 2 > intent-memory.json
python3 switch_probe.py --executable /path/to/chrome > intent-switch.json
```

`verify.py` uses keyboard input to drive the JS client, checks the ordered
visible row model and records the four synthetic JSON response bodies. Both
Rust modes must produce the same five expected snapshots, including source
identity, sequence and cursor. The server request log checks that returning
to the first channel uses its cached state. Offline replay consumes only those
temporary fixture bodies. The negative tests change one field at a time and
run a separate loopback server that returns error responses with otherwise
valid bodies. A rejected operation must exit with no snapshot output.

`observe.py` groups the four responses into three signatures, discarding values.
Verification compares that output with [the expected observations](observed.json)
and the methods, paths, query names and response fields of the [declared Rust
package](rust/package.json). Observations never enable live access. Gestures
are supplied by the test, and state transitions and permissions are hand-coded.
The two Rust paths share state handling. This demonstrates request binding and
replay; automatic recovery of application behavior remains open.

Both modes feed their actual snapshots into the [Rust terminal renderer](view/README.md).
Verification checks the two-row viewport and anchor throughout the workflow.
This renderer consumes snapshots after the run; it does not yet drive user input.

| Step | Expected ordered message IDs | Request |
|---|---|---|
| Open A | 3, 4 | A latest |
| Older | 1, 2, 3, 4 | A older |
| Apply edit, delete and append | 1, 2, 3 (revision 2), 5 | A events after 0 |
| Switch to B | 3, 4 (B content) | B latest |
| Return to A | 1, 2, 3 (revision 2), 5 | None |

This ledger covers fixture data and request parity. It cannot establish
interactive native rendering parity, accessibility, full-site handoff,
production session safety or performance. The memory experiment estimates
what closing one page could save before paying for native rendering. Do not
compare a short-lived CLI's RSS against a browser process tree.

The switch probe checks the expected channel and rows after every cached
activation. It measures a scripted click to two animation callbacks after ten
warmups. This includes frame scheduling and excludes physical input and actual
display presentation. Use it to check the browser harness only.

## Component sub-packs

See [component discovery inside bundles](BUNDLES.md) for the two-component
experiment, build matrix and reproduction commands.
The [ordered effects aperture](APERTURE.md) revisits its two full-optimization
misses and tests a native terminal pager against the browser.

`subpacks.json` is a reviewed sidecar to `rust/package.json`. `verify.py`
checks actual browser response bodies against its two pins. The message list
owns one JS and one CSS file; the controls pin covers styling only. The fixture
maps a single file per type to a logical role. `subpacks.py` hashes raw response
bytes with SHA-256, then hashes compact key-sorted JSON for the definition.
Only site-approved matches become offline candidates. Page-level styles,
handlers and layout still need separate checks. No JS is skipped in this test.

Run `python3 subpacks.py` to print prospective pins. Review the diff and rerun
parity tests before accepting any revision. Normal verification never rewrites
pins. `test_subpacks.py` covers drift, missing inputs, catalog changes, site
isolation and preserving unrelated matches.

### Optional workspace graph check

Run from the multi-repository workspace root. Ozagia needs the optional TSX
grammar. The browser controls use the Playwright environment, separately from
the graph runner.

```sh
python3 ozma/scripts/intent_pilot/component_behavior.py --both --executable /path/to/chrome --esbuild ozagia/web/node_modules/.bin/esbuild
ozagia/.venv/bin/python ozma/scripts/intent_pilot/graph_check.py ocelot
ozagia/.venv/bin/python ozma/scripts/intent_pilot/build_graph_runtime.py ocelot /tmp/opencode/ozma-graph-runtime
PYTHONPATH=/tmp/opencode/ozma-graph-runtime/py ozagia/.venv/bin/python ozma/scripts/intent_pilot/graph_check.py ocelot --native --esbuild ozagia/web/node_modules/.bin/esbuild
```

`--native` requires a compatible `substrate_rs`. Skip the build if already
present; the offline build needs cached Cargo dependencies and a new output
directory. The last command names the
temporary local build: a copy of Ocelot's `runners/dsl` built with `cargo build
--offline --lib`, with `libsubstrate_rs.so` installed as `_native.abi3.so`
alongside the copied `python/substrate_rs` wrappers. The existing checkout's
extension requires GLIBC 2.43. No checkout binary or lockfile was replaced.
Productions for this storage round trip are derived from the input edge types;
the test checks preservation, not semantic validation by a separate grammar.

Ozagia supplies the ordered syntax and lexical edges. Ocelot compares typed
descriptors and edge multiplicities without relying on numeric IDs. On a JS
checksum miss the runner verifies the original package, stylesheet, extractor,
graph version and fingerprint. `--print-index` emits a prospective index for
review. Normal runs cannot replace a byte pin. Browser evidence in
[component-behavior.json](results/component-behavior.json) is bound to the
exact original, renamed and altered script bytes. The test compares behavior
of JS variants; it does not replace the browser's renderer.

**Result:** The [v2 graph](results/graph-check.json) has 545 nodes, 591 edges
and 47 lexical reference edges. Both the original 1,613-byte script and an
898-byte esbuild 0.25.12 variant qualified for the same structural review.
The first projection missed the latter: esbuild expanded four shorthand
properties and removed ten statement terminators. V2 expands ordinary object
shorthand while retaining keys and ignores selected final block terminators.
This tests identifier and whitespace minification only. It does not establish
equivalence for syntax optimizations, reflection or arbitrary bundles.

## Discovery and execution follow-up

**D1 result:** [Firefox 146](results/heldout-firefox.json) and [Chrome 159](results/heldout-chrome.json)
agreed on all five B-first transitions and all seven reordered transitions.
The latter required `1, 1, 0, 1, 1, 0, 0` requests: the same switch to A
fetched once and then used the cache. Both engines repeated the five-step
result after context reset, ignored the known heartbeat and abstained on two
identical concurrent requests. All 31 Python unit tests passed.

**Boundary:** changing the appended ID from 5 to 6 invalidated the predicted
state at receipt and cached return in both browsers. The observed projection
still carried the changed ID, author and text correctly. The learner generalizes
the interaction order and cache behavior for this dataset. Keep its literal
row predictions offline. Future work should bind effects to incoming entities
and test unseen histories before using learned state in an interactive client.

Run `python3 heldout.py` (Firefox) and `python3 heldout.py --executable
/path/to/chrome` after the tests above. The learner receives observed A-first
edges after the reference ledger passes. The runner serializes the model and
predicts both B-first sequences before starting a separate test server. The
longer sequence switches away and back before pagination, then visits both
cached channels. A duplicate history fetch forces abstention. A declared
heartbeat is ignored. These controls use the loopback request log; unknown
traffic cannot be inferred away on an arbitrary page.

`projection.py` compares the first two observed JS rows with the corresponding
JSON objects. A property is usable only when exactly one candidate field has
the same typed value across both examples. Tests swap text and author fields
and force ambiguous equal columns. This works for direct copies only, with
known DOM selectors, aligned rows and four allowed field names. A further
control changes an incoming ID, author and text while keeping the response
shape. Verify field projections against new values and flag old ID predictions
both on receipt and on cached return. Never substitute a predicted message for
an observed server result.

| Investigation | Decision |
|---|---|
| [Unbrowse](results/unbrowse.md) | Borrow the idea of field provenance. `observe.dependencies` checks the cursor and sequence against earlier responses for the same channel. These are declared dependencies checked against evidence; equal values alone do not prove causality. Keep the graph local. |
| [Rever and Servo](results/rever.md) | Retain Playwright on Linux. Rever’s macOS packaging and patched Servo capture path make direct adoption expensive. No local engine comparison was run. |
| [Wren-inspired execution](reducers/README.md) | Native Rust remains the baseline. Direct Wasm matched output and Wasmtime recovered after forced traps. Wren itself was not run. |
| [Javy](javy/README.md) | Same JS source passed both hosts. Fresh-process startup was more expensive under Node WASI. Defer embedding. |

Only synthetic UI state is learned. The test still supplies gestures, channel
targets and request allowlists. Scope, server authorization, event semantics
and accessibility require independent checks.

## Local evidence · 23 December 2026

Chrome for Testing 159.0.8154.6, Linux x86-64, 64,222 MiB RAM, headless,
seven background pages and a two-row fixture replaced by `about:blank`.
Two pairs per scenario per run, three-second windows. Values are before minus
after median browser-tree PSS. The last column compares integrated PSS savings
to the largest absolute unchanged-window difference in that run and scenario.

| Run | Background | Median PSS reductions (MiB) | Above noise |
|---|---|---:|---:|
| [Initial](results/headless-memory.json) | Cross-site | 9.6, 6.8 | 2/2 |
| Initial | Same-site tab present | 7.7, 8.4 | 0/2 |
| [Repeat](results/headless-repeat.json) | Cross-site | 6.85, 6.9 | 2/2 |
| Repeat | Same-site tab present | 6.7, 7.6 | 1/2 |

Median process count stayed unchanged in all release pairs. In the initial
same-site control the median dropped 76.85 MiB without closing anything.
Other browser tests overlapped the initial run. Retain the outlier and treat
same-site savings as unresolved. Short windows and variable sampling overhead
limit both runs. The [web switch probe](results/headless-switch.json) recorded
33.3 ms median and 33.4 ms p95 over 100 activations. That interval includes
two animation callbacks; it is unsuitable for comparison with a Rust state
update or a vendor channel-switch figure.

**Decision:** hold expansion. The narrow cross-site signal warrants a matched
local test with a realistic channel history and the cost of a resident Rust
view included. This evidence does not pass B3 or E3. No third-party test,
package distribution, production credentials or writes are authorized here.
