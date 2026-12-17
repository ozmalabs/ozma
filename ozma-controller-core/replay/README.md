# C2/C3 replay against the C0 baseline

`ozma-core-nodes-testserver` serves the C2 node routes (`ozma_controller_core::nodes::router`)
and the C3 focus route (`ozma_controller_core::focus::http::router`, `POST
/api/v1/nodes/{id}/activate`), plus stand-ins for the routes the C0 node scenarios also touch
(login, users create/me, status, events, scenarios, TURN and mesh-CA feed node-token checks;
see `src/bin/testserver/scaffold.rs`). The stand-ins are test scaffolding, not C2/C3. The
scenarios stand-in plays automation as specified for the port: it calls core
`focus.activate {node_id, scenario_id}` (or `set_unbound_scenario`) and announces the
scenario only on success. The server attaches a recording input-routing hook.

## Run

From the worktree root:

```
cargo build --release -p ozma-controller-core --bin ozma-core-nodes-testserver
python3 ozma-controller-core/replay/run_candidate.py \
    --harness /applications/data/projects/ozma/tools/controller_migration/core_replay.py \
    --out /tmp/c2-replay
```

`target.json` is the harness `--target-config`. `target.sh` starts one server per
profile on 127.0.0.1:17391 (open), 17392 (auth) and 17393 (auth-fallback) with state
under `/tmp/ozma-c2-replay/<profile>`; it never uses port 7380. `internal_cmd` runs
`nodes_remove`, `input_route` (the route the focus owner last delivered to the input hook,
its epoch and delivery count) and `focus_latency` (switch-latency p50/p99), `state_export_cmd` prints the reverse export in the Python layout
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
restart, D10 raw order). `scenarios/c3-*.json` cover the input route following focus, D5
on the route and status, D9 route and bound-scenario clearing, and D4 for an unbound
scenario. They run through the harness's own `run_scenario`.

N3: no C0 scenario sends a bearer on a heartbeat, so no baseline step changes; the
credential-less heartbeat with auth on is checked as `N3-parity` in `11-restart-recovery`
step 25. `scenarios/c3-02-heartbeat-token-auth.json` covers the heartbeat bearer with auth
on (own token 200, no bearer 200, another node's or a garbage token 401
`node_credential_required`, revoked 401 `node_token_revoked`, unknown node 404, across a
restart) and `c3-03-heartbeat-token-open.json` that auth off ignores it. The harness does
not record response headers; `ozma-node-action: drop-token` is checked in
`tests/heartbeat_token.rs`.

C3 expectations: `05-scenario-focus` differs at steps 11, 12, 16 and 17, all D5 (typed 409
for a scenario bound to an offline node; direct activation clears the active scenario).
`04-focus` has no differences; its expectation file and the `C3-parity` entries in 05 are
checks only.

Scenarios 09, 10 and 14 need users CRUD, seat groups, `my/seats` and supervisor routes
(C1, seats, status); they are reported, not judged.
