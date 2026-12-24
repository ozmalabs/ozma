# Ozma JS selection (J5 preparatory selector)

Standalone Rust workspace (`[workspace]`, crate `ozma-selection`) with the
`ozma-run` selector binary, the `ozma-graph` record builder, and an offline
Ozagia extraction script. This is the opt-in selection/qualification layer for
one pinned application entry: `@github/copilot@0.0.369` `index.js`
(SHA-256 `8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf`).
It does not modify application files and does not run the real application in
its own tests.

The graph is a compact reviewed API-only syntax record for the joint
`path.basename` / `path.dirname` policy, `posix-path-v1`. Selection is
deliberately conservative: an unsupported, changed or disabled entry stays on
the specified host without preload. This crate contains no production
enablement or compatibility claim.

## Layout

- `Cargo.toml`, `Cargo.lock` — standalone workspace crate; `ozma-run` and
  `ozma-graph` binaries
- `graph.json` — checked-in compact reviewed graph record embedded at compile
  time in `ozma-run` (`include_bytes!`)
- `extract.py` — read-only Ozagia `ozagia.index.js_bindings.parse` extraction
  plus Rust `ozma-graph` record generation
- `src/lib.rs` — graph schema/pin validation, graph aggregation, selection
  qualification
- `src/main.rs` — `ozma-run` CLI, qualification/fallback `exec` behavior,
  stats line
- `src/bin/ozma_graph.rs` — facts-on-stdin to graph-record builder
- `tests/selector_cli.rs` — mock-host selector tests, including negative
  controls
- `tests/negative_extract.py` — altered-entry / unsupported-package negative
  controls for extraction
- `tests/fixtures/` — mock host (`mock_host.py`), mock preload and mock addon
  placeholder used only by tests
- `repro/run.sh` — build, extraction check, negative controls, tests, clippy,
  rustfmt check

## Graph record and Ozagia extraction

Run with Ozagia's virtual-environment interpreter from the ozma checkout root:

```sh
ozagia/.venv/bin/python \
  ozma/scripts/intent_pilot/js_runner/selection/extract.py --check --output \
  ozma/scripts/intent_pilot/js_runner/selection/graph.json
```

To regenerate after a reviewed source change (only the pinned
`@github/copilot@0.0.369` entry is accepted):

```sh
cd ozma/scripts/intent_pilot/js_runner/selection
cargo build --release --offline --locked
/applications/data/projects/ozmadev/ozagia/.venv/bin/python extract.py \
  --entry /tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot/index.js \
  --builder target/release/ozma-graph --output graph.json
# Update PINNED_GRAPH_SHA256 in src/lib.rs to the printed digest, then rebuild.
```

`extract.py` reads the entry and its sibling `package.json` read-only, checks
the exact package/version/entry SHA-256 pin, parses with
`ozagia.index.js_bindings.parse`, and sends only bounded syntax facts to the
Rust `ozma-graph` builder. No source text or snippets are retained. The record
contains paths, hashes, line numbers, specifiers, import-binding identifiers
and call syntax classes only.

Only import/call subtrees with **no ERROR or missing node in the node or any
ancestor** contribute evidence. The pinned minified entry has 6 parser ERROR
nodes, so the record explicitly sets `whole_file_eligible: false` (top-level
and under `parse`) and `parse.clean_evidence_only: true`. It is an independent
experimental API-only binding, not whole-file placement eligibility.

Recorded facts for the unchanged entry:

- 86 `path`/`node:path` static ESM import statements (59 `path`, 27
  `node:path`), all error-free; 71 basename/dirname/posix/win32 import bindings
  (43 default, 12 namespace, 9 `dirname`, 3 `basename`, 2 `posix`, 2 `win32`)
- `basename`: 13 error-free path-bound call sites (3 direct alias, 8 default/
  namespace member, 2 posix/win32 member), all one-argument; 12 unresolved
  member calls counted separately and not attributed to path/node:path
- `dirname`: 34 error-free path-bound call sites (13 direct alias, 19 default/
  namespace member, 2 posix/win32 member), all one-argument; 21 unresolved
  member calls counted separately and not attributed to path/node:path
- `calls.required_operations: ["basename", "dirname"]` and
  `calls.error_free_only: true`; both operations must have non-zero error-free
  path-bound evidence or the graph is rejected

The validator requires both `basename` and `dirname` qualifying evidence,
count formulas, safe paths/identifiers, bounded strings, and rejects
snippet-like keys. `PINNED_ENTRY_SHA256` and `PINNED_GRAPH_SHA256` in
`src/lib.rs` pin both the entry digest and the exact checked-in graph bytes.
The graph builder also refuses any package/entry pin other than the reviewed
one. Any altered graph record fails validation instead of silently
authorizing another entry; there is no runtime graph-file override.

Limits: import bindings are syntactic evidence without scope/shadow
resolution; unresolved member calls are not attributed to `path`/`node:path`;
the graph covers static ESM import/call syntax and does not resolve bundled
CommonJS require wrappers or dynamic loads; graph hashes authenticate the
pinned entry bytes only and establish neither runtime call counts nor full
application compatibility, native execution or memory savings. An external
independent runtime probe reported `dirname` direct calls during `--help`
(`basename` zero); this graph does not reproduce that runtime count and only
provides the required static error-free evidence for the joint policy.

## Build and run

```sh
cd ozma/scripts/intent_pilot/js_runner/selection
cargo build --release --offline --locked
# Real host example once the sibling host/preload/addon are available:
# target/release/ozma-run --host ../host/target/release/ozma-js \
#   --preload /abs/path/preload.js --addon /abs/path/addon.so \
#   [--stats] [--disable] [--low-memory] /tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot/index.js [ARGS...]
```

CLI:

```
ozma-run --host ABS --preload ABS --addon ABS [--stats] [--disable] [--low-memory] ENTRY [ARGS...]
```

Options are parsed only before `ENTRY`; use `--` before an entry beginning
with `--`. Arguments after `ENTRY` are passed through unchanged. `--stats`,
`--disable`, and `--low-memory` are selector options:

- Selection qualifies only if the embedded graph matches its compile-time
  digest and schema/policy pins, the entry resolves to a regular file whose
  SHA-256 and size match the pinned graph, graph files match on disk, the
  preload and addon arguments are absolute canonicalizable regular files, and
  dispatch policy is `posix-path-v1` (unless `--disable`).
- **Selected** execs the specified host (`NOT node`) with:
  `HOST [--optimize-for-size] --require PRELOAD ABS_ENTRY ARGS...` and sets
  `OZMA_JS_ENTRY=<canonical entry>`, `OZMA_JS_DISPATCH=posix-path-v1`,
  `OZMA_JS_ADDON=<canonical addon>`. With `--stats`, it sets
  `OZMA_JS_STATS=1` and forwards diagnostic `OZMA_JS_ATTRIBUTION=1` **only**
  when the incoming environment explicitly had `OZMA_JS_ATTRIBUTION=1`;
  otherwise `OZMA_JS_ATTRIBUTION` is removed. Without `--stats`, both
  `OZMA_JS_STATS` and `OZMA_JS_ATTRIBUTION` are removed.
- **Fallback** executes the same specified host with the original `ENTRY` and
  `ARGS`, never adds `--require`/preload, and clears `OZMA_JS_ENTRY`,
  `OZMA_JS_DISPATCH`, `OZMA_JS_ADDON`, `OZMA_JS_STATS`, and
  `OZMA_JS_ATTRIBUTION` from the child environment. It never retries.
- `--disable` turns off native dispatch selection only; it does not disable
  the independent `--low-memory` option. With `--low-memory`, a matched pinned
  entry passes `--optimize-for-size` to the host before `--require` (selected)
  or before `ENTRY` (fallback, including `--disable` or dispatch-file
  fallback). Unrecognized, missing or hash-mismatched entries never receive
  `--optimize-for-size`. This V8 flag is independent of preload dispatch; no
  memory-reduction claim is made by this selector.
- With `--stats`, one stderr line is printed:
  `OZMA_JS_SELECTION {"selected":bool,"reason":"..."}`. The JSON shape stays
  `{selected, reason}` regardless of dispatch/disable/low-memory. Reasons:
  `selected`, `disabled`, `entry_invalid`, `entry_sha256_mismatch`,
  `files_invalid`, `policy_invalid`, `graph_invalid`, `invalid_arguments`
  (the latter exits 2 and is not an exec fallback).

## Tests, negative controls and repro

```sh
cd ozma/scripts/intent_pilot/js_runner/selection
./repro/run.sh
```

`tests/selector_cli.rs` uses only the mock host/preload/addon fixtures (never
real Node.js or the sibling host) and checks:

- selected argv/env rewrite, canonical entry/addon, dispatch
  `posix-path-v1`, stats key only under `--stats`, diagnostic attribution
  forwarded only when incoming `OZMA_JS_ATTRIBUTION=1` and `--stats` (removed
  for non-`1`, missing, or no-stats invocations)
- `--disable` fallback: no `--require`, original entry/args, all five
  `OZMA_JS_*` keys cleared even when ambient values were set
- negative controls: missing entry, altered entry SHA-256, missing addon,
  relative preload, unrecognized entry under `--low-memory`, specified host
  is executed rather than `node`, host exit code propagated without retry,
  invalid arguments stats shape
- `--low-memory`: `--optimize-for-size` before `--require`/entry only for a
  matched pinned application, independent of `--disable`, omitted for
  unrecognized/missing entry, passed as an application arg when placed after
  `ENTRY`

`tests/negative_extract.py` verifies the checked-in graph matches extraction
and that an altered entry or unsupported package version cannot produce a
graph. Rust unit tests additionally verify altered graph bytes/semantics are
rejected and that removing `dirname` evidence invalidates the graph. Mock
fixtures are placeholders only; the real addon/preload are built separately
and are not required for these tests.
