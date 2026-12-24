# J12 measured string-birth boundaries

Separate diagnostic research only under
`ozma/scripts/intent_pilot/js_runner/j12/boundaries/`. No sibling or upstream
file was edited: the reused `session/newer/pty_engine24.py` remains SHA-256
`c9b70483504628ee3d18fd9e0c583ed8f54f6376962e14957756920c70d2f7d8`, and the
pinned Copilot 1.0.63 package tree (316 files, SHA-256
`067ea5edc3979a266acf42298ea95308a5cb38a4c5df073807c6b5d2a29657f9`) and
embedded Node 24.22.1 `ozma-js` engine were verified unchanged before and after
each run.

## Question and result

Which builtin operation births large primitive JS strings in the actual
Copilot 1.0.63 application when launched through the unchanged official
`npm-loader.js` on the embedded Node 24 host, who calls it, does the result
move or repeat, and is there **one safe, measured operation** to nominate for a
later native-substitution experiment?

**Nomination: `String.prototype.substring`**, with an explicit abstention if
the sole objective is retained conversation-history memory. In the measured
20-turn run it produced 135 primitive string outputs of at least 16 KiB
(10,621,642 UTF-16 code units total), all 135 directly from the pinned
`app.js` (100% app caller, zero runtime/dependency/other/unknown callers). All
135 had a primitive-string receiver and only integer or `undefined` arguments,
so a narrow UTF-16 code-unit fast path could cover every measured large birth
and delegate non-primitive receivers, unusual coercion, Symbols, or
out-of-range inputs to the original builtin. It carried no generated-code
markers, no repeated digests, and none of its large outputs was later
re-observed as a consumed input, so its retention signal is **low**: these
large births are ephemeral rather than retained response/history content.
It is also hot on large receivers: 1,104,183 calls whose receiver was at least
16 KiB (about 43.9 billion code units of receiver length) even though most
results were below the large-output threshold.

`String.prototype.slice` is the only other pure-UTF-16 candidate with a high
retention signal, but it was much smaller and less clean in this sample
(18 large births, 482,458 bytes; 16 from `app.js`, two from runtime source
loading; 16 carrying generated-code markers; two large outputs later consumed
by `Buffer.from`/`TextEncoder.prototype.encode`). It remains a secondary
candidate only if retained-content age is required.

## Method

`run_boundaries.py` imports `../../session/newer/pty_engine24.py` for the
private `unshare -Urn` loopback-only network policy, disposable HOME/work
directory, synthetic Anthropic Messages loopback server, whole-tree memory
sampling and workspace checks. It runs the official package entry
`npm-loader.js` with the embedded `ozma-js` v24.22.1 binary in a 40x120 PTY:

- 20 turns, each a short synthetic prompt requesting a synthetic response of
  1,000 generated code lines (~50 KiB) and a unique end marker (fixed
  deterministic provider output).
- Documented account-free BYOK setup only: loopback `COPILOT_PROVIDER_BASE_URL`,
  `COPILOT_PROVIDER_TYPE=anthropic`, `COPILOT_MODEL=claude-sonnet-4.6`,
  `COPILOT_OFFLINE=true`, `COPILOT_AUTO_UPDATE=false`, proxy variables closed to
  loopback, disposable empty work directory and HOME. No token, API key,
  bearer header, ambient environment, real prompt or tool grant was used.
- Session-only folder confirmation, no remembered trust, `/exit` clean close.
- Verified 20 provider requests, 20 responses, 20/20 visible turn markers,
  zero extra requests, exit status 0, empty workdir unchanged, no trusted
  folder persisted, disposable tree removed.
- `index.js` spawns the actual application process with `COPILOT_RUN_APP=1`.
  The preload activates only in that app child (the loader parent stays
  inert), so the report describes the application runtime rather than loader
  startup.

### Diagnostic preload

`boundaries_preload.cjs` is a transparent `--require` diagnostic. It wraps 11
existing builtins before application code runs:

| Birth / output operations | Consumer / boundary operations |
|---|---|
| `Buffer.prototype.toString` | `JSON.parse` |
| `JSON.stringify` | `Buffer.from` |
| `TextDecoder.prototype.decode` | `Buffer.byteLength` |
| `String.prototype.slice` | `TextEncoder.prototype.encode` |
| `String.prototype.substring` | |
| `String.prototype.split` (array result) | |
| `Array.prototype.join` | |

Wrappers call the original with the exact receiver and arguments via
`Reflect.apply`, return the exact original result (or propagate the original
exception), and preserve the method descriptor and function name/length. A
reentrancy guard covers only metadata observation, never the original call.
Observation never changes return identity, argument values or output bytes.

Recorded metadata is bounded and content-free:

- Primitive string outputs with length >= 16,384 UTF-16 code units (16 KiB of
  ASCII) are counted, with length buckets and primitive-receiver/simple-
  argument eligibility counters.
- SHA-256 digests are computed transiently for repeat detection; only up to
  4,096 digest records are stored (overflow counted), plus at most 12 repeat
  digest groups in the report. No strings, buffers, arguments, stack frames,
  paths or environment values are retained or written.
- Immediate caller of each counted large output is reduced immediately to
  `app_js`, `runtime`, `dependencies`, `other`, or `unknown` using
  `node:util.getCallSites` when attribution is enabled; frame names/lines are
  never retained. No `not_collected` entries appear in attribution mode.
- Boolean marker classes (generated-code line prefix, TS fence, end marker,
  prompt marker) are tested with substring scans and stored only as counts.
- Digest-matching movement edges connect a measured producer to a later
  measured consumer (including string-to-byte boundary operations and bounded
  binary digests for Buffer/TextEncoder round trips). No content is kept for
  matching; only digests and counters.
- `retention_potential` is a bounded **signal**, not a heap-residency
  measurement: `high` when output digest reuse/repeat and at least one marker
  are both observed, `medium` when one is observed, `low` when neither is.
- The sanitized report is written once on normal exit to an internal
  disposable path; nothing is printed to the application's stdout/stderr by
  the preload.

`runtime` includes embedded Node/loader internals such as the single
9,904,336-unit `TextDecoder.decode` result whose 9,904,363-byte input matches
the pinned `app.js` byte size; `app.js` attribution distinguishes it from
application work.

### Attribution and timing separation

Two separate runs/files are stored:

- `results/boundaries_attribution.json` — diagnostic preload + caller
  attribution. Its elapsed value is marked diagnostic-only and is **not** used
  for timing.
- `results/boundaries_timing.json` — same 20x1000 PTY workload with no
  diagnostic preload at all; separate elapsed/memory record, no preload report
  and no caller counts.

The attribution run took 27.127 s (diagnostic only); the separate timing arm
completed the same 20 turns in 21.847 s with clean `/exit`. No speed or memory
benefit is claimed from these single samples or from comparing them.

## Measured attribution results (20 turns, 1,000 lines each)

20/20 turns completed exactly: 20 provider requests, 20 responses, 20/20
visible markers, 0 extra requests, clean `/exit` status 0, no package drift.
Total wrapped calls: 7,032,362; primitive string outputs: 6,190,839; large
string outputs (>= 16 KiB): 1,484 totaling 162,112,092 UTF-16 code units.
Immediate callers of large outputs: `app_js` 1,481, `runtime` 3,
`dependencies` 0, `other` 0, `unknown` 0, `not_collected` 0.

| Operation | Calls | Large string outputs | Large bytes | App / runtime callers | Marker outputs (code / fence / end / prompt) | Repeat hits | Reused as input | Retention signal |
|---|---:|---:|---:|---|---|---:|---:|---|
| `String.prototype.substring` | 1,380,374 | 135 | 10,621,642 | 135 / 0 | 0 / 0 / 0 / 0 | 0 | 0 | low |
| `String.prototype.slice` | 4,414,763 | 18 | 482,458 | 16 / 2 | 16 / 0 / 0 / 0 | 0 | 2 | high |
| `JSON.stringify` | 3,459 | 735 | 107,148,189 | 735 / 0 | 545 / 545 / 545 / 182 | 448 | 39 | high |
| `Array.prototype.join` | 392,217 | 595 | 33,955,467 | 595 / 0 | 77 / 77 / 80 / 0 | 120 | 0 | high |
| `Buffer.prototype.toString` | 18 | 0 | 0 | 0 / 0 | 0 / 0 / 0 / 0 | 0 | 0 | low |
| `TextDecoder.prototype.decode` | 6 | 1 | 9,904,336 | 0 / 1 | 0 / 0 / 0 / 0 | 0 | 0 | low |
| `JSON.parse` | 3,085 | 0 | 0 | n/a (consumer) | 0 / 0 / 0 / 0 | 0 | 39 input matches | low |
| `String.prototype.split` | 838,340 | 0 | 0 | n/a (array result) | 0 / 0 / 0 / 0 | 0 | 0 | low |

Additional boundary/binary observations:

- `Buffer.from` saw 2 large string inputs (160,508 units; one digest matched a
  measured producer), produced 2 large binary outputs (120,379 bytes);
  `TextEncoder.prototype.encode` saw 1 large input (95,648 units, digest
  matched) and produced 1 large binary output (95,648 bytes).
- `TextDecoder.prototype.decode` consumed 1 large binary input (9,904,363
  bytes) from runtime source loading; `Buffer.from` and `TextEncoder` outputs
  did not match later mature binary inputs before exit (`binary_roundtrip_hits`
  0).
- String digest movement edges: `JSON.stringify -> JSON.parse` 39;
  `String.prototype.slice -> Buffer.from` 1; `String.prototype.slice ->
  TextEncoder.prototype.encode` 1.
- 916 distinct large-output digests recorded, zero overflow; 227 repeat/reuse
  groups total, top 12 reported by count. Repeat digest groups for
  `JSON.stringify` include repeated conversation/request snapshots; marker
  counts show generated code and end/prompt markers enter those snapshots.

## Why the other operations are not the nomination

- **`JSON.stringify`** dominates (735 births, 107 MB, all `app.js`, 448 repeat
  hits, 39 consumed by `JSON.parse`, high retention with generated markers),
  but full JSON semantics include getters, `toJSON`, replacers, cycles,
  BigInt/undefined/Symbol handling, key order and escaping. A narrow native
  path cannot be called safe without object-shape/effect proofs, so it is
  rejected for this stage.
- **`Array.prototype.join`** is large and retained (595 births, 34 MB,
  `app.js` only, 77 generated-code marker outputs), but element coercion,
  holes, sparse arrays, accessors, proxies and array-like receivers were not
  instrumented; safe substitution is not established.
- **`String.prototype.slice`** is semantically the same narrow UTF-16 class as
  substring and has a high-retention/marker signal, but only 18 large births
  (482 KB) with two runtime-loader births and variable counts between probes;
  substring is much more heavily measured (135 births, 10.6 MB, 100% app).
- **`Buffer.prototype.toString`** had zero large outputs (18 small calls);
  it is not measured as a large-string birth here.
- **`TextDecoder.prototype.decode`** had one 9.9 MB large output from runtime
  module loading (0 `app.js` callers), and its encoding/streaming semantics
  are not a narrow app string birth.
- **`JSON.parse` and `String.prototype.split`** contribute no large primitive
  string outputs in this workload; `JSON.parse` is a large-string consumer and
  movement sink for `JSON.stringify`, and split produced no large elements.

If retained-history memory is the only acceptable target, **abstain**: the
measured high-retention births are in `JSON.stringify`/`Array.join` (not safely
substitutable from this evidence), whereas the safe pure operation
(`substring`) shows low retention and produces ephemeral transitional strings.
No native substitution was implemented here.

## Files and commands

- `boundaries_preload.cjs` — diagnostic preload (11 transparent wrappers,
  reentrancy-safe bounded metadata, exit-only sanitized report).
- `run_boundaries.py` — PTY runner reusing `pty_engine24.py`, verified
  package/engine, attribution/timing modes, sanitized output writer.
- `tests/test_boundaries.py` — namespace-isolated tests: transparent fixture
  baseline-vs-preload stdout equality, secret/content absence, threshold and
  caller classification, digest repeats, marker detection, byte movement,
  error/edge semantics, inert-loader/child gating, net policy check, a 1-turn
  live integration run, and structural checks of stored reports plus the
  pinned upstream hash.
- `results/boundaries_attribution.json` — stored attribution report.
- `results/boundaries_timing.json` — stored separate timing report.

Run from this directory:

```sh
python3 run_boundaries.py --mode attribution --turns 20 --lines 1000 \
  --settle 0.02 --checkpoint-every 5 \
  --output results/boundaries_attribution.json
python3 run_boundaries.py --mode timing --turns 20 --lines 1000 \
  --settle 0.02 --checkpoint-every 5 \
  --output results/boundaries_timing.json
PYTHONDONTWRITEBYTECODE=1 python3 tests/test_boundaries.py
```

The runner re-execs itself through `unshare -Urn` and requires the pinned
package/engine paths configured at the top of `run_boundaries.py`. Tests take
about 6 seconds and write only disposable fixture/integration files, which are
removed.

## Limitations

- One Linux x86-64 sample against pinned Copilot 1.0.63 npm-loader fallback
  on embedded Node v24.22.1 with a deterministic synthetic loopback provider;
  no production inference, update compatibility, arbitrary workload or real
  tool flow is covered.
- Counts are whole-process totals including startup; the one 9.9 MB runtime
  `TextDecoder` birth is loader/source work, not app inference.
- Wrapping adds overhead to the attribution run and can alter stack traces;
  attribution elapsed is not used for timing.
- Retention potential is only the bounded digest-reuse/repeat + marker signal;
  it is not heap residency or ownership proof, and no content was retained.
- The threshold is UTF-16 code units (16,384), equal to 16 KiB bytes for the
  ASCII synthetic workload; non-ASCII byte sizes differ.
- No actual native substitution or equivalence claim is made; substring is
  nominated for the next isolated boundary experiment or abstention is
  recommended if retained memory is the only goal.
