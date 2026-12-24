# J1–J10: deriving the owned stateful reducer

[N1–N10](COLLECTIONS.md) covers collection recognition, shared libraries,
catalog invalidation, exact-trace placement and mixed UI costs.

[M1–M8](SHARED.md) measures cross-application reuse and browser delegation.

[L1–L5](DIRECT.md) measures direct state, decoding, serialization, function
libraries and repeated sessions against the typed and hand-written workers.

The [K-series follow-up](SPECIALIZATION.md) retains this generic path as a
control and adds typed lowering and independent runtime/application builds.

The [source reducer](../node_pilot/reducer.js) becomes a 1,950-node Ozagia
graph. The [generator](src/main.rs) consumes ordered syntax edges and binding
targets to emit [Rust](results/worker.rs). There is no JS source evaluation in
the native worker. The generated functions implement the branches, short
circuits, returns, local assignments, loops, ordered reply construction,
map updates, version increments, sorting and checksum loop. The prewritten
[value runtime](runtime.rs) supplies reference semantics, safe integer tests,
string operations, a single anchored ASCII key class and 64-bit wrapping
operations for the masked checksum. [Stream I/O](stream.rs) owns JSON parsing,
startup, framing errors and output. The original hand-written worker is only
a comparison target. Generated functions are annotated with graph node IDs.

## Scope and evidence

This is a fixture compiler for trusted, owned CommonJS source. It expects the
existing exports and helper ABI, plain `var` bindings, the supported two-argument
`forEach` callback and the documented worker protocol. It has no general JS
object prototype, arbitrary precision arithmetic, async or exception model.
The integer input adapter treats unsupported fractions as invalid numbers for
the reducer's safe-integer guards. The executable is a local test candidate.
It must not be used for unreviewed inputs or arbitrary user code.

- [Qualification](results/manifest.json): all 7,436 stdout lines across nine
  streams matched both Node and hand-written Rust byte-for-byte. This includes
  the saved error corpus, numeric boundaries, guard cases and six fresh seeds.
  Changing the JS version increment from one to two generated different Rust
  and the resulting output matched the changed JS. Reversing sort, adding a
  network call, division, recursion and a removed binding were rejected.
- [Contract evidence](results/contract.json): the analyzer identifies seven
  operations, four command fields, eight reducer errors, numeric bounds, key
  pattern, sequence step and state writes, with source node IDs. The trace
  checker applies the extracted operations, result types, errors and sequence
  step to observed responses. A changed terminal result failed on every stream.
  These are syntactic facts and fixture checks. They do not prove all possible
  paths or supersede the resident host's narrower input validator.
- The pilot creates `build/candidate/` with the source, graph, emitted worker,
  native executable, generator, build metadata, contract and manifest. Rust
  verifies an independently supplied manifest digest, checks each artifact,
  and reproduces the generated source and contract. Four tamper controls were
  rejected. The manifest is unsigned, explicitly `approved: false`, and stays
  separate from the resident dispatch catalog. Binary artifacts are local.

## Measurements

[Raw report](results/report.json). Each stream ran in all 24 launch orders of
four fresh-process arms. Elapsed time includes launch, stream transport and
shutdown. It excludes extraction, compilation, verification and selection.
PSS is the median of three Linux process-tree observations after consuming the
stream up to shutdown. The retained case keeps a forwarding Node parent.

| Worker | Saved, ms | Saved, KiB | New 1,201-line stream, ms | New, KiB |
|---|---:|---:|---:|---:|
| Node.js | 41.83 | 44,820 | 35.08 | 44,379 |
| Generated Rust | 19.82 | 759 | 11.08 | 712 |
| Hand-written Rust | 4.34 | 548 | 3.08 | 584 |
| Node forwarding to generated Rust | 46.26 | 43,443 | 35.96 | 39,185 |

The generated standalone worker won all 48 paired comparisons with Node.
The hand-written implementation is substantially faster. Retaining Node lost
the time advantage in both medians. No whole-browser saving is inferred.

Single observations on this host: graph extraction 89.41 ms, lowering and
contract derivation 18.83 ms, initial worker compile 833.00 ms with Cargo
dependencies warm, edited source rebuild 829.80 ms, unchanged Cargo invocation
19.60 ms. Median candidate verification was 14.99 ms. The edited build
recompiled the worker; no per-function incremental compilation is claimed.
Reuse is essential: approximately 43 saved-stream runs would amortize the
observed extraction, lowering and initial compilation at the median time
difference, excluding verification and deployment costs.

## Other execution paths

[JIT checks](../results/jit-check.json) cover six integer expressions including
three invoice inputs. Existing Ocelot `jit::compile` and the interpreter agreed.
Only the two constant expressions also passed the production rule-where gate.
Variable arithmetic needs additional overflow evidence; this probe uses x86-64
Linux i64 semantics and does not compile the whole reducer.

[Browser delegation](../browser_generated/README.md) uses generated integer
code for list-window bounds. Firefox and Chromium retain DOM and callback
ownership. Each injected binding failure recovers locally before emission.

## Reproduction

From the workspace root, build the [comparison worker](../node_pilot/README.md)
and the [isolated DSL tools](../HOSTS.md) with `--with-index` first. Use the
Ozagia virtual environment for extraction and system Python for Playwright.

```bash
P=ozma/scripts/intent_pilot
python3 "$P/state_codegen/pilot.py" --python ozagia/.venv/bin/python
ozagia/.venv/bin/python "$P/state_codegen/jit_check.py" --binary "$BUILD/target/debug/component_jit_probe"
python3 "$P/browser_generated/run_browser_pilot.py"
```
