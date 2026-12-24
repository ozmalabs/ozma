# Provisional G-core replay — 2026-12-24

**Python recapture: PASS in isolation. G-core remains open.** Approval is
deferred. The authoritative [provenance is still stale](replay-provenance.md).
No records, generated inputs, acceptance rules or judge in the checkout were
replaced. This exercise uses only disposable synthetic state.

## Reproduce

From `4d6f2f4de77c46130944829738e45e0ca78d8bb9` with the wrapper present:

```sh
export TMPDIR=/tmp/opencode CARGO_BUILD_JOBS=2
export OZMA_GATE_SDK=/applications/data/projects/ozma-wt/sdk-b2/python/ozma-capability/src
export OZMA_GATE_WEBSOCKETS=/tmp/opencode/ozma-c4-python/websockets
export OZMA_GATE_WS_CLIENT=/usr/lib/python3/dist-packages/websockets
../ozma/.venv/bin/python -B -m unittest discover -s ozma-controller/gate/int1 -q
../ozma/.venv/bin/python -B ozma-controller/gate/int1/provisional_replay.py \
  /tmp/opencode/ozma-media-review.1FFgZfA8 --integrated
```

Omit `--integrated` for Python alone. Each invocation prints a new private
directory. The temporary Git clone shares read-only object access with the
source repository; keep the original available during execution. The wrapper
reruns the inventory review, selects **default**, and copies only the two
generated inputs consumed by C0 (`capabilities/core/core.json` and
`docs/controller-migration/capability-map.json`). It checks their hashes and
compares the resulting harness provenance with the reviewed inputs. No opt-in
or full media overlay is exercised.

The clone's original baseline moves to `authoritative/` before capture. The
unmodified `tools/controller_migration/core_replay.py` runs `--record` then
`--check`, each with `--repeat 2 --coverage`, in separate bubblewrap network
and PID namespaces. The filesystem is read-only except for private state,
temporary mounts (including `controller/mobile_state`, initialized at app
startup) and the initially empty clone baseline during recording. The
integrated option uses the clone's stock `run_local_c0.sh` with its own
loopback sandbox, offline locked debug build, copied binaries, original
judge and separate `--all-c0` check. It then runs the synthetic proxy test in
a fresh namespace. The runner's failure takes precedence over synthetic
success. Keep the entire evidence tree private: it contains temporary keys,
tokens and process state.

On runner exit 1 the wrapper also saves a supplementary
[proxy reconciliation](proxy-reconciliation.md) as `proxy-reconciliation.json`.
It compares against the checked-in baseline and cannot turn a failed gate
into a pass. Review its `reconciled` flag and any residual differences.

## Measured drift

Evidence root `/tmp/opencode/provisional-glolbovh` (`head.txt`, `review.json`,
`record.log`, `check.log`, `drift.json`, `authoritative/`, and
`repo/docs/controller-migration/core-replay/baseline/`). Python and integrated
phases were invoked separately against this same clone. The controller Git
tree was `9479b15c3e14121ef34697c08de36c3d6e4dadc9`.
An independent invocation in `/tmp/opencode/provisional-qxyucl_t` produced
the same 16 files **and** identical `provenance.json` (`diff -qr` clean).
The checkout baseline and `authoritative/` also compared byte-identical.
The INT-1 unit suite passed all 49 tests, including checks for missing
records, unaligned inputs, checkout redirection and verdict preservation.

**0 of 16 records changed byte-for-byte; 0 of 307 steps changed.** Both
repeat checks succeeded. The independent `--check` matched all four strict
keys against the new capture. Against the authoritative reference **two of
four strict keys** changed: `a3_inventory_sha256` and
`controller_inventory_sha256`. Harness and all 17 scenario file digests
(including `_node_wire.json`) are unchanged.

| Measurement | Authoritative | Provisional |
|---|---|---|
| Controller files | 369 | 379 |
| A3, map and controller inventory SHA-256 | `5b504329d0912e4873310925a8513af1de88dab55656b89b7a00d068fad3839e` | `347d84d1fcb8550812efa90cd06bbecd45fd7f64dfd4d764fbb92c28c7cd7a05` |
| Core JSON SHA-256 | `8c0593f4ce1368cc3362c6b3b25181d4b858ee21b3c9ea9a46a48356d88caed1` | `623c277655fc13ee72ed3d9c3cd06299e4bf37c05f5f4f78370c7ab08bee9d7d` |
| Provenance JSON SHA-256 | `e6f4b0da7ddeede65b215144ff8d2a13110cb75b7f0501c0e15d06471d69fa69` | `b8a2b4044c3c3c6d941e04c38c50293e3391300fc4df37cd6290fbca8a54c2f4` |
| Python / FastAPI / Pydantic / Starlette | 3.12.3 / 0.135.3 / 2.12.5 / 1.0.0 | 3.13.16 / 0.165.2 / 2.14.4 / 1.10.0 |
| Exercised in scope | 26/26 | 26/26 |
| Out of scope | 30 | 34 |

The only coverage changes are four additional unexercised out-of-scope
routes: `GET /auth/jwks`, `POST /auth/login`, `POST /auth/logout`, and
`GET /ui/setup/`. The provisional capability map file SHA-256 is
`8ccf463260ec0e19a1a673d7c6bc09e2e979dcebe05195f25cbecd8e84f37d51`.

## Integrated evidence

Under the same root, `core-all-evu15Qex/source.txt` identifies the archived
controller and copied binaries. The locked offline Cargo build used two jobs
and rustc 1.100.1; the build cache was warmed in a separate disposable clone
of the same revision. The Python SDK source tree was
`7665412f664d5eea0dde0183ec1770cad7194ff8` at SDK revision
`3331ef0e24b85b879036b765d3b1e90bd9169b56`. WebSockets versions were 16.1.1
(server) and 10.4 (client), as in [the earlier run](core-replay.md).

| Copied debug binary | SHA-256 |
|---|---|
| `ozma-controller` | `852169d9502b8b42cb414bdf8bdcc4f9aa717523485be20bcb694244af23a0fe` |
| `ozma-controller-auth` | `ff2197c79dbfc18a86d3b33d956122cb51aa78d0792c9f6fa9fa3ae500d60f55` |

**INT-1 FAIL (exit 1).** `counts.json` summarizes the run; see
`core-all-evu15Qex/{run.log,gate/report.md,proxy.log}`. Both direct and edge
completed 16 scenarios / 307 steps each. Direct had zero C0 differences.
Only `14-status-events` steps 3–4 differed in the raw direct record:
rejected upgrades returned a null close code over HTTP versus 4001 in process.
The edge had 60 differences (39 errors, 21 known defects). The unchanged
judge explained 43 and rejected 17 body steps. The independent `--all-c0`
check passed for precisely those 17 steps / 21 `stream_url` fields, the
three D4 steps / six fields and the D3 denial. All five extras ran (97
steps); only the already unsupported `c3-01-focus-routing` step 27
(`focus_latency`) was unmet. This reproduces the previous gate failure.

The separate synthetic test initially failed during gateway reset with a
deep temporary path (`integrated.json`, `synthetic.log`). Rerunning with
HOME and TMPDIR on the sandbox's short private `/run` tmpfs passed for
Python direct, Python capability and Rust gateway using the same binaries
(`synthetic-retry.log`). The wrapper now uses that location. Neither
independent pass changes the judge verdict. No live service, host restart,
cutover, baseline promotion or owner approval is implied.
