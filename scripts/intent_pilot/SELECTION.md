# G1–G7: choosing a worker from a graph snapshot

## Selection boundary

`run_worker.py` runs the owned saved stream once. Ozagia supplies the syntax
graph. The adapter hashes a snapshot of each input and executes the bytes
from that snapshot. Ocelot checks the catalog, direct CommonJS imports,
component eligibility and dependency closure in Rust. Its planner enumerates
up to 20 eligible components, charging each native cost once and crediting
each released host once. Retained hosts contribute no credit. Equal savings
prefer fewer replacements, then stable ID order. Costs are integer KiB.

The [catalog](node_pilot/catalog.json) records the reviewed worker and reducer
separately. The worker requires the reducer. Both ship in the same native
binary, so the reducer adds zero incremental PSS. The observed host cost is
44,473 KiB and the native worker cost is 555 KiB. The model predicts 43,918
KiB saved when the whole host can go away, based on the [earlier worker
measurements](node_pilot/results/measure.json). This excludes selection and
adapter memory. Costs are supplied by the experiment; the planner does not
discover live system processes.

The [dispatch report](results/dispatch.json) includes 19 sessions and four
synthetic topology checks. Changing the reducer leaves the worker's own pins
valid but blocks the group. Disable, missing approvals, changed modules,
unavailable selector, missing native binary and unfavorable cost all preserve
the engine. An injected launch failure falls back before input; a worker that
exits unsuccessfully or returns a mismatched output digest aborts the session.
No state is replayed.
Each independent session rechecks its inputs. There is no hot migration.

The trusted local catalog also pins the **workload**. A different stream
uses the original Node worker. A rebuilt native binary with a different
checksum requires independent review and parity testing. This pilot assumes
trusted local files and tools; the catalog is unsigned. Never use the harness
to launch untrusted code. Graph similarity alone never authorizes execution.

## Timing including selection

Across [six balanced launch orders](results/dispatch-time.json), direct Node
took 40.32 ms median, the automatic Rust path 27.41 ms, and Node through the
disabled selector 61.14 ms. Native won all six comparisons with direct Node.
The median reduction was 32.0%. The selector used a debug build. Measurements
include worker launch, the saved input, output checking and, for both routed
arms, snapshot reads, graph construction, hashing, selection and staging. They
exclude Python interpreter startup and loading the catalog and cost report.
Routing also adds measurable overhead when fallback is required. These short
runs characterize this fixture only.

## G1–G3: observations over the graph

The flow diagnostic now follows simple DOM allocations, aliases and assignments
when classifying `.value`. The four spurious reducer hints disappeared in each
build. A direct input element still has a DOM read. Inference is bounded and
flow-insensitive; reassignment and opaque parameters can still mislead it.

The [CommonJS comparison](results/node-recognition.json) recovers both the
compact and optimized esbuild reducer misses in the [original report](results/node-check.json).
The caller explicitly supplies CommonJS scope. A free `require` identifier
alone cannot make top-level declarations private. The projection recognizes
quote style, some literal encodings, merged `var` declarations, loop initializers
and conditional returns. It rejects optional chaining and unsupported control
flow. Four reducer edits and nine smaller negative pairs stayed distinct.
All three builds produced the same 2,002 lines as Rust. The wrapper's `try`
remains outside the ordered comparison; direct imports and exact bytes cover
its role in dispatch. Interop wrappers, observable function names and general
JavaScript equivalence remain outside this evidence.

The [movement experiment](results/movement.json) improved from 9/15 to 15/15
on the same synthetic held-out fixtures. The Rust search learns partial
one-to-one slot mappings, literal insertions and field copies. It prefers
same-position copies and requires a unique mapping under those assumptions.
Ambiguous and empty training abstain. Identity, shuffled training targets and
wrong test pairings scored zero. A [second probe](results/flow-transfer.json)
used call paths extracted from JavaScript graphs. It predicted a combined
swap and insertion, and declined a query containing an extra effect. These
are trace predictions. A reordered call can change behavior; transfer does
not establish equivalence or grant permission to reorder execution.

## Reproduction

Use the [host setup](HOSTS.md) and `build_graph_runtime.py --with-index`.
Set `BUILD` to the isolated build directory, then from the workspace root:

```bash
P=ozma/scripts/intent_pilot
D=$BUILD/target/debug
PY=ozagia/.venv/bin/python
$PY "$P/run_worker.py" --binary "$D/component_select" > /tmp/opencode/worker-output.jsonl
$PY "$P/dispatch_check.py" --binary "$D/component_select"
$PY "$P/dispatch_time.py" --binary "$D/component_select"
$PY "$P/node_check.py" --binary "$D/component_aperture" --esbuild ozagia/web/node_modules/.bin/esbuild
PYTHONPATH="$BUILD/py" COMPONENT_TRANSFER_BIN="$D/component_transfer" python3 ocelot/scripts/component_movement_probe.py
$PY "$P/flow_transfer.py" --bin-dir "$D"
```

Use `--disable` or `--retained` with `run_worker.py` to force the original
engine or declare another consumer of Node. stdout carries the worker protocol;
stderr carries the decision. The dispatch tests require the approved build.
