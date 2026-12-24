# Discord web asset graph and feature census (R2–R3)

Static, offline analysis of Discord's public web client assets. Python only verifies hashes, parses
with Ozagia's tree-sitter binding and emits observation records; all aggregation, structural grouping
and the mechanism feature census are performed by the dependency-free Rust crate in `crate/`.

## Artifacts

- `extract.py` — manifest/app.html verification, tree-sitter parse, TSV observation writer, invokes crate.
- `crate/` — offline Rust crate (`discord-graph`, std-only, no dependencies; `Cargo.lock` committed).
  `src/lib.rs` holds parsing/analysis/JSON rendering and 5 unit tests; `src/main.rs` is the CLI.
- `test_graph_extract.py` — Python tests for verification, shape hashing, token census, parser failures.
- `results/graph_report.json` — final report (counts, shape previews, feature census, verification meta).
- Intermediate TSV (`records.tsv`) is written to `/tmp/opencode/discord-graph-records.tsv` and is not
  kept in the repo.

## Verified inputs

- JS assets: `/tmp/opencode/discord-web/assets` — **312 files, 18,714,127 bytes**.
- Manifest: `/tmp/opencode/discord-web/manifest.json` — **312/312** URLs verified by SHA-256 and byte
  size, **0 mismatches**, 0 extra local JS files.
- `app.html`: `/tmp/opencode/discord-bench/app.html` — 67,457 bytes, sha256
  `448babbd05799da458dd23fcc37220c8fd6b93511825629e00a5aa2e4dab2ed4`, matching `manifest.html_sha256`.
- `app.html` references 590 unique `/assets/*` URLs; 312 are present (all `.js`), 278 are missing
  (`.css` 276, `.ico` 1, `.png` 1). This explains why the desktop offline-mirror probe could not
  paint the login UI from the JS download alone.
- Parser: `ozagia.index.js_bindings.parse` (tree-sitter TypeScript grammar) via
  `python`.

## Parse and region results

| Metric | Count |
| --- | ---: |
| JS files | 312 |
| JS bytes | 18,714,127 |
| Parsed OK (tree returned) | 312 |
| Parse failures / exceptions | 0 |
| Trees containing ERROR / missing nodes | 5 (706 ERROR nodes, 6 missing nodes) |
| Total tree nodes | 10,072,948 |
| Named nodes | 5,767,375 |
| Function regions | 96,743 |
| Class regions | 2,124 |
| Total regions | 98,867 |

Region breakdown by node type: `arrow_function` 34,911; `method_definition` 26,520;
`function_expression` 22,906; `function_declaration` 12,394; `class_declaration` 1,859; `class`
(expression) 265; `generator_function` 11; `generator_function_declaration` 1.

The 5 trees with error nodes are `177099.ca54d75352ec61eb.js`, `263884.93302bf38e0dc10f.js`,
`274388.c42b14434a93c69a.js`, `646811.494a3d0d06c729bf.js`, `web.c1abb343fd4e9e5d.js`; they are
counted as parsed (trees returned) and flagged separately from parse exceptions.

## Structural grouping

Regions are grouped by `(kind, region_type, sha256[:16] of pre-order named node-type sequence)`.
The shape includes node type names only — never identifier values or source text.

- Distinct structural group keys: **59,393**
- Repeated groups (count ≥ 2): **5,691**, covering **45,165** regions (45.7%)
- Top 20 representative repeated groups are listed in `results/graph_report.json`.

Leading repeated groups (rank, type, count, shape hash, nodes):

| Rank | Type | Count | Shape hash | Shape nodes | Distinct files | Shape preview (node types only) |
| ---: | --- | ---: | --- | ---: | ---: | --- |
| 1 | `method_definition` | 4,009 | `47d03479de29b2b3` | 21 | 1 | `method_definition number formal_parameters required_parameter identifier statement_block …` |
| 2 | `arrow_function` | 2,796 | `cfa24856bacbcd47` | 6 | 13 | `arrow_function formal_parameters identifier` |
| 3 | `arrow_function` | 1,835 | `224d130b1220fcaf` | 37 | 1 | `arrow_function formal_parameters call_expression member_expression call_expression …` |
| 4 | `method_definition` | 960 | `087d66328b678675` | 12 | 6 | `method_definition property_identifier formal_parameters statement_block return_statement identifier` |
| 5 | `arrow_function` | 774 | `dc105ef0f8dd11ae` | 9 | 8 | `arrow_function formal_parameters member_expression identifier property_identifier` |
| 6 | `arrow_function` | 675 | `bff5b5fae74933f7` | 7 | 5 | `arrow_function identifier member_expression identifier property_identifier` |
| 7 | `arrow_function` | 458 | `66fc775d0b7f2d25` | 23 | 1 | `arrow_function formal_parameters call_expression member_expression member_expression …` |
| 8 | `arrow_function` | 442 | `de26e83a37f9257f` | 16 | 1 | `arrow_function formal_parameters call_expression member_expression member_expression …` |

## Feature census (syntax evidence, no source snippets)

Exact token counts over identifier-like AST tokens (`identifier`, `property_identifier`, shorthand,
private, type, statement identifiers) and exact string literal values; raw byte substring counts are
reported separately for cross-checking.

### MessageStore

- Exact identifier tokens equal to `MessageStore`: **0**
- Exact string literals equal to `MessageStore`: **2** (`references_exact_name_total` = **2**, both string literals; constructor/displayName name)
- Identifier tokens containing `MessageStore`: **0**
- String literals containing `MessageStore`: **12** across 10 spellings: `MessageStore` 2,
  `SearchMessageStore` 2, `EditMessageStore`, `EphemeralMessageStore`, `ForumPostRecentMessageStore`,
  `GuildAutomodMessageStore`, `ReferencedMessageStore`, `SearchRecentMessageStore`,
  `ThreadMessageStore`, `scheduledMessageStore` (1 each)
- Raw byte substring count: **12** (matches AST total 12)

### useVirtual / virtualization

- Exact identifier tokens equal to `useVirtual`: **0**; exact string literals: **0**
- Identifier tokens containing `useVirtual`: **7** (`useVirtualFocus` 7, all `property_identifier`)
- Virtualization identifier family total: **16** — `useVirtualFocus` 7, `isVirtualized` 4,
  `shouldUseVirtualFocus` 3, `isVirtualizedList` 2
- Raw byte substring count of `useVirtual`: **7**

### memoize

- Exact identifier tokens equal to `memoize`: **20** (all `property_identifier`)
- Identifier tokens containing `memoiz` (case-insensitive): **388**, 15 distinct spellings —
  `memoizedState` 245, `memoizedProps` 57, `memoized` 26, `memoize` 20, `memoizedGetStateFromStores`
  12, `memoizer` 7, `memoizedPartition` 4, `memoizedMode` 3, and seven spellings with 2 each
  (`memoizedValue`, `memoizedSinglePartition`, `memoizedAbsoluteCoordsMap`, `memoizedResults`,
  `memoizedData`, `onItemMouseEnterMemoizer`, `onItemFocusMemoizer`)
- Raw byte substring count of `memoize`: **384** (includes `memoized*`/`memoizer` substrings)

### caches

- Exact identifier tokens: `cache` **89**, `cached` **32**, `Cache` **6**, `caches` **2**, `Caches` **0**,
  `CacheStore` **0**; exact string literal `CacheStore`: **2**
- Identifier tokens containing `cache` case-insensitively: **1,037** across **258** distinct spellings
  (top: `cache` 89, `cached` 32, `CACHE_LOADED` 26, `CACHE_LOADED_LAZY` 23, `_cache` 21, `cachePool`
  21, `KvCache` 20, `loadCache` 16, `dataFormatterCache` 12, `noCache` 12, `_cachedMessageIds` 11, …)
- Collection constructor identifier tokens: `Map` **1,126**, `Set` **1,897**, `WeakMap` **163**
  (raw `WeakMap` substring 182; raw `cache` substring 568 case-sensitive)

### Facts recorded

- **Discord already has virtualized lists**: `isVirtualized`, `isVirtualizedList` and
  `useVirtualFocus` syntax is present in the shipped client (exact token `useVirtual` is absent).
- **A logged-in guild cannot be measured without credentials**: this corpus is the public,
  unauthenticated web client bundle only; no account or guild data was accessed or measured.
- No source snippets are copied into the report; only counts, node-type shapes, file names and
  identifier token names are emitted.

## Run, test, lint

```sh
cd ozma/scripts/intent_pilot/discord_bench/graph
python extract.py     # ~18 s, writes results/graph_report.json
python extract.py --extract-only
python -m pytest -q test_graph_extract.py
cd crate && cargo fmt --check && cargo test --offline && cargo build --release --offline
cd ../.. && ruff check . \
    && ruff format --check .
node -e 'JSON.parse(require("fs").readFileSync("results/graph_report.json","utf8"));console.log("json ok")'
```
