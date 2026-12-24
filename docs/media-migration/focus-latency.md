# Focus latency: isolated C3 and INT-1 measurements (2026-12-24)

**Integrated Rust controller (test build): PASS, 27 steps, zero failed
expectations**, including `c3-01-focus-routing` step 27. The separate core
test server also passed all 27 steps. The ordinary integrated binary completed
500 alternating HTTP activations with zero stale status reads.

## What step 27 measures

`ozma-controller-core/src/bin/testserver/main.rs` exposes `focus_latency`
through the test server's internal command. `FocusOwner::activate` records
elapsed time on successful registry commits; a new owner starts with an
empty recorder (`ozma-controller-core/src/focus/mod.rs`). The original open
scenario restarts the process at step 22, checks the persisted idle scenario,
activates hardware once at step 24, then checks status and the recording
input hook. Integrated step 27 returned:

```json
{"count":1,"window":1,"max_us":139.091,"p50_us":139.091,"p99_us":139.091}
```

The exact expectations are `count: 1` and `window: 1`. All three times
describe the same sample. There is no latency threshold or meaningful tail
estimate from this step. The separate core server uses stand-ins for legacy
routes and recorded one sample of 64.111 µs.

## Test-only integrated recorder access

`ozma-controller/src/server/focus_replay.rs` is an ignored Rust library test.
It calls the integrated `server::start` with the INT-1 arguments and uses
`Controller::run_until` for ordered SIGTERM shutdown. Under `cfg(test)` only,
the returned controller holds a clone of `core.nodes.focus`, the same `Arc`
used for live requests in that process. A connection to `focus.sock` inside
the private run directory reads a fresh serialization of `owner.latency()`.
The listener starts with the test process and is removed at shutdown. It
accepts no commands. A missing socket or malformed response fails the run.

`gate/int1/focus_target.py` launches the test executable and handles only the
`focus_latency` observation. The stock `target.sh` still handles reset,
restart, state export, `nodes_remove`, `input_route` and stop. The same
scenario file runs on each target. The integrated replay uses the archived
Python controller and `int1_app:app` legacy worker. It exercises the Rust
library startup and routes, bypassing the production CLI entry point and
its SIGHUP handling. No public route, descriptor, or capability registration
changes. The ordinary binary and stock [INT-1 replay](core-replay.md) still
lack this test operation; their exception list and verdict are unchanged.

The recorder includes validation, in-memory installation, event publication
and route delivery. It excludes the asynchronous focus state write. HTTP
timings below are independent and never feed the recorder check.

## Integrated measurement

The unchanged `run_focus_latency.sh` registered C0 `hardware` and `vm`
fixtures (`hw-1._ozma._udp.local.`, `vm-1._ozma._udp.local.`) on a fresh
open target. For each alternating `POST /api/v1/nodes/{id}/activate`, the
client immediately read `GET /api/v1/status` through the legacy registry
mirror and compared `active_node_id` with the requested ID.

| Client duration (ms) | p50 | p99 | max |
|---|---:|---:|---:|
| Activate | 1.113 | 1.673 | 6.418 |
| Status after activation | 7.222 | 15.359 | unreported |

These timings include loopback HTTP and response decoding. The separate
wrapper requires all 500 switches and zero stale reads; the stock script
reports timings without a pass threshold. This is a single debug run on a
shared host, with synthetic route observations only. It does not measure
device delivery, qualify live providers, or establish release performance.

## Reproduction and evidence

From the checkout root, with a populated offline Cargo cache, bubblewrap,
and the external WebSocket package available:

```sh
export TMPDIR=/tmp/opencode
export OZMA_GATE_PYTHON=/applications/data/projects/ozma/.venv/bin/python
export OZMA_GATE_SDK=/applications/data/projects/ozma-wt/sdk-b2/python/ozma-capability/src
export OZMA_GATE_WEBSOCKETS=/tmp/opencode/ozma-c4-python/websockets
./ozma-controller/gate/int1/verify_focus_latency.sh
```

The executable builds locked offline debug binaries (`CARGO_BUILD_JOBS=2`,
300 s limit), copies them into a fresh private directory and runs each target
under a 120 s limit with a cleared environment, private HOME/TMPDIR, isolated
network and PID namespaces, fresh `/dev` and loopback only (17391 core,
18491 integrated test, 18490 stock HTTP). No host input, live devices, external network or production
state were used. The interpreter was Python 3.13.16 with a temporary import
path for websockets 16.1.1. `judge.py extra` runs the unchanged scenario copy
via the C0 harness with `ozma-controller-core/replay/target.json` for core
and `integrated/target.json` for the test build. The wrapper
checks each declared expectation because `extra` itself exits zero for
reported expectation failures. No judge, baseline or exception list changed.

Successful run (exit 0): `/tmp/opencode/focus-cpIAZlid/`. Both
`integrated/result/` and `result/` contain `c3-01-focus-routing.json` and
`summary.json`. `integrated/run-edge-open/target.log` confirms two successful
Rust test processes across restart. See also `http/focus-latency.json` and
`source.txt` for hashes and working tree status. Keep this directory private:
it contains synthetic keys and tokens. HEAD and the archived controller tree
were stable across the run. The build used the shared Cargo cache and a
working tree with concurrent changes including `ozma-capability` edits.
The hashes identify this run; HEAD alone cannot reproduce the binaries.

| Input | Git ID or SHA-256 |
|---|---|
| HEAD | `c060cc881024d05403bd9dc836d695a80a92088b` |
| HEAD:controller | `9479b15c3e14121ef34697c08de36c3d6e4dadc9` |
| Original C3 scenario copy | `68d7b1d6eafc4a9ce44154d19fac4fbc0d7688f425763c1e2d2b6f4d380a0a8d` |
| Integrated Rust test executable | `5e080734da5b01be538d4ac13556c55f9d44d876af686d3553b770e5f6beed32` |
| ozma-core-nodes-testserver | `d74e16cec1dc10ba4e0199a5f184b39806fc522248e918d2388fd8f06f77fd86` |
| ozma-controller | `b939fbbbe289c9417d57a8e6992b958da899165623c79b82cd115597287918fe` |
| ozma-controller-auth | `d73dce8b86c6146672afdce2c2711a523cacf485b284ca9e8eb30568314d0edb` |
