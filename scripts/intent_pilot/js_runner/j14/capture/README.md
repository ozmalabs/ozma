# J14 step 1 — instrumented default repeats

`plan.json` declares **D1 then D2**, both default (`node_options: []`). The
plan and J13 pin manifest were frozen under `results/` before the separate
70-turn S1 smoke. No rerolls or exclusions. Keep partial reports on failure.
These are instrumented diagnostics; do not rank performance from them.

## Procedure

In an empty capture directory containing the sources and plan, with the
existing pinned local dependencies available, `python3 -B run_capture.py`
reserves `results/` exclusively. It refuses to replace an existing series.
Do not run it again on archived evidence. Each child runs under a fresh
`unshare -Urn` with only loopback, a synthetic provider, disposable home and
work directory, no account environment and no tool grants. J13's unchanged
`run_observed_arm` imports the J12 sustained runner and same-read memory
monitor. They use the original 1.0.63 npm loader, embedded Node v24.22.1,
650 turns × 1,000 lines, 1,000,000 prompt and 32,000 output token settings,
20 ms settle, checkpoints every 10 turns and a 4,500 s limit per trial.

`python3 -B audit.py` runs the pinned J12 timeline binary with the original
D1 and D2 reports, in that order. The CLI labels identical basenames
`report.json` and `report.json#2`; the arm fields retain D1 and D2. Its
stdout is saved verbatim in `results/audits/D1_D2.json`. Exit 1 is a strict
gate failure and is retained. `audit_summary.json` binds the input order,
hashes and exit status. Re-execution requires the pinned binary. For an
offline evidence check without local binaries, run from this directory:

```sh
python3 -B -m unittest -v test_repeats
```

## Evidence format

- `results/{smoke,D1,D2}/report.json`: J13 report shape with the `j13_`
  metadata prefix replaced by `j14_`. The actual `arm` and `j14_arm` agree;
  `j14_policy` is `default`. `status.json` records each child interval and
  process exit. `summary.json` includes SHA-256 of the actual files.
- `context.json`: compact J13 schema 1 (`arm`, `schema`, `requests`), with
  request order, marker IDs, direct/quoted roles, ambiguity and missing-data
  flags retained. J13's `observer_sidecar_sha256` hashes Python's sorted
  default JSON serialization of the decoded object. No request bodies,
  message text, headers, credentials or private paths are saved.
- `results/hooks/{S1,D1,D2}.json`: original J13 hook schema and same-read
  memory events. `results/run_summary.json` records child results and final
  archived pin checks. Per-report integrity and workspace fields cover
  engine/package/helper hashes, work directory state and disposable cleanup.

S1 completed 70 turns with 71 observed requests (one extra at zero-based
turn 62), seven ambiguous requests and no missing evidence.

Both D1 and D2 completed all 650 turns and produced 650 visible markers and
651 observed requests each. Each retained 587 requests flagged for markers
outside direct roles, with zero missing records. Compact contexts occupy
19,126,724 and 19,127,161 bytes respectively. All 28 archived pins, the
observer and runner hashes, same-read checks and disposable cleanup passed.

The unchanged J12 audit validated each report individually. **Pair invalid
(exit 1):** at zero-based turn 601 the requests were 3,882,731 vs 3,937,876
bytes. Timeline entry 602 and request-byte drop events differed. The audit
reported no same-turn marker or response-byte mismatches. No winner claimed.
