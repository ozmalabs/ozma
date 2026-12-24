# E8 acquire/place: `pack-place`

Offline Rust CLI that reads a paired placement request from stdin and emits an
**advisory** JSON selection on stdout. It does not authorize implementation,
deployment, or substitution of any candidate.

Confined to `claude_bench/acquire/place/`; no file outside this directory is
changed.

## Input

```json
{
  "sessions": 1,
  "candidates": [
    {
      "name": "original",
      "qualified": true,
      "wall_ms": [100.0, 101.0, 99.5],
      "acquire_ms": 0,
      "bridge_ms": 0
    },
    {
      "name": "candidate",
      "qualified": true,
      "wall_ms": [80.0, 81.0, 79.0],
      "acquire_ms": 50,
      "bridge_ms": 0
    }
  ]
}
```

- `sessions` is an integer >= 1. One-time `acquire_ms` is amortized over it.
- Exactly one candidate must be named `original`, and that baseline must be
  `qualified: true`.
- Candidate names must be unique and non-empty.
- `wall_ms` must be non-empty and every sample must be finite and non-negative.
  Every candidate must have the same paired sample count as `original`.
- `acquire_ms` and `bridge_ms` must be finite and non-negative. Acquisition is
  charged as `acquire_ms / sessions`; `bridge_ms` is charged per session.
- JSON `NaN`/`Infinity`, non-finite overflows, negative values, empty or
  mismatched samples, duplicate names, missing/unqualified `original`, and
  unknown fields are rejected with a non-zero exit code and an error on stderr.

## Conservative selection rule

For each paired trial `i` and each candidate:

```
effective_i = wall_ms[i] + acquire_ms / sessions + bridge_ms
saving_i    = original_effective_i - candidate_effective_i
```

A non-original candidate is eligible only if all of these hold:

1. `qualified` is true.
2. There are at least two paired samples.
3. `saving_i > 0` for **every** pair. Equivalently, the worst-pair (minimum)
   saving is strictly positive. A single losing or tied pair rejects the
   candidate, even if the median is favorable.

Among eligible candidates, the selected candidate is the one with the largest
worst-pair saving (`conservative_pair_saving_ms`). Ties keep the earlier
candidate in input order; `original` is used for zero or negative advantage and
when no candidate is eligible.

Output includes `selected`, `baseline`, `sessions`, `advisory_only: true`,
`reason`, `selected_median_ms`, and per-candidate effective medians, median and
worst-pair savings, and eligibility reasons. There is no authorization field;
`advisory_only` is always true and the tool never writes files or applies
placements.

## Trials from actual D-series evidence

`run_trials.py` reads the actual files under `claude_bench/`:

- `paired-bundle-full.json`: four full-suite pairs, `original` = base and
  candidate `bundle`, with `transform_ms` charged as one-time acquisition.
- `paired-wasm-full.json`: four full-suite pairs, `original` = bundle and
  candidate `wasm`, with the actual Wasm `build_ms` charged as acquisition.
- `resident/evidence/report.json`: fresh and persistent sessions for Node and
  Bun, with `original` = the runtime's JS configuration and candidates
  `native-string` and `native-shared`.
  - Fresh: wall is `process_total_ms - startup_ready_ms`; acquisition is the
    largest observed `startup_ready_ms` for that workload (never understated);
    `sessions = 1`.
  - Persistent: wall is `cycle_ms`; acquisition is the report's
    `persistent_startup_ready_ms`; `sessions = 5`, matching the report's
    five-session amortization.

Distinct workloads are never pooled: saved and unseen resident samples are
separate inputs/results, and fresh and persistent modes are separate too. The
resulting ten inputs are in `trials/inputs/`, outputs in `trials/results/`, and
source hashes plus selected names in `evidence/trials.json`.

Recorded selections on the pinned D-series data:

| Trial | Selected |
|---|---|
| paired-bundle-full | bundle |
| paired-wasm-full | original |
| resident-node-fresh-saved | node-native-shared |
| resident-node-fresh-unseen | node-native-shared |
| resident-node-persistent-saved | node-native-shared |
| resident-node-persistent-unseen | node-native-shared |
| resident-bun-fresh-saved | original |
| resident-bun-fresh-unseen | bun-native-shared |
| resident-bun-persistent-saved | bun-native-shared |
| resident-bun-persistent-unseen | bun-native-shared |

The Bun fresh/saved trial retains `original` because the unpaired-index
samples include a losing pair; the selector does not average that away.
Bundle wins all four pairs even after its 200.8 ms acquisition charge. Wasm
loses all four pairs to the bundle, so the original bundle is retained.

## Build, test, lint

```sh
cargo build --offline --locked --release
cargo test --offline --locked
python3 run_trials.py --binary target/release/pack-place
python3 lint.py
```

`lint.py` runs offline `cargo fmt --check`, `cargo clippy --all-targets --
-D warnings`, `cargo test`, release build, Python compile checks, and
`run_trials.py --check` to verify all trial inputs, CLI outputs, and evidence
against the current D-series source files. Final result is in
`evidence/lint.json`.

Tests cover positive selection, paired rejection, unqualified candidates,
acquisition amortization/break-even, bridge cost, worst-pair tie-breaking,
single-pair rejection, missing/unqualified original, duplicate names, empty and
mismatched samples, negative/non-finite/overflow costs, malformed JSON, unknown
fields, ties, and CLI argument handling.
