# B3 gate results

Recorded 2026-12-15 on branch `controller-migration/b3-edge` (on B1
`e2ef9ea53`), release build, with `gate/run_gate.sh` (bubblewrap sandbox:
own network and PID namespace, minimal `/dev`, tmpfs `/run` and `/var/lib`,
port 18380, controller copied from `HEAD`, `PYTHONHASHSEED=0`). Controller
interpreter `/usr/bin/python3` 3.12 (uvicorn 0.42, websockets 10.4); SDK
sdk-b2 at `78697b6`. Runs, in order: direct, edge, direct; then the same
with `OZMA_AUTH=1`. A JSON leaf that differs between the two direct runs is
volatile. The host was loaded (load average 7 to 9 on 24 cores), so the
latency numbers are noisy; three earlier runs gave sequential added p99 of
+2.3, +4.5 and +4.6 ms.

## Auth off


- /openapi.json identical through the edge: True (925 paths, 731653 bytes, status 200)
- sampled routes: 85 across 23 capabilities: {'exact': 82, 'volatile-only': 3}
- parameterised samples for capabilities without a safe parameter-free GET: [('/api/v1/nodes/parity-node._ozma._udp.local./apps', 502), ('/api/v1/nodes/parity-node._ozma._udp.local./buses/b3-gate', 404), ('/api/v1/nodes/parity-node._ozma._udp.local./connect/peers', 502)]
- capabilities with no GET route served by this controller revision: ['media', 'plugins', 'voice']
- edge case /: exact (status 200)
- edge case /api/v1/events: exact (status 404)
- edge case /api/v1/no%20such: exact (status 404)
- edge case /api/v1/nodes/: exact (status 404)
- edge case /no/such/path: exact (status 404)
- edge case /ui: exact (status 404)
- edge case /ui/: exact (status 404)
- edge case DELETE /health: exact (status 405)
- node register: volatile-only (status 200)
- node heartbeat: exact (status 200)
- node turn_credentials: exact (status 503)
- registered node listed through the edge: True
- event WebSocket: edge {'closed': True, 'events': ['node.online'], 'first_bytes': 713, 'first_type': 'snapshot', 'probe_event': 'node.online'} / direct {'closed': True, 'events': ['node.online'], 'first_bytes': 713, 'first_type': 'snapshot', 'probe_event': 'node.online'}: same

| mix | direct p50 | edge p50 | direct p99 | edge p99 | added p99 |
|---|---|---|---|---|---|
| sequential (4 routes) | 0.73 ms | 2.74 ms | 1.66 ms | 5.41 ms | +3.75 ms |
| concurrent, 16 clients | 11.74 ms | 41.22 ms | 127.13 ms | 150.19 ms | +23.07 ms |
| /openapi.json | 8.45 ms | 27.90 ms | 9.99 ms | 29.90 ms | +19.91 ms |
|   /api/v1/nodes | 0.69 ms | 2.66 ms | 1.23 ms | 4.72 ms | +3.49 ms |
|   /api/v1/nodes/heartbeat | 1.07 ms | 3.56 ms | 1.82 ms | 6.82 ms | +5.01 ms |
|   /api/v1/status | 0.69 ms | 2.65 ms | 1.20 ms | 4.95 ms | +3.75 ms |
|   /health | 0.62 ms | 2.57 ms | 1.02 ms | 4.55 ms | +3.53 ms |

concurrent throughput: direct 727 req/s, edge 368 req/s

GATE PASS

## Auth on (`OZMA_AUTH=1`, bearer token from `/api/v1/auth/token`)


- /openapi.json identical through the edge: True (925 paths, 731653 bytes, status 200)
- sampled routes: 85 across 23 capabilities: {'exact': 82, 'volatile-only': 3}
- parameterised samples for capabilities without a safe parameter-free GET: [('/api/v1/nodes/parity-node._ozma._udp.local./apps', 502), ('/api/v1/nodes/parity-node._ozma._udp.local./buses/b3-gate', 404), ('/api/v1/nodes/parity-node._ozma._udp.local./connect/peers', 502)]
- capabilities with no GET route served by this controller revision: ['media', 'plugins', 'voice']
- edge case /: exact (status 200)
- edge case /api/v1/events: exact (status 404)
- edge case /api/v1/no%20such: exact (status 404)
- edge case /api/v1/nodes/: exact (status 404)
- edge case /no/such/path: exact (status 404)
- edge case /ui: exact (status 404)
- edge case /ui/: exact (status 404)
- edge case DELETE /health: exact (status 405)
- node register: volatile-only (status 200)
- node heartbeat: exact (status 200)
- node turn_credentials: exact (status 401)
- registered node listed through the edge: True
- auth bad_bearer: exact (status 401)
- auth bearer: exact (status 200)
- auth no_credentials: exact (status 401)
- event WebSocket: edge {'closed': True, 'events': ['node.online'], 'first_bytes': 713, 'first_type': 'snapshot', 'probe_event': 'node.online'} / direct {'closed': True, 'events': ['node.online'], 'first_bytes': 713, 'first_type': 'snapshot', 'probe_event': 'node.online'}: same
- event WebSocket without token: edge {'handshake_status': 403} / direct {'handshake_status': 403}

GATE PASS

## Controller unit suite

`tests/unit/controller` (3962 tests) on this branch's `controller/`, which
B3 does not change (`git diff 2a661979f -- controller tests` is empty), in
a network namespace with a temporary `HOME`, interpreter
`/applications/data/projects/ozma/.venv/bin/python` 3.13:
3877 passed, 41 skipped, 45 failed. All 45 failures are
`FileNotFoundError` on `sdk/spec/...`: the `sdk/` gitlink is not checked
out in the worktree. The six affected files pass (95 passed, 32 skipped)
in a `git archive` copy with `sdk/` at the pinned `549db9b`. The suite does
not use the edge.
