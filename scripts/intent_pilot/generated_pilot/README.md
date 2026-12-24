# generated_pilot — bounded graph-derived Rust codegen (H7/H8)

Standalone offline Rust crate (with `serde_json`) that consumes the graph
emitted by the real `ozagia.index.js_graph.aperture_input` adapter, validates
a strict allowlist for pure integer expressions, emits checked Rust from graph
operations, compiles it with `rustc`, and differentially compares generated
Rust against the independently authored JS kernel in Node.js and Firefox
Playwright.

No source is pasted into generated Rust, no graph-derived code is executed as
JavaScript, and no external network/site is used.

## Files

| Path | Purpose |
| --- | --- |
| `js/compute.js` | Independently authored pure-integer JS kernel (`mix(a, b, c)`) run unchanged in Node and Firefox |
| `adapter.py` | Mechanical adapter: JS bytes → `ozagia.index.js_graph.aperture_input(source)` JSON (run by `ozagia/.venv/bin/python`) |
| `src/main.rs` | Graph parser, strict allowlist validator, bounds, checked-Rust emitter |
| `Cargo.toml` / `Cargo.lock` | Offline crate manifest pinned to cached `serde_json` |
| `node_eval.js` | Runs `js/compute.js` in Node for JSON inputs on stdin |
| `firefox_eval.py` | Runs `js/compute.js` in Firefox Playwright with all requests aborted and source injected inline |
| `run_pilot.py` | End-to-end pipeline: adapter → cargo build → codegen → rustc → Node/Firefox/Rust differential → adverse mutations → results |
| `results/graph.json` | Actual aperture graph for `js/compute.js` |
| `results/generation.json` | Accepted generation summary, bounds/stats, deterministic repeat, paste checks |
| `results/generated.rs` | Safe Rust emitted from the validated graph operation tree |
| `results/differential.json` | Differential comparison summary, hashes, sample results |
| `results/mutations.json` | All adverse graph mutation rejections |
| `results/results.json` | Aggregate pilot result |

Build artifacts (`target/`, `build/`) are ignored.

## Run

From this directory:

```sh
python3 run_pilot.py
```

The script locates the workspace (`ozmadev` even though `ozma` is a symlink),
uses `ozagia/.venv/bin/python` for the adapter, runs
`cargo build --offline --release` with the workspace `cargo-home`, runs
`rustc -O --edition=2021` on `results/generated.rs`, launches Node and Firefox
Playwright, and rewrites all `results/*.json`.

Individual manual steps:

```sh
ozagia/.venv/bin/python adapter.py js/compute.js results/graph.json
CARGO_HOME=../../../../cargo-home cargo build --offline --release
./target/release/generated_pilot results/graph.json results/generated.rs
rustc --edition=2021 -O results/generated.rs -o build/generated_runner
printf '%s\n' '1 2 3' '-8 13 2' | ./build/generated_runner
```

## Strict allowlist and bounds

The generator rejects with exit code 2 (`denied[code]: detail`) and writes no
output file if any check fails.

- Graph root must have exactly `nodes` and `edges`; node ids dense
  `0..n-1`; exact object keys; dense ordinal edges; no self edges; root
  schema exactly `ozagia.js-component/2`; every node and edge must be consumed
  by the reachable allowlisted computation.
- Program: exactly one synchronous `function_declaration`; plain required
  identifier parameters only (`1..=8`); body is one `return` statement with one
  expression.
- Expressions:
  - decimal integer `number` literals only: plain ASCII digits, no leading
    zeros, signed tokens rejected, value `<= 1_000_000`
  - bound `identifier` references only: `symbol` must equal the `binds_to`
    target, target must be a private parameter declaration; source tokens on
    bound references are rejected; identifiers map to canonical `p[i]` slots
  - `parenthesized_expression`
  - `binary_expression` with `+`, `-`, `*` only
  - `unary_expression` with `-` only
- Denied includes calls, globals/free identifiers, member/assignment/update,
  comparisons/logic, division/modulo/exponent, strings/templates, arrows,
  default/rest/optional parameters, extra statements, hidden nodes/edges, and
  any node/edge shape outside the grammar above.
- Budgets: `<= 512` nodes, `<= 1024` edges, `<= 48` expression depth,
  `<= 256` expression nodes, `<= 8` parameters, literals `<= 1_000_000`.
- Codegen emits canonical parameter loads, parsed integer literals, and
  `checked_add` / `checked_sub` / `checked_mul` / `checked_neg` with `Option`
  propagation; no `unsafe`, no copied JS identifiers or body text.

## Recorded results (`results/results.json`)

- Adapter: `ozagia.index.js_graph.aperture_input`; source 223 bytes SHA-256
  `9afb3871465dfabbcb318c3b136c68c8b39f8a5c900d78878d7e1edb71d00347`;
  extractor `2f434f352630f6a18f07508fc864b47b759fb58eafc5ea9a71127dfc23686aaf`.
- Graph: 61 nodes, 66 edges, SHA-256
  `68ecc942921ad686d1f07912714d2ff6312b6c21d1498d530621d8fe01836e79`.
- Generation: 23 expression nodes, 3 literals, 6 parameter uses, 2 add,
  3 sub, 3 mul, 2 neg, max depth 6; 3,053 bytes Rust, SHA-256
  `6d208eb7152af8c85b14010278132c5751e4438d4377c8bd3bb6a89c1632534e`;
  deterministic repeat equal; paste checks all
  clean (no `mix`/`a`/`b`/`c` JS identifiers or source fragments in code).
- Differential: **3,221 inputs** (13³ = 2,197 grid inputs over
  `[-1000000, -999983, -137, -8, -1, 0, 1, 2, 7, 13, 257, 999983, 1000000]`
  plus 1,024 deterministic xorshift64 inputs in `[-1000000, 1000000]`).
  Engines: Node `v20.5.1`, Firefox `146.0.1` (Playwright), Rust
  `rustc 1.100.1 (20ddd0171 2026-11-25)`.
  Node vs Firefox mismatches: **0**; Rust vs Node mismatches: **0**;
  all three result arrays share SHA-256
  `b0e0871b4491fffbcb42605d8ece0b81553bac89e989f06f5dd6e99173930aea`.
- Adverse graph mutations: **23/23 rejected** with the expected error code,
  exit code 2, and no generated output file. Cases cover statement-type
  substitution, denied/mismatched operators, free identifiers, wrong
  `binds_to` targets, attached source tokens, call-expression substitution,
  decimal/hex/oversized/huge/signed/leading-zero literals, missing and
  duplicate field edges, extra leaf edges, hidden unreachable nodes, extra
  statement children, non-private parameter declarations, schema downgrade,
  dangling/duplicate node ids, and extra root declarations.

The same generator also compiled `js/invoice.js` to `results/invoice.rs`.
Node, Firefox and generated Rust agreed with independent integer-cent
expectations for 1,200 order cases. Every loaded operand and intermediate
result must stay within JavaScript's safe integer range. Two explicit range
controls returned `overflow`. The comparison treats signed zero as integer zero.

## Boundaries

- The executed authored JS consists of `js/compute.js` and `js/invoice.js`; generated Rust
  comes solely from graph validation/codegen and is compiled by `rustc`.
- The adapter does no parsing or execution; it only writes
  `aperture_input(source)` JSON.
- Firefox is launched locally by Playwright, serves no site, aborts page
  requests, and injects the tiny source inline via `set_content`.
- This pilot handles one pure integer expression function. It is not a
  general JS compiler; unsupported syntax is rejected by the allowlist rather
  than approximated.
