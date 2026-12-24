# F2/F10 acquire/ownership: conservative ownership and memory-budget policy

Offline Rust crate/CLI `ownership` plus a JSON-only Python extractor for an
**owned representative** long-context host value graph. All validation,
classification, rejection and placement decisions are made in Rust; Python
only parses/converts measured JSON evidence into input schemas and formats
Rust results into [report.json](report.json). Confined to
`claude_bench/acquire/ownership/`; no upstream file is edited.

## Layout

- `src/classify.rs` — strict ownership validation and six-class classification.
- `src/plan.rs` — measured per-node representation/eviction planner.
- `src/model.rs` — `deny_unknown_fields` input schemas and canonical SHA-256.
- `src/main.rs` — CLI (`classify`, `validate`, `plan`).
- `extract_ownership_graph.py` — exports `graph.json` and `measurements.json`.
- `graph.json`, `measurements.json` — checked-in owned representative inputs.
- `tests/cli.rs`, `test_extractor.py` — Rust and Python tests.
- `make_report.py`, `report.json` — reproducible evidence report.

## Representative graph (grounded in actual turn shape)

`extract_ownership_graph.py` reads the measured Claude terminal evidence at
`../terminal-claude-long.json` (650 turns, 1000-line responses, 32.2 MiB
cumulative response bytes) and converts it into an owned 22-node value graph
(`session.id = owned-representative-claude-650x1000`, 650 turns, 1000 lines).
It verifies the host/turn/line shape and partitions the measured last-turn PSS:

- `session.transcript.messages` resident/PSS bytes equal the actual sum of
  recorded `response_bytes` across turns 1..650 (`33,728,400` bytes).
- `host.shared.runtime_pages` equals the measured file-backed PSS
  (`Pss_File`, `131,824,640` bytes).
- Remaining anonymous PSS is distributed across the other value nodes by
  fixed relative weights, with integer remainder assigned deterministically.
- Exported per-node resident and PSS totals sum exactly to the measured last
  turn PSS (`288,775,168` bytes; last-turn RSS `291,414,016` bytes).
- `latency_ms` is a byte-driven measured-load/recompute input model
  (`2 + 6 ms/MiB`); selected protected/private nodes carry measured
  `compressed`/`mapped` alternatives. These are representative inputs, not a
  heap-object allocation trace.

The graph includes all six primary classes: 3 durable, 2 visible, 3 resident
(including session credential and pending operation), 5 shared (process-wide
runtime/prompt/catalog plus one immutable alias pair), 7 reconstructible
(a DAG with one producer chain), and 2 mutable private turn scratch nodes.
The single alias edge connects two immutable `host.cache` prefix nodes.
Every owner is explicit.

## Graph schema (`graph/1`)

Top-level keys only: `schema`, `session`, `nodes`, `alias_edges`. Unknown keys
are rejected. Each node has:

```json
{
  "id": "context.tokenized_prompt",
  "kind": "derived_prompt",
  "owner": "host.context",
  "lifetime": "turn",
  "mutability": "immutable",
  "visible_current": false,
  "credential": false,
  "pending_side_effect": false,
  "evictable": true,
  "reconstructible_from": ["session.transcript.messages", "host.shared.system_prompt"]
}
```

- `lifetime`: `persistent | session | turn | request | operation | process`.
- `mutability`: `immutable | mutable | append_only`.
- `alias_edges`: `[{"from": id, "to": id}]`, symmetric storage aliasing.

### Conservative classification

1. Validate schema version, required fields, non-empty node/session fields,
   unique ids, and all references.
2. Reject ambiguous ownership: missing/null/blank owner, surrounding
   whitespace, control chars, multi-owner separators (`, ; |`), sentinel names
   (`unknown`, `ambiguous`, `multiple`, `unresolved`, `none`, `null`, `*`, …),
   or an alias edge joining different owners.
3. Reject alias self-edges and any reconstructibility cycle (including
   self-cycles) on `reconstructible_from` producers.
4. A node is `shared` when its undirected alias component has more than one
   node or its lifetime is `process`. Any mutable/append-only node that is
   shared is rejected as a mutation reaching a shared node.
5. Reject `pending_side_effect: true` with `evictable: true`.
6. Primary class precedence:
   `durable` (`persistent`) → `visible` (`visible_current`) →
   `resident` (`credential` or `pending_side_effect`) → `shared` →
   `reconstructible` (unprotected, unshared, `turn`/`request`, non-empty
   producers) → `private` (mutable `turn`/`request` without producers) →
   `resident` fallback.
7. Only safe reconstructible nodes are conservatively `evictable`; protected
   durable/visible/credential/pending state is never reported evictable even
   if an input hint says otherwise.

Rejection error codes (exit 1, JSON on stderr):
`unknown_schema`, `unknown_field`, `invalid_graph`, `unknown_node_reference`,
`ambiguous_ownership`, `reconstructibility_cycle`, `mutation_reaches_shared`,
`pending_side_effect_evictable`.

## Planner schema and policy

`measurements/1` contains `graph_sha256`, `measured_turn`, `stale`, and one
entry per node: `resident_bytes`, `pss_bytes`, `latency_ms`, plus optional
measured `alternatives` (`kind: compressed | mapped | shared`). Nodes absent
from the graph, missing nodes, duplicate nodes, a mismatched canonical graph
digest, a mismatched turn, or `stale: true` are rejected with
`stale_measurements` (duplicates/unknown kinds/`unsafe_representation` use
`invalid_measurements` or `unsafe_representation`).

Representation options per node:

- `resident`: measured bytes/PSS × `sessions`, zero added latency.
- `shared` (implicit for immutable primary-`shared` nodes, or measured
  alternative): one copy counted once across all sessions; allowed only for
  immutable shared non-credential/non-pending nodes. Credentials and pending
  operations cannot use alternatives, so they stay resident.
- `compressed` / `mapped`: measured content-preserving alternatives, scaled by
  `sessions`, with measured latency.
- `recompute`: zero resident/PSS, measured rehydration latency, allowed only
  for conservative `evictable` reconstructible nodes.

Hard constraints enforced in Rust: durable/visible content is preserved,
session credentials and pending-op state remain resident, protected nodes are
never recomputed, and the plan must fit `budget_bytes` and optional
`pss_budget_bytes`. The planner starts from the minimum-latency option per
node (zero latency) and greedily applies byte/PSS-reducing representation
changes with the lowest added-latency per unit budget-deficit progress,
deterministically tie-broken by id/rank. If no further reduction is possible
while over budget, it rejects with `infeasible_budget` and reports independent
minimum footprints and blocking protected nodes. This is a deterministic
policy, not a globally optimal multiple-choice knapsack solver.

## CLI

```sh
B=target/release/ownership
$B classify --graph graph.json
$B validate --graph graph.json
$B plan --graph graph.json --measurements measurements.json \
    --sessions 8 --budget-bytes 900000000
# convenience MiB flags:
$B plan --graph graph.json --measurements measurements.json \
    --sessions 1 --budget-mib 250
# combined request document (schema plan_request/1):
$B plan --request request.json
```

`classify` and `validate` read stdin when `--graph` is omitted. Exit codes:
`0` success, `1` validation/plan rejection (JSON error on stderr), `2` usage
or I/O error. `plan_request/1` embeds `sessions`, `budget_bytes`, optional
`pss_budget_bytes`, `graph` and `measurements`.

## Recorded results (`report.json`)

Representative graph classification: 22 nodes, 7 protected, 7 reconstructible/
evictable; all six classes present. Rust decisions:

| Scenario | Sessions | Budget (B) | Baseline resident (B) | Plan resident (B) | Latency ms/session | Representations |
|---|---:|---:|---:|---:|---:|---|
| generous | 1 | 300,000,000 | 288,775,168 | 288,775,168 | 0 | 22 resident |
| tight | 1 | 250,000,000 | 288,775,168 | 235,500,592 | 253.703 | 16 resident, 4 compressed, 1 mapped, 1 recompute |
| generous | 4 | 800,000,000 | 1,155,100,672 | 722,899,639 | 0 | 17 resident, 5 shared |
| tight | 4 | 500,000,000 | 1,155,100,672 | 450,186,307 | 345.126 | 10 resident, 5 shared, 4 compressed, 1 mapped, 2 recompute |
| generous | 8 | 1,400,000,000 | 2,310,201,344 | 1,301,732,267 | 0 | 17 resident, 5 shared |
| tight | 8 | 900,000,000 | 2,310,201,344 | 875,535,659 | 253.703 | 11 resident, 5 shared, 4 compressed, 1 mapped, 1 recompute |

- All plans preserve durable/visible state, session credentials and pending-op
  state; only `reconstructible` nodes are recomputed; plans are deterministic.
- Infeasible rejection verified for 1 and 8 sessions at 100,000,000 B
  (`infeasible_budget`), below the minimum preserved/non-evictable footprint.
- Stale digest and stale turn controls reject with `stale_measurements`.
- Synthetic controls reject unknown schema, ambiguous ownership,
  reconstructibility cycle, mutation reaching shared nodes, and pending side
  effect marked evictable.
- `cargo fmt --check`, `cargo clippy --offline --all-targets -- -D warnings`,
  `cargo test --offline` (9 integration tests) and Python `unittest`
  (5 extractor tests) pass; recorded in [report.json](report.json).

## Reproduce

From the workspace root `${WORKSPACE}`:

```sh
O=ozma/scripts/intent_pilot/claude_bench/acquire/ownership
cd "$O"
python3 extract_ownership_graph.py
cargo test --offline
cargo build --release --offline
cargo fmt --check
cargo clippy --offline --all-targets -- -D warnings
python3 -m unittest -v test_extractor.py
python3 make_report.py
```

The extractor accepts `--source`, `--graph-output` and
`--measurements-output`; it only reads JSON evidence and exports inputs. The
checked-in `graph.json`/`measurements.json` are byte-reproducible from the
recorded evidence, and `report.json` re-runs classification, six plans, nine
rejection controls and the formatting/lint/test checks.
