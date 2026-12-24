# C5–C6 report: generated borrowed/reduced-copy diff-layout candidate

## Scope and choice

The target is an existing pure, non-policy computation in the diff mod:
`truncateStart` from
`mods/diff/hooks/views/layout/truncate-start/truncate-start.ts` at Claude Code
revision `c0b4966359f4063b7c3fbf190e8fa3aa31c10c60`. It cuts a path from its
start to a cell budget and depends only on two pure layout width helpers and
three constant tables. It performs no host access, filesystem work, policy or
rendering, so it can stand alone as a native borrowed candidate.

The generated Rust candidate keeps the input borrowed (`Cow::Borrowed`) when
the path fits and makes one exact output allocation for a truncated path.
Instead of rebuilding `candidate = character + kept` in a loop (the TS
implementation copies a growing suffix on every step), it scans the input
backwards and slices one suffix. The upstream source is unmodified and no
Ozagia engine code was modified.

## Rust recognizer and adapter boundary (D2)

Recognition and generation decisions live in Rust, not Python:

- `generate.py` is only the tree-sitter input and I/O adapter. It walks the
  source layout, hashes file bytes, parses each file with the TypeScript
  tree-sitter grammar, serializes the raw syntax tree (node types, field
  names, named flags, start lines, source text, error flags), reports parser
  versions, and writes results returned by the Rust recognizer. It contains
  no reviewed graph, fingerprint table, constant table or Rust template.
- `rust/src/generator.rs`, exposed through the `kernel-gen` binary
  (`rust/src/bin/kernel-gen.rs`), owns import closure discovery and module
  resolution, import/export/barrel eligibility, pinned reviewed AST
  fingerprints, numeric literal validation and constant extraction, graph
  evidence construction and digesting, fail-closed validation, and Rust source
  rendering. The reviewed canonical syntax-tree shape hashes are pinned in
  Rust: exact literals/operators for the three algorithm files and
  placeholder numbers for the three data tables.
- The input payload has an explicit schema
  (`claude-bench-kernel.ts-input.v1`); malformed payloads, duplicate paths,
  unsupported syntax or any failed check return a refusal from Rust with exit
  code 2. The Python adapter prefixes it as `generate.py: refused:` and writes
  nothing. Rust output is deterministic: regenerating the reviewed source
  produces byte-identical `rust/src/generated.rs` and `results/graph.json`
  (including the graph digest), preserving the existing 12/12 mutation
  controls, stale-output `--check` guard and two supported-change controls.

## TS graph evidence

`generate.py` supplies the raw tree-sitter ASTs for the real TypeScript
sources (`tree-sitter 0.27.0`, `tree-sitter-typescript 0.23.2`, grammar
`language_typescript`). The Rust recognizer resolves relative imports and
barrel re-exports and records the resulting graph in
[`results/graph.json`](results/graph.json). No source shape is inferred from
filenames or regular expressions.

- Entry and roots: `truncate-start/truncate-start.ts` and
  `truncate-start/index.ts`.
- Closure: 12 files (6 source files and their 6 `index.ts` barrels), 18 nodes,
  28 edges.
- Edge kinds: file imports, import-symbol bindings, barrel re-exports, call
  edges (`truncateStart -> chargedWidth -> cellWidth`), and constant
  references (`cellWidth -> FIRST_WIDE_POINT / WIDE_RANGES / ZERO_WIDTH_RANGES`).
- Source entry sha256:
  `2911afe93f402968503a12f4316323d8b21a64547ae832953b94257fff067bdb`.
- Graph digest sha256:
  `d0bda45b30689dd90e62c68d2c6b3ad6fbadf9d92bd3e4045fe5c255f19f9fd2`.
- Generated Rust sha256:
  `2910981361c6774c2c0c7ca56cb37c8d35b574d1a7c3b28069e85a3c68a9f248`.
- `verify.py` re-hashes every source file, recomputes the graph digest, and
  checks the call/reference edge sets and generated constants against the
  graph.

## Generation and fail-closed checks

Generation is a constrained Rust recognizer over the serialized tree-sitter
graph rather than a Python source-template copy:

- Algorithm files (`truncateStart`, `chargedWidth`, `cellWidth`) must have the
  reviewed syntax-tree shape with every operator and literal pinned in Rust.
  Comments are ignored when canonicalizing the AST, so documentation-only
  edits are accepted; algorithm changes are refused.
- Constant table files must have the reviewed tuple/array shape, while their
  numeric values are read from the AST in Rust, range-checked to Unicode
  scalar values, and extracted for regeneration. A reviewable data-table
  update is therefore supported; malformed shapes or `low > high` ranges are
  refused.
- The import closure, per-file import binding lists, exports, function
  signatures, and barrel re-export lists are checked in Rust before any output
  is written. Output is written atomically by the Python adapter only on
  success.

`verify.py` reports 12/12 unsupported mutations refused with a diagnostic and
no output file written: changed operator, changed ellipsis prefix, added
top-level statement, added import, renamed export, changed charged-width
literal, changed cell-width literal, malformed range tuple, inverted range,
syntax error, deleted dependency, and unexpected barrel re-export. Two
supported controls pass: an updated valid range value appears in regenerated
Rust, and a comment-only edit regenerates successfully. `--check` also refuses
stale generated output without modifying it. Results are in
[`results/generation.json`](results/generation.json).

Rust checks run as part of verification: `cargo test --offline --locked`
(5 tests: reviewed examples, width tables, 4,000-case deterministic naive
translation parity including borrow/owned invariants, strict numeric-literal
bounds, and canonical fingerprint comment/placeholder behavior) and
`cargo build --release --offline --locked` both pass.

Lint checks also pass: `cargo fmt --check`,
`cargo clippy --offline --locked --all-targets -- -D warnings`, and
`ruff check generate.py verify.py bench.py`.

## Differential benchmark and measurements

`bench.py` builds the release binary with a counting global allocator and
runs the unmodified upstream TypeScript module through the supplied Bun
binary (`/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun`,
Bun 1.5.0) against native Rust. Both consume the same deterministic workload
(seed `0x5c6`, 512 cases × 128 repeats = 65,536 operations per pass, 5 passes),
covering ASCII paths, long nested directories, combining-mark padding, zero
width marks, CJK/fullwidth text, and emoji.

- Parity: all 512 UTF-8 outputs are byte-identical. Both result dumps have
  sha256 `99cdcb303b5d461928380d76d8970a36050b974c2f6ff3dfef0637878b5fc132`.
  Workload sha256 is
  `2086a1f443348e52eb35b796ed42db556a6e1565772c78ed56544873ac94b40a`.
- Timing (in-process pass medians; process wall includes startup, load and
  allocation pass): Bun original TS **12,445.37 ns/op** (80,351 ops/s,
  5.2184 s process wall) vs Rust candidate **81.24 ns/op** (12,309,026 ops/s,
  0.0409 s process wall), a **153.19×** median speedup. Rust pass times were
  5.33, 5.32, 5.37, 5.25, 5.29 ms; Bun pass times were 895.0, 815.6, 795.3,
  829.0, 773.2 ms.
- Allocations:
  - Rust exact allocator, single full pass: **0.8027 allocations/op** and
    **31.60 allocated bytes/op** (52,608 allocations over 65,536 ops, exactly
    one for each truncated result and zero for borrowed results; 19.73% of ops
    are borrowed).
  - Bun `bun:jsc` heapStats mimalloc counters, single full pass (process-level
    proxy including JSC internals): **30.8955 malloc calls/op** and
    **2,258.38 requested bytes/op**. This is a proxy, not a per-call JSC heap
    trace.
  - Ratios: **38.49×** fewer allocation calls and **71.47×** fewer allocated
    bytes for Rust on this workload.
- Copy proxy: the same 512 cases return 23,035 UTF-8 result bytes in total,
  averaging 44.99 returned bytes/op. Rust's measured allocated bytes/op is
  below returned bytes/op because borrowed results copy nothing and truncated
  results allocate one exact output; the Bun proxy is 2,258.38 bytes/op. The
  full record is in [`results/benchmark.json`](results/benchmark.json).

## Boundaries

- The Rust API takes a nonnegative integer `cells` budget (`usize`). The
  relevant layout callers pass positive cell budgets; JS negative/NaN/Infinity
  inputs are outside this generated contract.
- The generated candidate is deliberately limited to the reviewed graph and
  algorithm shape. A semantic change to the TS algorithm fails closed and
  requires updating the generator's recognizer, rather than silently
  translating changed behavior.
- Bun allocation values are process-level mimalloc counters and include JSC
  internals and GC effects; the exact per-result Rust allocator counts are
  kept separate. Timing is a single machine run with 5 passes and is reported
  with raw pass times; it is not a multi-host statistical claim.
- Only files under `ozma/scripts/intent_pilot/claude_bench/kernel/` were
  created/changed. The upstream checkout remains clean at the pinned revision.

## Reproduce

From the repository root (Cargo target files go to `/tmp/opencode`):

```sh
K=ozma/scripts/intent_pilot/claude_bench/kernel
export CARGO_TARGET_DIR=/tmp/opencode/claude-bench-kernel-target
python3 "$K/generate.py"
python3 "$K/verify.py"
python3 "$K/bench.py"
cargo test --manifest-path "$K/rust/Cargo.toml" --offline --locked
cargo clippy --manifest-path "$K/rust/Cargo.toml" --offline --locked --all-targets -- -D warnings
cargo fmt --manifest-path "$K/rust/Cargo.toml" --check
ruff check "$K/generate.py" "$K/verify.py" "$K/bench.py"
```

`generate.py` automatically uses the tree-sitter packages from the installed
Ozagia virtual environment if they are not in the current Python
environment. If the upstream checkout or Bun binary is elsewhere, pass
`--source`/`--ts-source`/`--bun` to `bench.py` and `--source` to `verify.py`.
