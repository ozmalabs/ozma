# E1–E2 acquire/graph: public hook module closures

This directory contains the offline runtime module-graph census for the public
Claude Code mod tree at `/tmp/opencode/claude-code-bench`. It is confined to
`claude_bench/acquire/graph/`; no upstream mod or test file is edited.

## Method

1. **Discovery and extraction (Python + Ozagia parser only).**
   `extract.py` runs under `ozagia/.venv/bin/python`. It discovers
   `mods/*/hooks/**/*.ts(x)`, reads each `mods/*/hooks/hooks.json` verbatim for
   Rust, hashes every raw file with SHA-256, and parses TS/TSX with Ozagia's
   `ozagia.index.js_bindings.parse` (tree-sitter-typescript TSX grammar). It
   extracts only syntax facts: runtime import/export specifiers, effect markers,
   exact function-region spans/hashes, parser provenance and file hashes. The
   grammar's `export type *` gap (253 files) and one labeled-tuple alias use a
   conservative text fallback; all 254 fallback files are recorded as
   `parser: "text-fallback"` in per-file provenance.
2. **Entries and resolution (Rust).**
   The standalone crate `claude_bench_acquire_graph` (offline `serde_json` and
   `sha2`) parses each `hooks.json` and discovers entries from its `modules[]`
   array (for example `./register.ts` -> `mods/diff/hooks/register.ts`). It
   resolves every runtime import and re-export edge from the importing file's
   directory:
   - `.js`/`.jsx`/`.mjs`/`.cjs` specifiers map to `.ts`, `.tsx`, `.d.ts`,
     `.mts`, `.cts`, then exact;
   - extensionless specifiers try exact, `.ts`, `.tsx`, `.d.ts`, `.js`, `.jsx`,
     `.mjs`, `.cjs`, then directory `index.ts`/`index.tsx`/`index.d.ts`/
     `index.js`/`index.jsx`;
   - type-only imports/exports (`import type`, `export type *`,
     `export { type X } from`) do not enter runtime closures; mixed runtime/type
     imports do;
   - cycles are supported by the visited-set closure and recorded as SCCs
     (`self_cycle` for barrel `export * as default from '.'` and `mutual_cycle`
     for multi-file cycles);
   - bare `claude-code`/`claude-code/*` is an allowed host external; any other
     bare runtime import in a closure is unknown/effect-unsafe.
   Each entry's runtime closure is the deterministic sorted reachable file set.
3. **Eligibility (Rust).** `eligible` is true only when all of these hold:
   - the mod is not a policy mod (`sec-default`, `privacy`, `hipaa-default`);
   - the mod is a known public acquisition mod (`agents-md`, `diff`, `easel`,
     `telemetry`); other mod names are `unknown_mod`;
   - the entry exists and its closure has no unresolved relative imports,
     unparsed files or unknown bare dependencies;
   - no closure file carries effect-unsafe markers (dynamic import/require,
     non-literal specifiers, `eval`, `Function` constructor, global `process`,
     `WebAssembly`, `Deno`/`Bun`, bare `fetch`/`Worker`/network globals).
   Reasons are recorded per entry; policy, unknown and effect-unsafe entries are
   excluded while `diff` is eligible.
4. **Shared immutable exact regions and per-file provenance (Rust).**
   Exact raw-byte function spans from distinct closure files are grouped by
   SHA-256 into `shared_regions` with `immutable: true`, `exact: true`, line/byte
   spans, file hashes, parser provenance and entry membership. Byte-identical
   whole files across distinct paths are recorded in `shared_files` the same
   way. Every discovered file has top-level provenance (raw SHA-256, bytes,
   parser/detail, resolved imports, unresolved/external edges, effects, incoming
   importers, entry membership, shared-region ids); every entry repeats its
   closure provenance and closure manifest hash. No source text, snippets or
   canonical token streams are emitted.

## Report contract (`report.json`)

Top-level `entries` is an **array** of objects. Each has the required fields:

```json
{
  "mod": "diff",
  "entry": "mods/diff/hooks/register.ts",
  "files": ["mods/diff/hooks/...", "..."],
  "eligible": true
}
```

plus `reasons`, `eligibility` flags (`policy_mod`, `known_mod`,
`complete_closure`, `effect_safe`), `entry_sha256`, `file_count`,
`total_bytes`, `closure_manifest_sha256`, `shared_region_ids`,
`shared_file_ids`, `effects`, `unresolved_imports`, `external_imports`, and
per-file `provenance`.

Other top-level fields: `schema`, `scope`, `summary`, `shared_regions`,
`shared_files`, `cycles`, `files`, `graph`, `hooks_json_errors`, `extractor`,
`timing` and `checksums`.

## Current result

`report.json` records 7 hook entries from `hooks.json`, 2,890 TS/TSX files
(1,298,684 bytes), and entries:

| Mod | Entry | Files | Eligible |
|---|---|---:|---|
| agents-md | `mods/agents-md/hooks/register.ts` | 50 | true |
| diff | `mods/diff/hooks/register.ts` | 568 | true |
| easel | `mods/easel/hooks/register.ts` | 1611 | true |
| telemetry | `mods/telemetry/hooks/register.ts` | 178 | true |
| hipaa-default | `mods/hipaa-default/hooks/register.ts` | 5 | false (`policy_mod`) |
| privacy | `mods/privacy/hooks/register.ts` | 9 | false (`policy_mod`) |
| sec-default | `mods/sec-default/hooks/register.ts` | 146 | false (`policy_mod`) |

All 2,890 files were discovered; 254 used the text fallback; 0 unresolved
runtime imports; 0 effect-unsafe closure files; 45 shared exact region groups;
10 shared exact file groups; 1,238 self cycles (barrel default self-reexports)
and no multi-file cycle in this upstream revision. The four eligible closures
were verified locally to exactly match esbuild 0.25.12's input sets (50 / 568 /
1611 / 178 files). The synthetic tests additionally exercise a mutual cycle,
`.js` -> `.ts`/`.tsx` resolution, type-only exclusion, shared regions and
effect-unsafe/unknown rejection.

## Reproduce, test, lint

From the workspace root (`${WORKSPACE}`):

```sh
G=ozma/scripts/intent_pilot/claude_bench/acquire/graph
cd "$G"
cargo test --offline
cargo build --release --offline
cargo fmt --check
cargo clippy --offline --all-targets -- -D warnings
cd ${WORKSPACE}
ozagia/.venv/bin/python ozma/scripts/intent_pilot/claude_bench/acquire/graph/extract.py
ozagia/.venv/bin/python ozma/scripts/intent_pilot/claude_bench/acquire/graph/check.py
ozagia/.venv/bin/python -m unittest discover \
  -s ozma/scripts/intent_pilot/claude_bench/acquire/graph -p 'test_acquire.py' -v
ozagia/.venv/bin/python -m ruff check \
  ozma/scripts/intent_pilot/claude_bench/acquire/graph/*.py
```

`extract.py` accepts `--source` (default `/tmp/opencode/claude-code-bench`),
`--output`, and `--binary`; `check.py` accepts `--report` and `--source` and
re-hashes upstream files read-only. Tests create disposable synthetic trees and
verify closure/cycle/TSX/.js-to-TS/shared-region/eligibility behavior plus
negative controls for tampered reports. Upstream remains clean and read-only.
