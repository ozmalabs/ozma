# Local isolated core/legacy synthetic lifecycle replay check (2026-12-24)

Bounded, temporary-state-only run of the existing C0 core replay harness
(`tools/controller_migration/core_replay.py`, `ozma-controller/gate/int1/`)
against the integrated Rust core plus legacy capability, covering
registration, heartbeat, focus, token rotation and restart. This note records
the state-export fix, its focused tests, the rebuilt debug binaries, the
rerun results and the exact remaining differences/gaps. No live provider,
production state, baseline/acceptance edit, plan edit, sign-off or commit was
made; no production code changed.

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

## Gaps and limits

1. **Proxy URL acceptance gap remains open.** All 13 unexplained differences
   are the classified exact safe proxy values above; they were not suppressed
   and baselines/acceptance were not edited. The existing judge verdict is
   therefore FAIL.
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
