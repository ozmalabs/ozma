# J12 CPU-profile hotspot structure (static, read-only)

This directory resolves the most frequent `app_bundle` CPU-profile source
positions from the completed J12 profiling report against the pinned read-only
Copilot 1.0.63 `app.js` payload. It parses with Ozagia
`ozagia.index.js_bindings.parse`, corrects UTF-16 columns and CDP zero-based
line numbering, and sends bounded structural facts to a standalone Rust
aggregator. It writes only aggregate coordinates, node-kind counts, fixed API
labels, numeric counts and hashes.

No source snippets, identifier names, prompts, credentials, stack traces or
user content are copied into the facts or report. No application, loader,
host, runtime policy or sibling file was changed, and no live run was needed or
performed. The only report fields used are the CPU-profile source positions;
GC subtype labels are intentionally ignored.

## Result

**Decision: abstain.** The dominant position `4948:7539` maps to region
`function_expression:4948:7531:4948:8495` (964 UTF-8 bytes, 539 syntax nodes,
307 named). It carries 16,073 combined CPU-profile samples across the two
report arms (8,342 default and 7,731 `--optimize-for-size`), with all 38
resolved positions and 38 primary regions clean and structurally complete.

| Dominant region observation | Count |
| --- | ---: |
| Named syntax nodes / total syntax nodes | 307 / 539 |
| Loops (`for_statement` 2, `for_in_statement` 2) | 4 |
| Allocation syntax nodes (root function excluded; object literal) | 1 |
| Nested functions | 0 |
| Builtin/API operations (`Array`, `Object.freeze`, `console.warn`) | 3 |
| Call expressions (identifier / member callee) | 13 (10 / 3) |
| Member / computed subscript expressions | 18 / 8 |
| Dynamic boundaries | 26 |
| — `arguments` references | 4 |
| — assignments | 11 |
| — computed member access | 8 |
| — update expressions | 3 |

The region is a generic element-construction expression with dynamic arity
(loop over `arguments`), a fresh object literal, mutable property assignments,
computed accesses and calls that can invoke native/user code. It is not a
pure, allocation-free or loop-free region. This directory is strictly
diagnostic: no exact existing graph-pattern catalog or Rust catalog verifier is
available, and no exhaustive pattern search was performed. The existing
sibling graph artifacts encode pinned path import/call and placement
eligibility syntax, not an exact runtime-reuse catalog for this region. The
exact-pattern match is therefore unevaluated and false rather than a failed
search result, and the structural purity gates also fail.

The Rust decision gates are:

| Gate | Result |
| --- | --- |
| Exact existing graph pattern catalog available | false |
| Exact existing graph pattern exhaustive search performed | false |
| Exact existing graph pattern match (not evaluated) | false |
| Region clean | true |
| Region evidence complete | true |
| No loops | false |
| No allocations | false |
| No dynamic boundaries | false |
| No nested functions | true |
| Bounded region bytes (<= 4096) | true |

Abstain reasons: `exact_existing_graph_pattern_catalog_unavailable`,
`exact_existing_graph_pattern_exhaustive_search_not_performed`,
`exact_existing_graph_pattern_match_not_evaluated`, `loops_present`,
`allocations_present`, `dynamic_boundaries_present`. CPU-profile samples count
function-start positions, not duration, allocated bytes, retained bytes,
lifetime or aliasing; they cannot authorize runtime reuse. The report records
`application_changed=false`, `replacement_implemented=false` and
`runtime_reuse_authorized=false`.

The Rust validator rejects any facts claiming an available pattern catalog,
a catalog verifier, exhaustive search, or supplied catalog data. It also
rejects any nonempty `matched_pattern_ids`, regardless of the
`exact_existing_graph_patterns_supplied` value, until a Rust catalog verifier
exists. Negative tests cover fabricated IDs for both supplied states plus
unsupported catalog status/verifier/search claims. The stored decision labels
the catalog unavailable and every search/scope flag explicitly false.

## Inputs and position mapping

- Report input: `../profiling/results/j12_profiling_report.json`, schema
  `ozma-js-j12-profiling-report/1`, snapshot SHA-256
  `ae7a58f46613cc1f0363fb4178b0c991375761590966364fec03c7d554cbe333`.
- Source input: pinned `app.js` payload, SHA-256
  `4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03`,
  9,904,363 bytes, 7,964 lines. Both are verified against the reviewed pins
  before extraction; the payload is read-only.
- Only `arms.loader_default.cpu_profile.app_source_positions` and
  `arms.loader_optimize.cpu_profile.app_source_positions` contribute source
  positions and sample counts. The report can carry a `gc` section; no field
  from it is read or copied. `gc_subtype_labels_ignored=true` and
  `gc_subtype_label_fields_used=0` are recorded in the output method.
- The profiling preload stores CDP `lineNumber + 1` and `columnNumber + 1`.
  Resolution therefore uses `raw_line = report_line - 1` (CDP line 0-based) and
  `raw_column = report_column - 1` (CDP column 0-based, in UTF-16 code units).
  The column is walked in UTF-16 units: BMP characters count 1 unit, astral
  characters count 2 units (surrogate pair), and the resolved prefix is then
  encoded as UTF-8 to obtain the tree-sitter byte offset. Columns inside a
  surrogate pair, beyond the line, on CRLF endings, or on invalid UTF-8 are
  handled and tested explicitly.
- Ozagia `ozagia.index.js_bindings.parse` parses the payload with suffix
  `.js`. The whole-file parse reports `root_has_error=true`, 4 `ERROR` nodes
  and 0 missing nodes; only positions/regions with clean subtrees contribute
  structural facts. All 38 resolved positions are clean and complete.
- The top reported positions happen to be on ASCII lines, so their recorded
  `utf16_byte_delta` is 0. Multi-byte correction is exercised by injected
  controls containing BMP `é`/`中` and astral `😀` plus CRLF line endings, and
  by verifying first-line/second-line byte offsets and surrogate-pair failures.

## Rust aggregation and structural definitions

`src/lib.rs` validates the facts schema/pins and all counts, then aggregates by
position and region identity:

- **Structural node kinds**: named tree-sitter grammar node counts
  (`node_kinds`), named/unnamed/total totals, and region bytes. Names of source
  bindings, properties or literals are never included.
- **Enclosing region identities**: coordinate-only identities of the form
  `kind:start_line:start_column:end_line:end_column`, in report-style 1-based
  lines and UTF-16 columns. Every hotspot includes its primary region and
  enclosing chain; region facts include outer identities, and the aggregate
  `enclosing_region_identity_presence` counts position and sample presence.
- **Builtin operations**: only fixed allowlisted API labels are emitted:
  direct global calls (for example `Array`, `Object`, `String`), allowlisted
  global member calls (for example `Object.freeze`, `JSON.stringify`,
  `Math.max`, `console.warn`) and allowlisted constructor labels (for example
  `new:TypeError`). Unknown properties are not copied.
- **Loop counts**: `for_statement`, `for_in_statement`, `while_statement` and
  `do_statement` counts plus maximum nesting.
- **Allocations**: syntactically allocation-like nodes inside a region,
  excluding the region root function node: `object`, `array`, `new_expression`,
  nested function expressions/arrows/generators, template strings, regex
  literals and class literals; `nested_function_count` is reported separately.
- **Dynamic boundaries**: fixed categories for `arguments` references,
  `eval` calls, `Function` constructors, direct/non-literal `require`,
  dynamic `import`, computed member access, spread elements, template
  substitutions, assignments/augmented assignments/updates, try/catch/finally,
  await/yield, delete/throw, computed property names, optional chains and
  accessor definitions.

The Rust binary validates input facts and sanitizes final evidence. It emits
`results/hotspots.json` (`ozma-js-j12-hotspots-report/1`) with all 38
positions, their structural primary regions, ranked sample totals, region
structural aggregates, enclosing-identity presence, and the decision object.
Because enclosing regions can nest, cross-region sums are explicitly labeled
non-disjoint.

Top reported positions by combined CPU-profile samples:

| Rank | Position | Default / optimize samples | Named node kind | Primary region identity |
| ---: | --- | ---: | --- | --- |
| 1 | `4948:7539` | 8,342 / 7,731 | `formal_parameters` | `function_expression:4948:7531:4948:8495` |
| 2 | `4968:47651` | 459 / 7,013 | `formal_parameters` | `function_expression:4968:47643:4968:47818` |
| 3 | `5317:12981` | 1,141 / 2,015 | `formal_parameters` | `function_declaration:5317:12969:5317:13447` |
| 4 | `5288:1785` | 1,499 / 1,656 | `formal_parameters` | `function_declaration:5288:1773:5288:1902` |
| 5 | `5318:462` | 372 / 1,894 | `formal_parameters` | `method_definition:5318:459:5320:36` |

## Files and reproduction

| Path | Purpose |
| --- | --- |
| `extract.py` | Read-only report/app loader, CDP/UTF-16 position mapper, bounded `js_bindings.parse` structural fact extractor, Rust invocation, sanitization and atomic writer |
| `src/lib.rs`, `src/main.rs` | Rust validation, sample-weighted position/region aggregation, structural/builtin/loop/allocation/dynamic totals, decision gates, sanitizer and CLI |
| `Cargo.toml`, `Cargo.lock` | Standalone offline crate (`serde_json` only) |
| `tests/test_hotspots.py` | 11 Python tests including multi-byte UTF-16/CRLF controls, surrogate-pair fail-closed checks, AST region resolution, GC-label independence, sanitization, stored-report checks and negative catalog/fabricated-ID rejection |
| `results/hotspots.json` | Sanitized aggregate evidence from the completed report and pinned payload |
| `results/tests.txt` | Rust and Python test output (7 Rust unit tests and 11 Python tests) |

From this directory:

```sh
cargo build --release --offline --locked
/applications/data/projects/ozmadev/ozagia/.venv/bin/python extract.py \
  --output results/hotspots.json
cargo test --offline --locked
/applications/data/projects/ozmadev/ozagia/.venv/bin/python tests/test_hotspots.py
```

## Limits

- Static analysis only; no JavaScript application code was executed, modified
  or copied, and no provider/account/workload run was performed here.
- CPU-profile sample counts are function-start attributions from one completed
  32-turn synthetic pair; they are not durations, allocation counts, retained
  byte measurements or causal proof.
- Structural regions are primary enclosing function-like regions; named
  regions exclude identifier names so identities are coordinate and kind
  based, not symbol names.
- Exact existing graph-pattern matching is a conservative gate whose catalog
  is unavailable and whose search was not performed. Unsupported catalog
  claims and nonempty fabricated IDs are rejected by the validator. With no
  catalog verifier and with loops, allocations and dynamic boundaries present,
  the required result is abstention rather than a replacement or optimization.
