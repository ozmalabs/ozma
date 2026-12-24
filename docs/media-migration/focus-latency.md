# Focus latency: isolated C3 and INT-1 measurements (2026-12-24)

**Core test server: PASS, 27 steps, zero failed expectations.**
**Integrated HTTP: 500 alternating activations, 0 stale status reads.**
The [INT-1 replay](core-replay.md) still has an unsupported internal operation
at `c3-01-focus-routing` step 27. Neither result changes its verdict.

## What step 27 measures

`ozma-controller-core/src/bin/testserver/main.rs` exposes `focus_latency`
through the test server's internal command. `FocusOwner::activate` records
elapsed time on successful registry commits; a new owner starts with an
empty recorder (`ozma-controller-core/src/focus/mod.rs`). The original open
scenario restarts the process at step 22, checks the persisted idle scenario,
activates hardware once at step 24, then checks status and the recording
input hook. Step 27 returned:

```json
{"count":1,"window":1,"max_us":77.3,"p50_us":77.3,"p99_us":77.3}
```

The exact expectations are `count: 1` and `window: 1`. All three times
describe the same sample. There is no latency threshold or meaningful tail
estimate from this step. The core server uses stand-ins for legacy routes.

`ozma-controller/gate/int1/target.sh` handles `nodes_remove` and `input_route`
but returns an unavailable-operation error for `focus_latency`, as documented
in `expected-differences.json`. The integrated binary lacks an operator
interface to read `FocusOwner::latency()`. Verifying those counters on the
integrated process would require such an interface and target support.

## Integrated measurement

The unchanged `run_focus_latency.sh` registered C0 `hardware` and `vm`
fixtures (`hw-1._ozma._udp.local.`, `vm-1._ozma._udp.local.`) on a fresh
open target. For each alternating `POST /api/v1/nodes/{id}/activate`, the
client immediately read `GET /api/v1/status` through the legacy registry
mirror and compared `active_node_id` with the requested ID.

| Client duration (ms) | p50 | p99 | max |
|---|---:|---:|---:|
| Activate | 1.260 | 3.180 | 6.702 |
| Status after activation | 8.126 | 17.383 | unreported |

These timings include loopback HTTP and response decoding. The separate
wrapper requires all 500 switches and zero stale reads; the stock script
reports timings without a pass threshold. This is a single debug run on a
shared host, with synthetic route observations only. It does not measure
device delivery, qualify live providers, or establish release performance.

## Reproduction and evidence

From the checkout root, with a populated offline Cargo cache, bubblewrap,
and the external WebSocket package available:

```sh
export OZMA_GATE_PYTHON=/applications/data/projects/ozma/.venv/bin/python
export OZMA_GATE_SDK=/applications/data/projects/ozma-wt/sdk-b2/python/ozma-capability/src
export OZMA_GATE_WEBSOCKETS=/tmp/opencode/ozma-c4-python/websockets
./ozma-controller/gate/int1/verify_focus_latency.sh
```

The executable builds locked offline debug binaries (`CARGO_BUILD_JOBS=2`,
300 s limit), copies them into a fresh private directory and runs each target
under a 120 s limit with a cleared environment, private HOME/TMPDIR, isolated
network and PID namespaces, fresh `/dev` and loopback only (17391 core,
18490 integrated). No host input, live devices, external network or production
state were used. The interpreter was Python 3.13.16 with a temporary import
path for websockets 16.1.1. `judge.py extra` runs the unchanged scenario copy
via the C0 harness and `ozma-controller-core/replay/target.json`; the wrapper
checks each declared expectation because `extra` itself exits zero for
reported expectation failures. No judge, baseline or exception list changed.

Successful run (exit 0): `/tmp/opencode/focus-hRqJ09OP/`, files
`result/c3-01-focus-routing.json`, `result/summary.json`,
`http/focus-latency.json` and `source.txt` (also hashes the harness, wire and
stock HTTP runner). Keep this directory private: it contains synthetic keys
and tokens. The initial run `focus-10a6nQAf` failed the HEAD stability check
and was discarded from the results above. The rerun used the shared Cargo
cache and verified identical HEAD and archived controller tree IDs before
and after testing; this is not an independent clean build attestation.

| Input | Git ID or SHA-256 |
|---|---|
| HEAD | `2866c3ebfa9c41a79e8048216a8bda0d25365c25` |
| HEAD:controller | `c4c7b0b52803576d511a73343b0a61bcb8ccd8eb` |
| Original C3 scenario copy | `68d7b1d6eafc4a9ce44154d19fac4fbc0d7688f425763c1e2d2b6f4d380a0a8d` |
| ozma-core-nodes-testserver | `9e452b12be9d5fd8941d00cea88da3238a49e73c7c078a937dc759c886dc5f02` |
| ozma-controller | `ebe6d1fde32a48a30cd46a09f5e5dfe57e892ef753bff032be62c7a562afdab8` |
| ozma-controller-auth | `6571eb2b63c5428f37ee3356e70556ea5c91a3b83e5e4c702192e73061ec81f5` |
