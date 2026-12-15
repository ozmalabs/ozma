# C2 replay against the C0 baseline

`ozma-core-nodes-testserver` serves the C2 node routes (`ozma_controller_core::nodes::router`)
plus stand-ins for the routes the C0 node scenarios also touch (login, users create/me,
status, events, focus activate, scenarios, TURN and mesh-CA feed node-token checks;
see `src/bin/testserver/scaffold.rs`). The stand-ins are test scaffolding, not C2.

## Run

From the ozma-c2 worktree root:

```
cargo build --release -p ozma-controller-core --bin ozma-core-nodes-testserver
python3 ozma-controller-core/replay/run_candidate.py \
    --harness /applications/data/projects/ozma/tools/controller_migration/core_replay.py \
    --out /tmp/c2-replay
```

`target.json` is the harness `--target-config`. `target.sh` starts one server per
profile on 127.0.0.1:17391 (open), 17392 (auth) and 17393 (auth-fallback) with state
under `/tmp/ozma-c2-replay/<profile>`; it never uses port 7380. `internal_cmd` runs
`nodes_remove`, `state_export_cmd` prints the reverse export in the Python layout
(`node_tokens.json` and `nodes_meta.json` from the registry; `users.json` and
`scenarios.json` from the stand-ins; the JWT key, master key and mesh network file are
reported as present only, since other components own them). With the export the
harness compares state too, so A3 is not used.

## Judging

`run_candidate.py` runs the harness, then requires every remaining difference in a gate
scenario to be listed in `expectations/<scenario>.json` for that step and kind with its
D-fix, and checks the listed new behaviour (`expect` values on the candidate record,
`events_include`, `events_exclude`). Steps that differ only as a consequence of an
earlier D-fix step name that fix and say so in `candidate`. `scenarios/c2-*.json` are
candidate-only steps for behaviour the C0 scenarios do not reach (D2 host moves, D1
admin clearing, D7 on every field, D8 rotate/revoke of absent nodes, D4 heartbeat after
restart, D10 raw order). They run through the harness's own `run_scenario`.

Scenarios 09, 10 and 14 need users CRUD, seat groups, `my/seats` and supervisor routes
(C1, seats, status); they are reported, not judged.
