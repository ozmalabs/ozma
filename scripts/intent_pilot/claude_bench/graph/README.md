# Claude Code mod hook graph census (C2-C3)

This directory is a self-contained census of all `mods/*/hooks/**/*.ts(x)`
sources under `/tmp/opencode/claude-code-bench/mods`.  It is confined to
`claude_bench/graph/`; no upstream mod file is edited and the upstream
checkout remains clean.

## Method

1. **Extraction (Python, Ozagia parser plus verified TS compiler fallback).**
   `census.py` discovers the scoped TypeScript/TSX files, hashes each raw file
   with SHA-256, and parses each file with Ozagia's tree-sitter TypeScript/TSX
   parser (`ozagia.index.js_bindings.parse`) via `ozagia/.venv/bin/python`.
   If the primary tree-sitter parse has errors or raises, the file is passed to
   the separate TypeScript compiler fallback `ts_fallback.js` (Node, using the
   pinned compiler module `/tmp/opencode/claude-bench-tools/node_modules/typescript`,
   TypeScript 5.9.3).  The fallback calls
   `ts.createSourceFile(..., parseDiagnostics)` and rejects any file with
   syntactic diagnostics; otherwise it extracts the same function-region kinds
   and canonical leaf-token streams.  Fallback metadata, both streams and token
   counts were verified to match the primary extractor exactly for all 2,398
   function regions across all 2,636 primary-parseable files.  The 2,398
   function-region inventory is still the same in aggregate: the 254 fallback
   files are 253 `export type *` re-export files and one labeled-tuple type
   alias, all with zero function regions.

   Function regions are nodes with a body: function declarations, generator
   function declarations, function expressions, arrow functions and methods.
   Each region gets two length-prefixed structural token streams: one preserving
   all leaf token text (comments removed; whitespace absent from the syntax
   tree) and one alpha-normalizing `identifier` leaves by first occurrence while
   preserving property/type identifiers and literals.  Parser provenance is
   recorded per file and per function as `tree-sitter` or
   `typescript-compiler-fallback`; failed files have `parser: null` and include
   fallback diagnostic counts/lines/codes without source snippets.  No source
   text or canonical token stream is written to disk or included in the report;
   the transformed streams are passed to Rust over stdin only.
2. **Computation (Rust, offline).** The standalone crate
   `claude_bench_graph` (offline dependencies `serde_json` and `sha2`) hashes
   both streams, groups repeated function regions by structural SHA-256, and
   identifies exact-token subgroups.  Because the fallback reproduces the
   primary canonical streams exactly, groups and fingerprints remain comparable
   across both parsers.  It emits conservative, review-only
   copy/ownership opportunities only when a repeated exact-token subgroup:
   - has at least 16 tokens and spans at least 2 lines;
   - spans at least 2 distinct files;
   - does not touch a policy mod.
   It also computes per-file manifests, per-mod manifests, the function
   fingerprint manifest, coverage summaries, and timing evidence.

## Policy mods

`sec-default`, `hipaa-default` and `privacy` are treated as **read-only
inventory**: their files and functions are parsed, counted and grouped, and
representative repeated regions are retained in `policy_inventory`, but no
copy/ownership opportunity is emitted for any group or exact subgroup touching
one of them.  The report marks their per-mod coverage rows with
`policy_read_only: true` and `inventory_only: true`.

## Report fields (`report.json`)

- `coverage`: discovered/attempted/parsed/parse-failed/skipped files, bytes,
  functions per mod and per kind, coverage fractions, `parsed_by_parser`
  (`tree-sitter` vs `typescript-compiler-fallback`), and policy flags.
- `skipped` and `parse_failures`: per-file reasons and checksums.  Current
  report has 0 parse failures; the 254 former failures are resolved by the
  verified TypeScript compiler fallback.  If both parsers fail (negative
  control), a parse-failure record retains tree-sitter error lines/types and
  adds `fallback_attempted`, `fallback_reason`, and fallback diagnostic
  counts/lines/codes without source snippets.  No files were skipped by
  budget/encoding.
- `repeated_regions`: grouping thresholds, matching statistics, and up to 20
  representative groups (capped occurrences per group) with checksums, parser
  provenance and source locations (path, line/byte span, name, kind).
- `opportunities`: conservative candidates plus `suppressed_policy_groups`;
  occurrence records include parser provenance.
- `policy_inventory`: policy-mod counts, touched repeated groups, and
  representative inventory-only groups.
- `timing`: discovery, tree-sitter extraction, TypeScript fallback parse,
  Rust compute phases, invocation wall time, and total before report write.
- `checksums`: raw source file manifest SHA-256, per-mod manifest SHA-256,
  function fingerprint manifest SHA-256, extractor/binary/fallback-script/tool
  source hashes.
- `extractor`: primary parser and tree-sitter versions, plus verified fallback
  script name/SHA-256, TypeScript compiler path/version, and checksum
  provenance for `ts_fallback.js`.
- `files`: complete per-file raw SHA-256, byte count, status, parser provenance
  (`tree-sitter` or `typescript-compiler-fallback`, `null` otherwise) and
  function count evidence for all 2890 discovered files.

## Current summary

Recorded in `report.json`: 2890 discovered files (1298684 bytes), 2890 parsed
(2636 by tree-sitter + 254 by TypeScript compiler fallback), 0 parse failures,
0 skipped, 2398 function regions, 109 repeated structural groups (70
exact-token groups; 11 substantial groups), 3 review-only opportunities, and no
opportunities touching policy mods.  The conservative opportunities are:

| Opportunity | Scope | Tokens/lines | Representative |
|---|---|---:|---|
| `isRecord` | cross-mod (`diff`, `telemetry`) | 33 / 2 | `diff/hooks/is-record/is-record.ts:7-8` |
| anonymous predicate | same-mod (`diff`, owner candidate `diff/hooks`) | 22 / 2 | `diff/hooks/pane-state/partition-of.ts:22-23` |
| `messageOf` | cross-mod (`diff`, `telemetry`) | 18 / 2 | `diff/hooks/message-of/message-of.ts:8-9` |

## Reproduce and check

From the workspace root:

```sh
cd ozma/scripts/intent_pilot/claude_bench/graph
cargo test --offline
cargo build --release --offline
cd ${WORKSPACE}
ozagia/.venv/bin/python ozma/scripts/intent_pilot/claude_bench/graph/census.py
ozagia/.venv/bin/python ozma/scripts/intent_pilot/claude_bench/graph/check.py
ozagia/.venv/bin/python -m unittest discover -s ozma/scripts/intent_pilot/claude_bench/graph -p 'test_fallback.py' -v
```

`census.py` accepts `--source`, `--output`, `--binary`, `--fallback-script`,
`--typescript` and `--node`; defaults use `/tmp/opencode/claude-code-bench/mods`,
`/tmp/opencode/claude-bench-tools/node_modules/typescript` and `node`.
`check.py` reads the report, re-hashes every source file in read-only mode,
verifies manifest/per-mod/fallback checksums, coverage/status identities,
parser provenance per file/occurrence and `parsed_by_parser`, representative
group occurrence counts, opportunity thresholds and policy exclusions, rejects
source-like keys in the report, and requires fallback attempt evidence on any
parse failure.  `test_fallback.py` passes 4 tests (about 2 s):
- grammar-unsupported TS/TSX acceptance, exact vs structural stream semantics,
  identifier alpha-normalization and property/type preservation;
- negative controls rejecting invalid TypeScript with parse diagnostics;
- exact cross-parser equivalence with tree-sitter on all 2,636 parseable files
  (2,398 function regions, exact region metadata and both canonical streams);
- end-to-end temporary-source census/check integration with a fallback-resolved
  file, a tree-sitter peer (grouped as a cross-parser opportunity), parser
  provenance, and a syntax-error negative control rejected by both parsers.

No upstream mod file is edited; `/tmp/opencode/claude-code-bench` remains
clean.  The fallback script is independent and only runs when tree-sitter
fails; it never rewrites source, and all output transformations remain
in-memory until Rust emits the source-free report.
