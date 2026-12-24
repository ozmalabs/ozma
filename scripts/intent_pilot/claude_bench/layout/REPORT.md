# D7 report: generated borrowed-UTF-16 diff layout width candidates

## Scope and candidates

The target is the pure, non-policy diff layout width dependency pair at
Claude Code revision `c0b4966359f4063b7c3fbf190e8fa3aa31c10c60`:

- `mods/diff/hooks/views/layout/cell-width/cell-width.ts` — `cellWidth`
- `mods/diff/hooks/views/layout/charged-width/charged-width.ts` — `chargedWidth`

Both candidates are generated Rust functions:

```rust
pub fn cell_width(text: &[u16]) -> usize
pub fn charged_width(text: &[u16]) -> usize
```

They borrow UTF-16 code units directly (`&[u16]`), allocate nothing and perform
no UTF-8/UTF-16 conversion. Decoding follows JavaScript `String` code-point
iteration: a high surrogate is combined with the next unit only when that unit
is a low surrogate. Lone high/low surrogates and reversed/adjacent surrogate
orders are processed as individual code points, matching the original TS
`for...of` plus `codePointAt(0)` behavior. The original TypeScript source is
unmodified and nothing outside `claude_bench/layout/` was created or changed.

## Reviewed source and dependency evidence

`rust/src/bin/generate.rs` (`layout-generate`) is a Rust generator using
tree-sitter (`tree-sitter 0.24.7`, `tree-sitter-typescript 0.23.2`). It parses
the pinned TS sources, resolves relative imports and barrel re-exports, and
emits both `rust/src/generated.rs` and `results/graph.json` only after all
checks pass.

- Entry roots: `cell-width/cell-width.ts`, `cell-width/index.ts`,
  `charged-width/charged-width.ts`, `charged-width/index.ts`.
- Closure: 10 files (5 source files and 5 `index.ts` barrels), 15 nodes,
  20 edges: 4 file imports, 4 import-symbol bindings, 8 barrel re-exports,
  1 call edge (`chargedWidth -> cellWidth`), and 3 constant references
  (`cellWidth -> FIRST_WIDE_POINT / WIDE_RANGES / ZERO_WIDTH_RANGES`).
- Graph digest sha256:
  `9289cb534cfca2388b1b62d1bd8c37fc345f0e57398b891f48e3302893a2a10b`.
- `results/graph.json` sha256:
  `f694e3a38f0ffb84ee8accec9f6e4cf9c7101b19c88913c55c69b2c6739edebf`.
- Generated Rust (`rust/src/generated.rs`, 100 lines, 3,151 bytes) sha256:
  `617b9404fbabf2409d2b3c50f07a6a763b52d82a228c55e1f542157b556eb432`.
- Source hashes include `cell-width.ts`
  `f7e887c958830695bfa0a7302b6abb16b61f5f2bd80534d43a625d5d8aa2bbb1` and
  `charged-width.ts`
  `63ccdd0763ab71e7b6d77e13e94a382f7ae526ff1604575cd725b73f45728703`.

Generation is fail-closed over the parsed syntax graph:

- Import bindings, barrel re-exports, function signatures and export names must
  match the reviewed closure.
- Algorithm files must match pinned syntax-tree shape hashes with comments
  ignored; every operator and literal is pinned.
- Constant tables must match the reviewed tuple/array shape with numeric values
  read from the AST, range-checked against Unicode scalar values and checked for
  `low <= high`, so reviewed data-table updates regenerate while shape changes
  are refused.
- Source hashes, graph digest and generated constants are cross-checked by
  `rust/src/bin/verify.rs` (`layout-verify`).

`results/generation.json` records 12/12 unsupported mutations refused with a
diagnostic and no output written: changed operator, charged-width literal,
extra top-level statement, extra import, renamed export, cell-width literal,
signature change, malformed range tuple, inverted range, syntax error, missing
dependency and unexpected barrel re-export. The stale-output `--check` guard
refuses drift without modifying the file. Two supported controls pass: a valid
range-value update is emitted into regenerated Rust, and a comment-only edit
regenerates successfully. `cargo test --offline --locked` and release builds
pass.

## Differential tests

`rust/tests/parity.rs` contains five Rust tests, including an independent
oracle translation of the reviewed TS loop over UTF-16 units:

- lone-surrogate and surrogate-pair ordering cases;
- every single UTF-16 code unit (`0x0000..=0xffff`);
- every Unicode code point `0..=0x10ffff` with surrogates as lone units;
- 5,000 deterministic random sequences mixing surrogate pairs, lone
  surrogates, combining marks, wide text and narrow text;
- width-table boundary points and mixed strings.

`layout-bench qualify` additionally runs the unmodified pinned TypeScript
modules through the original Bun binary and compares dumps byte-for-byte:

- Exhaustive: 1,114,138 cases = all 1,114,112 code points (surrogates as lone
  UTF-16 units) plus 26 mixed fixed strings (including lone/reversed surrogates,
  combining marks, wide text and emoji pairs). Rust and Bun dumps are identical,
  sha256:
  `9f3e18fdb8b9c601eced8c6b0c3f4d29d1a294ca4972a35c8d9ce4fe251cd51a`.
- Benchmark workload: 512 deterministic cases (seed `0x1a700c7e`, repeat 128)
  covering ASCII, long lines, combining marks, zero-width marks,
  CJK/fullwidth text, valid emoji pairs and lone surrogates. Rust and Bun dumps
  are identical, sha256:
  `0f56254258a166230b9e51070f5d2ff8cc8300c7c1cc67d23d9413e800ab59d9`.

## Timing, allocations and measurements versus Bun

Measured by `layout-bench qualify` with the original Bun 1.5.0 binary at
`/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun`, on the same
65,536-op workload (512 cases × 128 repeats, 5 timed passes, both helpers called
per case). Full records are in `results/benchmark.json`.

- In-process compute median:
  - Bun original TS: **4,554.02 ns/op** (219,586 ops/s), pass times
    298.45, 299.15, 301.85, 285.10, 294.54 ms.
  - Generated Rust: **415.80 ns/op** (2,404,994 ops/s), pass times 27.52,
    27.45, 26.99, 27.25, 26.95 ms.
  - Median speedup: **10.95×** (`cellWidth` + `chargedWidth` combined loop;
    the TS `chargedWidth` calls `cellWidth` per character).
- Process wall (startup, module load/import, workload decode, passes and
  allocation pass): Bun 1.9112 s vs Rust 0.1731 s.
- Allocations:
  - Rust exact global allocator, one full pass: **0 allocation calls** and
    **0 allocated bytes** over 65,536 ops (`0 allocs/op`, `0 bytes/op`), because
    the helpers borrow `&[u16]` and return `usize`.
  - Bun `bun:jsc` heapStats mimalloc counters, one full pass (process-level
    proxy including JSC internals): 26.6639 malloc calls/op and 978.88
    requested bytes/op (1,747,444 calls, 64,151,888 bytes total; JSC heap growth
    36,618 bytes, object count growth 480). This is a proxy, not a per-call JSC
    heap trace and includes runtime activity.

## Acquisition measurements

`results/benchmark.json` records one-time candidate acquisition:

- Regeneration from reviewed pinned TS: **2.61 ms** (matches the saved
  `generated.rs` and graph byte-for-byte).
- Cold release build (`cargo build --release --offline --locked` in a fresh
  target directory): **8.791 s**.
- Total acquisition: **8,793.90 ms**; generated candidate is 3,151 bytes,
  release `layout-bench` binary is 758,040 bytes (original Bun binary is
  159,201,928 bytes).
- Break-even after acquisition under resident reuse: **2,125,045 ops**
  (based on the measured 4,138.22 ns/op saving; equivalent to about 32.4
  benchmark passes of 65,536 ops), excluding Bun installation/startup and host
  dispatch integration.
- Runtime input acquisition boundary: Rust accepts borrowed `&[u16]` with no
  conversion/copy; benchmark workload load took 0.114 ms Rust vs 1.157 ms Bun,
  and Bun module import took 1.46 ms. A single cold process invocation is
  startup-bound, so acquisition is recovered only under reuse.

## Boundaries

- The generated API is limited to the reviewed `cellWidth`/`chargedWidth`
  functions and their two range tables; semantic TS changes fail closed and
  require updating the generator recognizer.
- Rust uses `usize` results/counts while the TS functions return JS numbers;
  all tested inputs are well within exact integer range. Inputs are raw UTF-16
  units, not UTF-8 strings; callers owning UTF-8 text must acquire/encode UTF-16
  themselves, and that cost is not hidden in the helper measurement.
- Timing is a single-machine run with 5 passes; raw pass times are saved.
  Bun allocation values are process-level mimalloc/JSC counters kept separate
  from exact Rust allocator counts.
- No upstream file and no folder outside `claude_bench/layout/` was modified.
  The upstream checkout remains clean at the pinned revision.

## Reproduce

From the repository root (Cargo target files go to `/tmp/opencode`):

```sh
S=ozma/scripts/intent_pilot/claude_bench/layout
export CARGO_TARGET_DIR=/tmp/opencode/claude-bench-layout-target
cargo build --release --offline --locked --manifest-path "$S/rust/Cargo.toml"
cargo test --offline --locked --manifest-path "$S/rust/Cargo.toml"
cargo fmt --all --manifest-path "$S/rust/Cargo.toml" -- --check
cargo clippy --offline --all-targets --manifest-path "$S/rust/Cargo.toml" -- -D warnings
"$CARGO_TARGET_DIR/release/layout-generate" --check
"$CARGO_TARGET_DIR/release/layout-verify"
"$CARGO_TARGET_DIR/release/layout-bench" qualify
```

Optional arguments: `layout-generate --source PATH --out PATH --graph-out PATH`;
`layout-verify --source PATH --output PATH [--skip-cargo]`;
`layout-bench qualify --bun PATH --source PATH --passes N --output PATH`.

Lint status: `cargo fmt --all -- --check` and
`cargo clippy --offline --all-targets -- -D warnings` pass on the final crate.
