# J12 policy independent predeclared follow-up — `hgp50_mss8`

**Label:** `exploratory_post_screen_independent_of_primary_failed_selection`

This directory is a separate, predeclared follow-up to the primary J12 policy
experiment in `..`. It tests **only the other tier1 candidate** from the
frozen primary screening, `hgp50_mss8`
(`--heap-growing-percent=50 --max-semi-space-size=8`), against default with
the exact same methodology and the existing frozen thresholds. No tuning, no
further candidates.

The primary failed `hgp20_mss8` latency result is retained unchanged. All 695
initial files under `j12/policy/` and the sibling
`session/newer/pty_engine24.py` were hashed before the follow-up into
`results/parent_files_before.json`; the runner and tests verify them
byte-for-byte before/after and check there are no extra/missing parent files.
The primary `selection.json` and `final_evaluation.json` hashes are recorded
in `results/followup_summary.json`. No sibling changes and no commits were
made.

This is V8 tuning only: no forced full GC, no prompt/compaction/session
modification, no tool grants or credentials, loopback-only private user/network
namespace, disposable home and empty work directory, and no native ownership
or live-release claim.

## Predeclared plan

`plan.json` was frozen before any alternate arm ran:
`sha256 53f32ba954fcf96b7e68556e76814cde154516f5c835c399a3eb46fa235ca2f0`.
`results/plan.json` is the byte copy and `results/plan_freeze.json` records
the plan and parent-manifest hashes. The runner refuses to proceed on any hash
mismatch. It reuses `../policy_runner.py` read-only via import with bytecode
writes disabled (`-B` / `sys.dont_write_bytecode`), so no parent files or
`__pycache__` are created or changed.

Predeclared settings match `../criteria.json` exactly (hash
`44616ac13f6c9dfeb5c390645f1bffd7e2888ba922ca4d3324835761f8224cf1`):

- Candidate: `hgp50_mss8` only (`--heap-growing-percent=50 --max-semi-space-size=8`).
- 100 turns × 1,000 generated lines, `COPILOT_PROVIDER_MAX_PROMPT_TOKENS=1000000`.
- Fixed ABBA sequence: `default → selected → selected → default`
  (`pair1` default then selected; `pair2` selected then default).
- Existing thresholds: peak tree PSS reduction ≥ 25%, added elapsed ≤ 15%.
- Same unchanged embedded Node 24 `ozma-js` host and official Copilot `1.0.63`
  `npm-loader.js` through the `../../session/newer/pty_engine24.py`
  loopback-only environment.
- Correctness: exact markers, separate request/response accounting, identical
  compaction/bytes, clean `/exit`, no grants, child flag inheritance, host
  load tracked, package/engine hashes unchanged.

## Preflight

`results/preflight.json`: all checked V8 flags supported; the
`hgp50_mss8` option pair accepted with matching `process.execArgv`; invalid
flag rejected; both `npm-loader.js` launcher and `index.js` app child carried
both options; `--heap-growing-percent=50` is disallowed in `NODE_OPTIONS` while
`--max-semi-space-size=8` is allowed; package/engine unchanged; parent files
untouched; no forced-GC options.

## Results — fixed ABBA 100 × 1,000

All four arms completed and passed every correctness check. Rust evaluation
used the existing `../selector/target/release/j12-policy-select evaluate`
binary and existing `../criteria.json` thresholds (no rebuild or criteria edit).

| Arm | Pair / order | Peak tree PSS KiB | Last-turn PSS KiB | Peak RSS KiB | Wall s | Load1 start→end |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| default | pair1 position 1 | 898,285 | 898,285 | 1,011,444 | 102.348 | 10.42→11.90 |
| selected | pair1 position 2 | 524,249 | 524,249 | 647,356 | 118.786 | 11.90→15.19 |
| selected | pair2 position 1 | 540,869 | 540,869 | 658,496 | 113.381 | 15.19→10.59 |
| default | pair2 position 2 | 878,248 | 878,248 | 995,800 | 103.465 | 10.59→9.01 |
| **default median** | — | **888,266.5** | **888,266.5** | **1,003,622.0** | **102.9065** | — |
| **selected median** | — | **532,559.0** | **532,559.0** | **652,926.0** | **116.0835** | — |

Paired differences (selected minus default):

| Pair | Order | Default peak KiB | Selected peak KiB | Peak reduction | Default s | Selected s | Added elapsed |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| pair1 | default→selected | 898,285 | 524,249 | 41.64% | 102.348 | 118.786 | +16.06% |
| pair2 | selected→default | 878,248 | 540,869 | 38.42% | 103.465 | 113.381 | +9.58% |

Frozen median evaluation (`results/final_evaluation.json`):

- Median sampled peak tree PSS fell **40.05%** (median ratio `0.599549`;
  target ≥25%: **met**).
- Median elapsed rose **12.80%** (median ratio `1.128048`; cap ≤15%: **met**).
- Paired medians: memory reduction 40.03%, added elapsed 12.82%.
- `checks.pass_targets: true` for this separate exploratory follow-up only.
  Note pair1 individually exceeded the 15% latency cap (+16.06%) while pair2
  was below (+9.58%); the frozen evaluation uses the median across the two
  reversed pairs. Host load was tracked per arm (~9–15 on the shared busy
  24-core host). This does not replace or reinterpret the primary failed
  `hgp20_mss8` result, which remains `pass_targets: false`.

Correctness/accounting across all four arms: `100/100` visible markers,
provider request prompt markers `true`, server response markers `true`,
missing markers `[]`; `100` completion requests/responses plus `1` extra
compaction request at turn `62` (`101` provider requests, `101` server
responses, `0` requests without completed output); compaction events
`session.compaction_start: 1` and `session.compaction_complete: 1`; request
bytes dropped at turn `63` from `3,423,708` to `166,563` bytes
(−3,257,145); last request/response `2,124,531` / `51,056` bytes;
`accounting_identical: true`, `all_runs_valid: true`, `all_clean_exit: true`,
`all_no_tool_grants: true`, `compaction_observed_all: true`. Every arm exited
cleanly via `/exit` (exit `0`, no signal), loopback-only, no credentials, no
trusted folder persisted, work directory unchanged, disposable cleaned,
1,000,000-token ceiling, child flag inheritance verified, host load recorded,
no forced full GC, package and engine unchanged.

## Files

| Path | Purpose |
| --- | --- |
| `plan.json` | Predeclared frozen follow-up plan |
| `run_alternate.py` | Freeze/preflight/run/evaluate/verify-parent runner; imports parent runner read-only |
| `test_alternate.py` | Frozen plan, parent-preservation, preflight, ABBA runs, Rust recomputation, medians/pairs and sanitization tests |
| `results/parent_files_before.json` | SHA-256 manifest of 695 initial parent files plus sibling `pty_engine24.py` |
| `results/plan.json`, `results/plan_freeze.json` | Frozen plan copy and hashes before arms |
| `results/preflight.json` | Alternate candidate flag support, allowlist, child inheritance, package/parent checks |
| `results/alternate_pair{1,2}_{default,selected}.json` | Four full 100-turn reports with rows/checkpoints and correctness checks |
| `results/final_runs.json` | Compact ABBA run summary consumed by existing Rust evaluator |
| `results/final_evaluation.json` | Existing Rust evaluator output with existing thresholds, paired differences and medians |
| `results/followup_summary.json` | Labelled exploratory summary combining correctness, paired differences, medians, preservation hashes |
| `results/progress.log` | Sanitized progress log |

Frozen plan copies (`plan.json` / `results/plan.json`) are input metadata and
contain the configured engine path; all runtime reports, summaries, evaluation
JSON and progress log are sanitized with no absolute host paths, bearer token
text, home-environment assignment text or forced-GC use. Tests enforce this
(excluding the frozen plan input copy) and verify parent hashes unchanged.

## Reproduce / tests

From `j12/policy/alternate/` (or `j12/policy` with `alternate/` paths):

```sh
# from the repository root
cd scripts/intent_pilot/js_runner/j12/policy

python3 -B alternate/run_alternate.py --mode freeze
python3 -B alternate/run_alternate.py --mode preflight
python3 -B alternate/run_alternate.py --mode run

# Existing Rust evaluator and existing thresholds
python3 -B alternate/run_alternate.py --mode evaluate

python3 -B alternate/run_alternate.py --mode verify-parent
cd alternate && python3 -B test_alternate.py
```

Tests cover: frozen plan/criteria hash match and unchanged thresholds; parent
695-file plus sibling preservation and primary failed-result retention;
alternate preflight/child inheritance/network isolation; 4-arm ABBA order,
correctness, accounting and compaction identity; exact Rust evaluation
recomputation; paired differences/medians; `pass_targets` and exploratory
label; sanitized outputs; no forced full GC.

No sibling changes and no commits. Results apply only to this pinned package
and embedded Node build under synthetic loopback replies; no native ownership,
production or live-release claim.
