# Copilot JS application static graph (J1/J2)

Static, offline, read-only graph and conservative placement eligibility for the
pinned `@github/copilot` **0.0.369** JavaScript application at
`/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot`.

All work is confined to this directory. The application is never executed or
modified, and no source text or snippet is written into `report.json`. Only
paths, SHA-256 digests, byte sizes, counts, module specifiers and identifier/API
names are retained.

## Method

1. **Discovery and hashing (Python, read-only).** `extract.py` runs under
   `ozagia/.venv/bin/python`. It discovers every `.js`/`.mjs`/`.cjs` file under
   the package (including vendored JS under nested `node_modules`), reads each
   file once, records exact byte size, line count and SHA-256, and inventories
   `.node`/`.wasm`/platform binaries by path and size.
2. **Parsing (Ozagia binding only).** Each JS file is parsed with
   `ozagia.index.js_bindings.parse` (tree-sitter TypeScript TSX grammar).
   `.mjs` and `.cjs` use the same grammar via a `.js` parser suffix because
   `tag_languages.language_for` only registers JS-family suffixes; this is
   recorded as `suffix_fallback` and per file as `parser_suffix_used`.
   Parser exceptions, invalid UTF-8, `ERROR`/missing nodes and node counts are
   recorded without source snippets. Tree error locations contain only line
   span, parent node type and child node-type names.
3. **Fact extraction (Python).** For each file, syntax facts are extracted with
   a bounded AST walk: static ESM imports/exports, literal `require()` calls,
   the bundle's local `require` shim alias (detected from its
   `require.apply` wrapper), literal and non-literal dynamic `import()`,
   non-literal requires, Node/runtime global identifier counts, worker
   constructors/API references, and filtered path/token boundary literals.
4. **Aggregation (Rust, offline).** `src/lib.rs` (crate `copilot_js_graph`,
   offline deps `serde_json`/`sha2`) receives the facts over stdin, resolves
   relative and bare package specifiers against discovered files and package
   directories, computes reachable JS closures and cycles, aggregates the
   inventory, and applies the conservative placement rules below. It emits the
   report on stdout; `extract.py` writes `report.json`.

## Verified inputs and coverage

| Metric | Value |
| --- | ---: |
| Package | `@github/copilot` 0.0.369 (`package.json` SHA-256 `579f87d5e46a88c789d3919968eba0c683aad120a8acb002e870519a19eb3f20`, 984 bytes) |
| JS files discovered / attempted | 16 / 16 |
| JS bytes / lines | 25,286,481 / 13,205 |
| Parsed trees returned | 16 (14 `.js` + 2 `.mjs`) |
| Parse exceptions / invalid UTF-8 | 0 / 0 |
| Trees with `ERROR`/missing nodes | 2 files (11 ERROR nodes, 0 missing) |
| Clean trees | 14 |
| Empty JS stubs | 2 (`clipboard/index.js`, `sharp/index.js`, 0 bytes each) |
| AST nodes total / named | 6,810,027 / 3,793,805 |
| JS file manifest SHA-256 | `07353df9858d16b7f661460ed804083e51bdd6870e4e2770071114d36b714c16` |

The two tree-error files are the main bundle `index.js` (6 ERROR nodes, lines
260, 683 ×3, 1237, 2883) and `sdk/index.js` (5 ERROR nodes, lines 308, 907 ×3,
1492). Both are counted as parsed trees with `has_error: true` and marked
`parse_errors`; they are not parse exceptions. The full per-file hashes and
sizes are in `report.json` `files[]` and pinned in `test_graph.py`.

Key pinned hashes:

| JS file | Bytes | SHA-256 |
| --- | ---: | --- |
| `index.js` | 14,473,730 | `8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf` |
| `sdk/index.js` | 10,303,872 | `3063b6af2aab8435861ae5ddd328761af00a5705fc504432841442e9027b6b5f` |
| `worker/conoutSocketWorker.js` | 1,935 | `150805e5228a6cfe4dca5ebe32008033cf467c71e2d34f3d7d71c669e773ff0d` |

## Inventory

- **Static imports/exports:** 717 static import occurrences across 5 files
  (402 in `index.js`, 311 in `sdk/index.js`, 3 in the worker, 1 in
  `emnapi.esm-bundler.js`); no static re-exports with a source.
- **Requires:** 63 literal `require()` occurrences, 702 literal calls through
  the detected local require shim (`index.js` 444, `sdk/index.js` 256, worker
  2), 1 non-literal direct require, 18 non-literal shim calls.
- **Dynamic imports:** 9 literal calls (6 `index.js`, 3 `sdk/index.js`), 0
  non-literal; all are Node builtins.
- **Resolution occurrence counts:** `node_builtin` 1,426; `relative_js` 2;
  `bare_resolved_js` 2; `addon_boundary` 53; `external_unresolved` 7;
  `relative_unresolved` 1; non-literal 19; `wasm_boundary` 0.
- **Resolved file-to-file edges (4):** `index.js` → clipboard addon loader
  (`@teddyzhu/clipboard`, package-root search); `emnapi/runtime/index.js` →
  both `dist/emnapi.cjs*.js`; `sharp-wasm32.node.js` → `@emnapi/runtime`.
  No cycles.
- **Node APIs:** 38 distinct Node builtins (`fs` 156, `path` 202, `util` 120,
  `stream` 118, `assert` 89, `crypto` 75, `os` 73, `url` 67, `buffer` 60,
  `child_process` 60, `worker_threads` 11, …). Global references include
  `process` 1,614, `Buffer` 656, `require` 99, `Function` 91, `setImmediate`
  67, `fetch` 65, `WebAssembly` 43, `Deno` 38, `eval` 6. 14/16 files use Node
  APIs; the only non-users are the two empty stubs.
- **Worker boundary:** 1 worker entry (`worker/conoutSocketWorker.js`);
  `worker_threads` builtin referenced by 4 files; `Worker` constructors in 3
  files (`index.js`, `sdk/index.js`, `sharp-wasm32.node.js`); both main/sdk
  bundles reference `worker/conoutSocketWorker.js` literally; 12 files carry any
  worker boundary evidence (including 8 emnapi runtime distributions with
  `worker_threads`/`MessageChannel` literal or API markers).
- **Addon / wasm boundary:** 4 files with addon boundary
  (`clipboard` addon loader, `index.js`, `sdk/index.js`, worker); 3 files with
  wasm boundary (`index.js`, `sdk/index.js`, `sharp-wasm32.node.js`); 4 files
  use `createRequire`. 42 non-JS boundary assets are inventoried by path/size:
  22 `.node` native addons, 4 `.wasm`, 4 `.dll`, 6 `.exe`, and 6 external
  binaries (`rg` / `spawn-helper`). Non-JS assets are not hashed; only JS files
  are pinned by hash and size.

## Conservative placement eligibility (`conservative-placement/1`)

A file is eligible only if **all** of the following hold; otherwise every
reason code is recorded and propagated across its reachable resolved JS closure:

- complete parse with `status: ok`, `tree_returned: true`, valid UTF-8, no
  `ERROR`/missing nodes, and non-empty content;
- every literal import/require resolves to a discovered JS file or a Node
  builtin (Node builtins are inventoried and disqualify pure-JS placement);
- no unresolved relative import, no unresolved external package, no dynamic
  `import`/non-literal `require`, no local require shim or `createRequire`;
- no `eval`, `Function` constructor, `process.binding`/`process.dlopen` or
  network calls;
- no Node API dependency (Node builtins or Node globals);
- no worker boundary, addon boundary or wasm boundary evidence.

Reason codes: `parse_errors`, `parse_exception`, `invalid_utf8`, `parse_error`,
`empty_file`, `unresolved_import`, `external_dependency`, `dynamic_import`,
`dynamic_require`, `require_shim`, `create_require`, `node_api_dependency`,
`worker_boundary`, `addon_boundary`, `wasm_boundary`, `eval_call`,
`function_constructor`, `process_loading`, `network_api`, `missing_entry`.

**Current result: 0/16 JS files and 0/3 entries are conservatively eligible.**
The two empty wrapper stubs fail `empty_file`; `index.js` and `sdk/index.js`
fail parse/tree errors, dynamic imports, require shim/createRequire, Node APIs,
worker and addon/wasm boundaries; the clipboard addon loader fails native-addon
and dynamic-require rules; the worker fails worker/addon/require-shim rules; the
sharp wasm binding fails wasm/worker/Node rules; the emnapi distributions fail
Node API/`Function` constructor/worker marker rules. The report still inventories
the required host capabilities (Node builtins/globals) for analysis of a
Node-compatible host.

## Report shape (`report.json`)

Top-level keys: `schema` (`ozma-js-runner.graph/1`), `scope`, `package`,
`summary`, `coverage`, `entries`, `files`, `graph`, `node_api_inventory`,
`boundaries`, `checksums`, `extractor`, `timing`.

- `entries`: package bin, `./sdk` export and `worker/` entries with closure,
  closure bytes/SHA-256, existence, eligibility and reasons.
- `files`: per-file exact `sha256`, `bytes`, `lines`, role, parser/suffix,
  `parse` status/tree counts/error locations, resolved `imports` with counts and
  resolution details, `node_apis`, `effects`, worker/boundary facts,
  `eligibility` (`eligible`, `reasons`, `own_reasons`, `closure`) and entry
  membership.
- `graph`: resolved file edges and cycles; per-file imports carry unresolved,
  external, addon-boundary and non-literal resolutions.
- `node_api_inventory`: aggregated builtins/globals and files using Node APIs.
- `boundaries`: worker summary and addon/wasm assets and files.
- `checksums`: JS source manifest SHA-256 (`path\0sha256\0bytes`), closure
  manifests, tool source manifest, extractor and Rust binary hashes.
- `extractor`: parser/version provenance, Python/tree-sitter versions, suffix
  fallback and tool hashes; `timing`: discovery, extraction, Rust compute and
  wall time.

## Files

| Path | Purpose |
| --- | --- |
| `extract.py` | Offline discovery/hash/Ozagia parse/fact extraction + Rust invocation |
| `Cargo.toml`, `Cargo.lock` | Standalone offline crate (`serde_json`, `sha2`) |
| `src/lib.rs`, `src/main.rs` | Rust resolution, closure/cycle, inventory, eligibility and JSON output |
| `check.py` | Independent stdlib validation against read-only source (hashes, edges, closures, boundaries, eligibility, source-free report) |
| `test_graph.py` | Synthetic end-to-end fixture, validator negative tests and pinned actual-report test |
| `report.json` | Generated compact static report |
| `.gitignore` | Ignores Rust target and Python caches |

## Reproduce and check

From this directory:

```sh
cargo test --offline
cargo build --release --offline
cargo fmt --check
cargo clippy --offline --all-targets -- -D warnings
```

From the workspace root (`/applications/data/projects/ozmadev`):

```sh
ozagia/.venv/bin/python ozma/scripts/intent_pilot/js_runner/graph/extract.py
ozagia/.venv/bin/python ozma/scripts/intent_pilot/js_runner/graph/check.py
ozagia/.venv/bin/python -m unittest discover \
  -s ozma/scripts/intent_pilot/js_runner/graph -p 'test_graph.py' -v
ozagia/.venv/bin/python -m ruff check \
  ozma/scripts/intent_pilot/js_runner/graph
```

Extraction takes about 17 s locally, dominated by Python AST traversal of the
14.5 MB and 10.3 MB bundles; Rust aggregation takes under 5 ms.

## Limits

- Analysis is static and offline only; no app code is executed, imported by a
  JS runtime, or modified, and no source is copied into the report.
- Tree `ERROR` nodes are the tree-sitter TSX grammar's diagnosis of these
  bundles; they are reported conservatively as parse errors and are not proof
  that Node itself rejects the files.
- Static resolution approximates the package-root `createRequire` routing
  (`package_root_search` scope) and treats bare packages as unresolved unless a
  discovered JS entry exists; runtime conditions, dynamic values and optional
  dependency installation are not evaluated.
- Only JS file hashes/sizes are pinned; non-JS boundary assets are inventoried
  by path and byte size without loading or hashing them.
- No claim is made about runtime placement, performance, memory, or whether a
  Node-compatible host can satisfy the inventoried API requirements.
