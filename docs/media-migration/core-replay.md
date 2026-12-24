# Local isolated core/legacy synthetic lifecycle replay check (2026-12-24)

## Full C0 replay (01–16)

**INT-1: FAIL. Separate strict proxy check: PASS.** Both targets completed
16 scenarios / 307 steps each. Direct Python had zero C0 comparison
differences. The only raw record mismatch was `14-status-events` steps 3–4:
both HTTP targets rejected the WebSocket upgrade (`accepted: false`, no
close code); the in-process baseline records 4001. C0 compares acceptance
and accepted first frames, so it does not establish rejection-code parity.

The integrated edge had 60 differences (21 known-defect, 39 error). The
unchanged judge explained 43 via C1/C2/C3 and rejected 17 body steps. All
17 differ solely in the 21 `stream_url` fields independently verified below.
**No unexplained non-proxy difference remains.** `10-auth-disabled` now has
zero differences, resolving all four state observations. The remaining
acceptance decision belongs to the gate owner; G-core stays open.

| Added C0 scenario | Steps | Explained by judge | Unexplained proxy step |
|---|---:|---|---|
| `09-users-scopes` | 45 | 7 (D3/D6, steps 35–37, 39–41) | 20 |
| `10-auth-disabled` | 14 | 0 | — |
| `12-node-removal` | 18 | 1 (D8, step 7) | 18 |
| `13-node-removal-auth` | 12 | 3 (D2, steps 7–8) | — |
| `14-status-events` | 22 | 0 | 22 |
| `15-node-fields` | 28 | 0 | 18 |
| `16-node-sessions-errors` | 15 | 0 | — |

The other nine match the historical table below. All five candidate-only
C2/C3 scenarios ran (97 steps); the sole unmet expectation was the already
listed unsupported `c3-01-focus-routing` step 27 (`focus_latency`). These
local process tests do not qualify live providers, host restart or cutover.

The full run supersedes the nine-scenario measurement below. It uses the
stock `run_replay.sh` with no scenario filter and the unchanged INT-1 judge.
Each target runs the same 307 C0 steps. The Python HTTP reference and the
legacy capability use the same archived `controller/` from
`937aeda0a1902c6242a4d8f7940bace17fb79d59` (Git tree `5785a991cd24e9d9540bfc37b8ef73004827840f`).
The offline locked debug rebuild used a shared working tree with concurrent
Rust edits (`ozma-capability/src/{host,leases}.rs`); these are build-time
hashes, not a clean-commit attestation:

- `ozma-controller`: `53ab3f01d64dc4b3ed5d089f50ab48a9819481cae7423da2087765a16f4a9984`
- `ozma-controller-auth`: `a3c166b002b50d468d06ecf32ee534809a3d109f18b07bcb5421b060f5e3d00a`

The full run used Python 3.13.16, private temporary HOME/TMPDIR, cleared environment,
and the runner's bubblewrap network and PID namespaces on loopback port 18490.
Evidence: `/tmp/opencode/core-all-WFyRocNV/run.log` and `gate/{direct,edge,extra,report.md}`
under that private directory. Keep the generated keys, tokens and state local.

Reproduce from the checkout root (the wrapper automates the build, fresh
directory, interpreter shim, stock replay, direct comparison and separate
strict check; it now also copies the binaries to protect reruns from concurrent builds):

```sh
export OZMA_GATE_PYTHON=/applications/data/projects/ozma/.venv/bin/python
export OZMA_GATE_SDK=/applications/data/projects/ozma-wt/sdk-b2/python/ozma-capability/src
export OZMA_GATE_WEBSOCKETS=/tmp/opencode/ozma-c4-python/websockets
export OZMA_GATE_WS_CLIENT=/usr/lib/python3/dist-packages/websockets
./ozma-controller/gate/int1/run_local_c0.sh
```

The wrapper prints the new evidence path and retains a failing gate exit
even if the independent URL check succeeds. Each WebSocket path names the
package directory itself; the temporary wrapper exposes only that package.
An initial run with 16.1.1 on both sides stopped at the intentional handshake
rejection in scenario 14 (direct HTTP 403, edge 401): that client raises `InvalidStatus`, while the unchanged
harness handles `InvalidStatusCode`. The full run uses client 10.4 for
the harness and 16.1.1 for uvicorn. The venv itself is unchanged.
The runner requires `bwrap`, a working local Cargo cache and a clean tracked
`controller/` tree. No live provider, production state, baseline, judge,
approval or production code change is involved.

### Full-suite checks

The first complete run (`/tmp/opencode/core-all-aJOZgC6M/gate/report.md`)
found four additional state differences at `10-auth-disabled` steps 3, 4,
9 and 13. The open profile starts without a user file, but this scenario
creates, logs in as, then deletes a named user. `target.sh export` previously
looked only in the legacy directory for open profiles. It now reads the
authoritative core users and lock when the file exists in open mode. Auth
and fallback still require that file; direct Python observation is unchanged.

```sh
GATE=/tmp/opencode/core-all-WFyRocNV/gate
"$OZMA_GATE_PYTHON" ozma-controller/gate/int1/check_proxy_differences.py --all-c0 --gate "$GATE"
TMPDIR=/tmp/opencode "$OZMA_GATE_PYTHON" -m unittest -q \
  ozma-controller/gate/int1/test_export_state.py \
  ozma-controller/gate/int1/test_check_proxy_differences.py
# 32 tests passed
```

`--all-c0` adds four response checks to the historical 13 below:
`09` step 20 (guest list, hardware), `12` step 18 (list index 1, hardware),
`14` step 22 (guest detail, desktop), `15` step 18 (detail, hardware).
It also requires the exact D3 deleted-user denial (`09` step 40, 200 with
hardware origin → 401 authentication required), checks the six D4 fields,
and checks for URL drift in all other response bodies and WebSocket snapshots.
The harness compares event topics; the separate checker verifies the exact
proxy path and node identity on 37 core registration and four update events
using baseline response identities, independent of event order. The initial
raw comparison of event paths flagged these 41 changes because legacy
`node.online` and additional core topics have different payloads and indices.
The synthetic direct/capability/Rust gateway proxy scenario also passed
inside a separate bubblewrap namespace using the copied debug binaries.

Provenance remains stale: the harness's strict keys `a3_inventory_sha256`
and `controller_inventory_sha256` differ. The current 379-file inventory is
`456310251ba8b4f8dd8dc2987a2b60e7682207c7b75b57b1cfd51948e0b515dd`;
the saved inventory has 369 files. Harness and scenario hashes match.

## Earlier nine-scenario replay (historical)

Bounded, temporary-state-only run of the existing C0 core replay harness
(`tools/controller_migration/core_replay.py`, `ozma-controller/gate/int1/`)
against the integrated Rust core plus legacy capability, covering
registration, heartbeat, focus, token rotation and restart. This note records
the state-export fix, its focused tests, the rebuilt debug binaries, the
rerun results, the separate strict proxy-difference check and synthetic
proxy scenario, and the exact remaining differences/gaps. No live provider,
production state, baseline/acceptance edit, plan edit, sign-off or commit was
made by this work; no production code changed.

## Changes made for the measurement gap

Inspected call sites of `ozma-controller/gate/int1/export_state.py`: the only
caller is `ozma-controller/gate/int1/target.sh` (`export_state()`); the C0
target configs invoke that via `target.sh export`.

- `ozma-controller/gate/int1/export_state.py`: added explicit
  `--core-users PATH` core mode. It validates and exports the authoritative
  C6 core-owned `users.json` (and its `users.json.lock` sibling when present)
  as `users.json`, overriding any legacy copy in the controller directory.
  Missing path, non-file, unreadable file, malformed JSON or invalid shape
  (`users` not a list, non-object entry, missing/non-string `id`/`username`,
  non-object `zone`) exits 2 with stderr and no stdout state. Without
  `--core-users`, the legacy controller-directory observation is unchanged
  for the Python baseline. The validated bytes are written verbatim and the
  temporary export files are explicitly made private (0600): `_read_state_dir`
  records `stat().st_mode & 0o777`, so a fresh destination created without an
  explicit mode would otherwise follow the caller's umask (0644/0664) and
  diverge from the prior 0600 export.
- `ozma-controller/gate/int1/target.sh`: edge auth/auth-fallback exports pass
  `--core-users "$RUN/core/core/users.json"`; edge open and direct targets
  retain legacy observation (the open baseline has no `users.json`).
- New `ozma-controller/gate/int1/test_export_state.py`: 7 focused tests
  covering legacy observation, authoritative core override plus lock,
  missing core users, malformed JSON, malformed shapes, private mode with no
  legacy copy (umask 022) and private mode overriding a legacy copy's mode.

Focused test command and result:

```sh
cd /applications/data/projects/ozmadev/ozma-integration-20261218
/applications/data/projects/ozma/.venv/bin/python -m unittest -v \
  ozma-controller/gate/int1/test_export_state.py
# Ran 7 tests in 0.442s - OK
```

Sanity check against the previous run's edge auth state exported authoritative
`users.json` at mode `0600` with its lock at `0600`, matching the prior replay
snapshot; no broad replay was needed for the permission fix.

## Snapshot, rebuild and run commands

| Item | Value |
|---|---|
| Source/HEAD at rebuild and run start | `f11fb4c1d09672509f038ecf90529e81c8cc9afb`; controller tree hash `c39fc4e0a22e11f080ca1cc570c60cb0d65d0a74351f627d785fb82988bf275d` |
| Rebuild command | `cargo build --locked --offline -p ozma-controller -p ozma-controller-auth --bins` (finished dev in 20.20 s) |
| Rebuilt edge binary | `target/debug/ozma-controller`, mtime `2026-12-24 15:10:10 +1100`, SHA-256 `3b47b88503fa2596e328b917384477a9fe3b6e36bb37229c8ede7aed1d13d3f8` |
| Rebuilt JWT tool | `target/debug/ozma-controller-auth`, mtime `2026-12-24 15:09:57 +1100`, SHA-256 `d45b0ba1e5ad513073c85580433a0327741b7ef2339600dd272e68fc0008508e` |
| Python SDK source | `/applications/data/projects/ozma-wt/sdk-b2/python/ozma-capability/src` (legacy connected at ABI minor 3) |
| Interpreter | `/applications/data/projects/ozma/.venv/bin/python` (3.13.16), via a temporary wrapper adding only `websockets` 16.1.1 from `/tmp/opencode/ozma-c4-python` (requested venv lacks `websockets`; system 10.4 is incompatible with uvicorn 0.55) |
| Isolation | `bwrap --dev-bind / / --dev /dev --tmpfs /run --tmpfs /var/lib --unshare-net --unshare-pid --die-with-parent --proc /proc`, loopback port `18490`, temporary state under `/tmp/opencode/core-replay-targeted-20261224-r2` |
| Output | `/tmp/opencode/core-replay-targeted-20261224-r2/` (`direct/`, `edge/`, `report.md`); log `/tmp/opencode/core-replay-targeted-20261224-r2.log` |

Concurrent workspace commits after the rebuild/run started (`92030389c`,
`d7fb044a1`) were not part of this run; `git diff f11fb4c1d d7fb044a1 --
controller` is empty. No release binary or full system gate was run.

Run command (same temporary wrapper as before, restricted to the nine
lifecycle scenarios; candidate-only C2/C3 extra scenarios were not rerun this
round to keep it bounded):

```sh
REPO=/applications/data/projects/ozmadev/ozma-integration-20261218
GATE=/tmp/opencode/core-replay-targeted-20261224-r2
SCENARIOS='01-register-profiles 02-reregister 03-heartbeat 04-focus 05-scenario-focus 06-node-token-auth 07-node-token-open 08-token-fallback 11-restart-recovery' \
RUN_EXTRA=0 \
/tmp/opencode/ozma-core-replay-tools/run_targeted.sh "$GATE"
```

The wrapper used the existing `ozma-controller/gate/int1/target.sh`,
`int1_app.py`, `export_state.py`, `judge.py` and C0 scenarios/baselines; the
only judge change was restricting `ALL` to the nine selected scenarios.

## Results after the export fix and rebuild

- Direct Python reference over HTTP: **0 disallowed and 0 known-defect
  differences** for all nine scenarios.
- Integrated Rust core plus legacy edge: **GATE FAIL (targeted subset)** due
  to **13 unexplained body steps (17 `stream_url` leaf changes)**. Total edge
  differences are 45: 15 known-defect and 30 error; the existing judge accepts
  32 (15 known-defect + 17 error D-fix differences) and rejects the 13 proxy
  URL steps. **0 expectation failures** now (previously 4 in
  `11-restart-recovery` steps 9, 10 and 31); the export fix removed the missing
  `users.json`/`users.json.lock` state differences in `06`, `08` and `11`
  (`08-token-fallback` and `07-node-token-open` now have 0 differences).

| Scenario | Steps | Total diffs | Known-defect | Error | Accepted/explained | Unexplained proxy steps | Judge expectation failures |
|---|---:|---:|---:|---:|---:|---|---:|
| `01-register-profiles` | 18 | 4 | 1 | 3 | 1 (D7) | 11, 12, 14 | 0 |
| `02-reregister` | 16 | 4 | 0 | 4 | 0 | 4, 8, 10, 16 | 0 |
| `03-heartbeat` | 9 | 3 | 1 | 2 | 1 (D7) | 2, 4 | 0 |
| `04-focus` | 11 | 2 | 0 | 2 | 0 | 3, 5 | 0 |
| `05-scenario-focus` | 17 | 4 | 2 | 2 | 4 (D5) | - | 0 |
| `06-node-token-auth` | 30 | 9 | 7 | 2 | 8 (D1, D2) | 30 | 0 |
| `07-node-token-open` | 13 | 0 | 0 | 0 | 0 | - | 0 |
| `08-token-fallback` | 8 | 0 | 0 | 0 | 0 | - | 0 |
| `11-restart-recovery` | 31 | 19 | 4 | 15 | 18 (D2, D4, D8) | 28 | 0 |

The candidate records still show Python-only `expect_ok` false flags at
`05` steps 11/12/16 and `11` steps 13/14/15/16/17/24/26 (the intentional
D-fixes); the candidate-specific expectation checks all pass.

### Exact accepted differences (C2/C3 D-fixes)

- `01` step 10: status 500 -> 400 (D7).
- `03` step 9: status 500 -> 422 (D7).
- `05` steps 11/12 (known-defect) and 16/17 (error): D5 typed failure/stale
  scenario state.
- `06` steps 15 body+state, 16 body, 17 status, 20 body+state, 21 status
  (D1/D2); step 28 status 404 -> 401 (D1, error).
- `11` steps 2 body+state, 3/4/5/7/9/10 state (D2); steps 13/14 body, 15
  status, 17 status (D4); steps 16/18 status, 24 body, 31 state (D8); steps
  26/30 body (D4).

### Exact unexplained differences: proxy `stream_url`

All 13 judge-unexplained steps are body differences in `stream_url` only
(17 leaf values), with no other unexplained field difference:

| Scenario | Step | Nodes with changed `stream_url` |
|---|---|---|
| `01-register-profiles` | 11 | `hw-1`, `desk-1`, `minor-1`, `badmesh-1` |
| `01-register-profiles` | 12 | `hw-1` |
| `01-register-profiles` | 14 | `desk-1` |
| `02-reregister` | 4, 8, 10, 16 | `hw-1` |
| `03-heartbeat` | 2, 4 | `desk-1` |
| `04-focus` | 3, 5 | `hw-1` |
| `06-node-token-auth` | 30 | `hw-1` |
| `11-restart-recovery` | 28 | `hw-1`, `desk-1` |

Classified and separately validated against the exact expected safe proxy for
each node:

- Baseline/direct value: direct node authority URL, e.g.
  `http://192.0.2.10:7382/stream/stream.m3u8`.
- Candidate edge value for every node equals
  `/api/v1/streams/<quote(node_id, safe='')>/hls/stream.m3u8`, e.g.
  `/api/v1/streams/hw-1._ozma._udp.local./hls/stream.m3u8`.
- For all 17 leaf values the exact equality check passed and each candidate
  URL is a relative path with no scheme, netloc, query, fragment, `..`,
  backslash or double slash. No baseline, acceptance file or production code
  was edited or suppressed for these differences. They arise from the
  capability-mode proxy `stream_url` behaviour in `controller/api.py`
  (`_core_proxy_stream_url`, media commit `fa9acc3a6`); the existing C0
  judge still treats them as unexplained errors, so the subset verdict remains
  FAIL pending an owner decision/expectation update. No unexplained non-proxy
  difference remains.

## Separate strict proxy-difference check

Added `ozma-controller/gate/int1/check_proxy_differences.py` (executable,
stdlib only). It is deliberately separate from `judge.py`, baselines,
acceptance files and production code:

```sh
cd /applications/data/projects/ozmadev/ozma-integration-20261218
./ozma-controller/gate/int1/check_proxy_differences.py \
  --gate /tmp/opencode/core-replay-targeted-20261224-r2
# PASS: exact 13 proxy steps / 17 stream_url fields verified; 3 known D4 steps / 6 fields validated
```

It tracks the actual unique expected scenario/step and field sets verified
(not hardcoded counts) and fails absent or duplicate expected steps/fields on
either side (including duplicate step indices and duplicate JSON keys). Each
candidate value must equal the exact per-node safe proxy
`/api/v1/streams/<quote(node_id, safe='')>/hls/stream.m3u8` and pass the
predicate: relative path only, no scheme/netloc/direct origin, no
query/fragment, no traversal `..`, backslash or double slash, exact encoded
node segment matching the node identity at that field path. Each baseline
value must be the matching direct node HLS origin. Every expected step is also
compared in full after removing only those exact `stream_url` paths, so no
status/events/state/body drift is allowed there.

Outside the 13 expected steps, arbitrary `stream_url` drift is rejected even
when the step has unrelated changes. Only the exact enumerated known D4
persisted-node changes are allowed, by scenario/step/path with node identity
and value validation: `11-restart-recovery` steps 13 and 30 (`/nodes/0` and
`/nodes/2` exact proxy URLs), and step 14 status node keys for `hw-1` and
`desk-1` (exact direct node origins); any extra, missing or unsafe URL there
fails.

New `ozma-controller/gate/int1/test_check_proxy_differences.py` has 18
positive/negative tests (exact positive fixture; rejection of direct origin,
traversal, wrong node, query, extra path, missing expected change, extra
proxy-only drift, arbitrary URL drift alongside unrelated changes, absent
expected step on both sides, duplicate expected step, duplicate expected JSON
field, missing expected field on both sides, unrelated change in a target
step, wrong node identity, unsafe/extra/missing known D4 drift, and URL
quoting predicate). Combined with the 7 export tests:

```sh
/applications/data/projects/ozma/.venv/bin/python -m unittest -q \
  ozma-controller/gate/int1/test_export_state.py \
  ozma-controller/gate/int1/test_check_proxy_differences.py
# Ran 26 tests in 1.144s - OK
```

## Separate synthetic scenario proving intentional behavior

Added `ozma-controller/gate/int1/proxy-stream-url-scenario.json` and
executable `ozma-controller/gate/int1/proxy_stream_url_scenario.py`. It runs
the synthetic scenario against the actual Python controller API in direct
mode and capability mode (`state.core_node_http` set, exercising
`_core_proxy_stream_url`), and against the actual integrated Rust gateway
(`target/debug/ozma-controller` plus legacy capability) in an isolated
temporary state directory on loopback:

Required environment: `OZMA_GATE_SDK` must point at the `ozma_capability`
source directory when the standard path
`REPO.parent/sdk-b2/python/ozma-capability/src` is absent (this checkout
needs it); optionally `OZMA_GATE_EDGE` / `OZMA_GATE_TOOL` override the default
`target/debug/ozma-controller` / `target/debug/ozma-controller-auth`
binaries. A missing Rust binary fails unless `--python-only` is passed
explicitly. The local gateway/tool receive only a minimal whitelisted
environment (no inherited secrets), and archive extraction uses
`filter="data"` where supported.

```sh
OZMA_GATE_SDK=/applications/data/projects/ozma-wt/sdk-b2/python/ozma-capability/src \
/applications/data/projects/ozma/.venv/bin/python \
  ozma-controller/gate/int1/proxy_stream_url_scenario.py
# PASS: synthetic proxy stream_url scenario (python-direct, python-capability, rust-gateway)
```

The scenario registers one proxyable HLS node (`stream_path=/stream/stream.m3u8`,
`api_port == stream_port`) plus port-mismatch and path-mismatch nodes, then
checks node list and detail responses. Python direct baseline exposes the
direct node origin; Python capability mode and the Rust gateway expose the
exact safe proxy URL for the proxyable node and omit `stream_url` for the
non-proxyable nodes, with no direct origin in node list/get responses.
Registration responses remain unchanged baseline behavior (not a proxy
differential field). Missing Rust binary fails with a clear error unless
`--python-only` explicitly skips it (verified both paths). This provides the
separate scenario step evidence for the intentional behavior required by the
migration plan without modifying the saved baselines, judge, acceptance files
or production code.

## Earlier subset gaps and limits (historical)

1. **Proxy URL acceptance gap remains open in the saved judge.** All 13
   unexplained judge differences are now verified by the separate strict
   check and synthetic Python/Rust scenario as the exact safe proxy values
   above; they were not suppressed and baselines/acceptance/judge/production
   were not edited. The saved `judge.py` verdict is therefore still FAIL
   pending an owner acceptance/expectation decision, and G-core remains open
   and not passed.
2. **Replay provenance is still stale** relative to the saved
   `baseline/provenance.json`: the baseline records 369 controller files and
   inventory `5b504329d0912e4873310925a8513af1de88dab55656b89b7a00d068fad3839e`;
   the run snapshot has 379 controller files (tree hash above). This did not
   affect the direct Python reference (0 differences) but remains metadata
   drift.
3. **Scope limits.** Only the nine lifecycle-focused C0 scenarios ran; the
   five candidate-only C2/C3 scenarios (which passed except the documented
   unsupported `c3-01` step 27 in the previous round), scenarios 09/10/12-16,
   C5 import/export, full C6 gate, live nodes/providers, production state,
   host restart and a formal G-core cutover gate were not rerun here. The
   restart is a local controller process stop/start on temporary state.
4. **Environment/source notes.** The requested venv lacks `websockets`, so a
   temporary 16.1.1 shim was used; rebuilt debug binaries cover source
   `f11fb4c1d` (later concurrent docs/media commits did not change the
   controller tree or these crates). No release build, commit or sign-off is
   claimed.
