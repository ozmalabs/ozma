# A3 core → video-streams RPC on `/api/v1/nodes` and `/api/v1/nodes/{node_id}`

Status: **resolved in the working tree by the pure core proxy predicate
(option 1).** The ownership gate no longer needs a core → video-streams rpc.
No generated artifacts or candidate outputs were overwritten.

## Original failure

A3 regeneration reported `core_rpc=2` on the two core-owned node registry
paths:

- `/api/v1/nodes` (`list_nodes`) reached `stream` via
  `streams.stream_url(...)` / `streams.stream_type(...)`.
- `/api/v1/nodes/{node_id}` (`get_node`) reached `stream` the same way.

`stream` is owned by video-streams, while the routes are core-owned registry
routes. In capability mode this was a real synchronous core → capability call:
the guard `state.core_node_http is not None` is exactly gateway/capability
mode, and the Python `StreamManager` call decided whether to advertise the
controller HLS proxy URL.

## Implemented fix

`controller/api.py` now defines a private pure helper,
`_core_proxy_stream_url(node)`, next to `list_nodes`/`get_node`. It matches
`ozma-controller-core/src/nodes/info.rs` `NodeInfo::proxy_stream_url()`:

- `node.stream_path == "/stream/stream.m3u8"` (exact string);
- `stream_port` and `api_port` are both strict integers (booleans, strings
  and floats rejected), equal to each other, and in `1..65535`;
- the node id is UTF-8 percent-encoded with `urllib.parse.quote(node_id, safe="")`,
  returning `/api/v1/streams/<encoded-id>/hls/stream.m3u8`.

`list_nodes` and `get_node` still remove any node-model `stream_url` in
capability mode, so a direct authenticated node origin is never emitted.
They advertise only the controller-relative HLS proxy URL produced by the
helper. Direct-Python rollback (`state.core_node_http is None`) keeps its
previous `NodeInfo.to_dict()` behavior unchanged.

No ownership resolution note, split, submodule exception, or gate suppression
was added. `stream` remains owned by video-streams.

## Regression coverage

- `tests/unit/controller/test_node_api_token_proxy.py`:
  - existing capability stream-discovery / HLS proxy cases updated so core
    list/detail advertise the pure proxy URL while legacy `StreamManager`
    listing behavior is unchanged;
  - parity/refusal cases for id percent-encoding, port bounds (`1`, `65535`),
    exact-path mismatches, invalid/mismatched/bool/string/float ports, no
    direct origin in responses, and preserved direct-Python behavior.
- `tests/unit/test_a3_core_video_streams_ownership.py`:
  - guard that the two paths stay core-owned without resolution notes and
    no blanket exceptions on `stream`;
  - guard that `list_nodes`/`get_node` do not load `streams`, call
    `_core_proxy_stream_url`, and that the helper emits no direct origin.

## Isolated ownership verification

Verified with the A3 generators in a temporary copy outside the repository
(no real `docs/controller-migration/*` generated outputs touched):

```sh
# copy controller/**/*.py, docs/openapi-controller.json,
# docs/controller-migration, tools/controller_migration,
# scripts/gen-controller-openapi.py into /tmp/opencode/a3-diag-verify
cd /tmp/opencode/a3-diag-verify
python3 tools/controller_migration/openapi_working_tree.py
python3 tools/controller_migration/ownership_map.py
python3 tools/controller_migration/callback_graph.py
python3 tools/controller_migration/capability_map.py
```

Observed after the fix (controller inventory `03c46b749200` in the isolated
copy, with the media candidate's reviewed/inferred module rows applied there
only):

- `ownership_map.py`: `union_paths=968 owned=968 multi_owner=28 core_rpc=0 gate=pass`
- `callback_graph.py`: `gate=pass`
- `capability_map.py`: `union_paths=968 cycles=0 core_rpc=0 gate=pass`

The two paths no longer reach `stream` or have any resolution entry.

Relevant Python tests passed:

- `tests/unit/controller/test_node_api_token_proxy.py`: 454 passed.
- `tests/unit/controller/test_node_api_token_direct.py` +
  `tests/unit/controller/test_api_governance.py`: 48 passed.
- `tests/unit/controller/test_core_node_http.py`: 28 passed.
- `tests/unit/controller/test_stream_codec_proxy.py`: 11 passed.
- `tests/unit/test_a3_core_video_streams_ownership.py`: 2 passed.
- Rust reference `cargo test -p ozma-controller-core nodes::info::tests --lib`:
  4 passed.

Focused C6 gateway/rollback gate (isolated `/tmp/opencode/c6-focused-gateway-rollback`,
`test_node_api_token_proxy.py` only, local node coverage, no live services)
passed with `OZMA_GATE_SDK=/applications/data/projects/ozma-wt/sdk-b2/python/ozma-capability/src`,
the project venv, `OZMA_GATE_EDGE=target/debug/ozma-controller`,
`OZMA_C6_FROM_WORKTREE=1`, and a temp `OZMA_CONTROLLER_MASTER_KEY_FILE`
(needed because the copied repo has no `controller/state/controller-master.key`):

- base: 22 passed, 0 failed
- core: 20 passed, 2 expected `replaced` failures
  (`test_direct_python_audio_node_selection_keeps_rollback_scope_policy`,
  `test_direct_python_stream_discovery_retains_advertised_node_url`)
- C6 owner tests: 5 passed, 8 guard refusals
- judge: 25 pass, 2 replaced, 0 failures, **GATE PASS**

The standalone `ozma-controller/gate/c6_node_token_mirror.py` now passes. The
missing core-event subscription bridge is implemented in
`controller/gql/subscriptions.py` (`CoreDispatchedEvent`, `route_core_event`,
and direct core node/focus event handling), and `controller/graphql_api.py`
binds `app_state.core_event_dispatch` to `route_core_event` and
`app_state.graphql_event_dispatch` to `route_event` only when the opt-in
GraphQL router is created. Router creation does not start a second reader of
`AppState.events`; `api.py`'s single event pump remains the sole queue reader
and routes unmarked rollback events through the bound `graphql_event_dispatch`
while suppressing marked core copies. Focused verification passed:
`tests/unit/controller/test_graphql_subscriptions.py` (28 passed) and
`ozma-controller/gate/c6_node_token_mirror.py` (PASS).

## Candidate rerun coordination

Rerun `scripts/prepare_media_contract.py` into a fresh isolated output
directory after the concurrent media work settles, so its isolated copy
picks up this `controller/api.py` change and regenerates candidate A3
outputs. Do not promote generated artifacts from local verification.
