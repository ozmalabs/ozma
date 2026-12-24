# J12 V8 intermediate memory policy experiment

Scope: `js_runner/j12/policy/` only. No sibling file was edited. This imports
the unchanged loopback-only environment and synthetic server from
`../../session/newer/pty_engine24.py`, and runs the unchanged actual embedded
Node 24 host `/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js`
(`v24.22.1`) with the unchanged official Copilot `1.0.63` `npm-loader.js`
(`index.js` fallback because optional native packages are omitted).

This is V8 tuning only. It does not add native backing or change ownership,
does not claim live-release, and does not modify prompts, compaction, saved
sessions or RC2. No forced full GC was used. No tool grants, credentials,
GitHub login, external inference or real accounts were used; each run is in
`unshare -Urn` with only loopback, a fresh disposable home and an empty work
directory.

## Frozen criteria

`criteria.json` was written and frozen before any arm ran. Its SHA-256 is
`44616ac13f6c9dfeb5c390645f1bffd7e2888ba922ca4d3324835761f8224cf1`.
`results/criteria.json` is a byte copy and `results/criteria_freeze.json`
records the hash before arms. The runner refuses to proceed if the source or
copy hash differs from the frozen hash. The Rust selector reads the same
criteria file and records its hash in `selection.json` and
`final_evaluation.json`.

Selection rules (implemented in `selector/src/main.rs`):

- Require valid screening arms: 20 turns, 1,000 lines, 1,000,000-token prompt
  ceiling, complete markers and prompt/response marker checks, exact separate
  request/response accounting, clean `/exit`, no grants, loopback only,
  unchanged workspace/no persisted trusted folder, verified child flag
  inheritance, recorded host load, and no forced-GC options.
- Compare each candidate to its adjacent paired baseline.
- Tier 1: added elapsed time <= 15% and peak PSS reduction >= 25%; choose
  lowest paired peak PSS ratio, then lower elapsed ratio, lower peak RSS,
  lexicographic name.
- Tier 2: if none meets both, choose the best positive memory reduction
  within the 15% added-elapsed cap.
- Tier 3: otherwise select default with no extra options.

The criteria were not retuned after screening or final results. No arm was
rerun to seek a preferred outcome; the final latency miss below is preserved
as an exploratory unsuccessful result.

## V8 flag support and child inheritance (`results/preflight.json`)

- `ozma-js --v8-options` lists all checked flags as supported:
  `--optimize-for-size`, `--heap-growing-percent`, `--max-semi-space-size`,
  `--min-semi-space-size`, `--semi-space-growth-factor`, `--max-old-space-size`.
- Direct argv acceptance passed for every screening candidate with the
  expected `process.execArgv` under Node `v24.22.1`; an invalid option
  (`--not-a-real-flag`) was rejected with exit `9` and `bad option`.
- The official loader spawns an app child (`npm-loader.js` → `index.js`).
  `index.js` prepends `process.execArgv` when spawning that child. A
  preflight trust-screen handshake with
  `--heap-growing-percent=20 --max-semi-space-size=8` observed both the
  `npm-loader.js` launcher and `index.js` app child `ozma-js` processes
  carrying both options in `/proc/<pid>/cmdline`. Every screening and final
  arm independently recorded the same child inheritance evidence.
- `NODE_OPTIONS` is not usable for all flags: `--max-semi-space-size` is
  allowed there, but `--heap-growing-percent` and `--optimize-for-size` are
  rejected by Node (`not allowed in NODE_OPTIONS`, exit `9`). Passing options
  before the loader on `ozma-js` argv propagates them to the app child.
- No forbidden forced-GC option (`--expose-gc`, `--gc-global`,
  `--stress-compaction`, `--full-gc`, `--gc-interval`) appears in criteria,
  candidate lists or any executed arm.

## Screening (~20 turns, 1,000 lines each, paired against baseline)

Each candidate was paired adjacently with a fresh baseline run; pair order
alternated (baseline first for even candidate index, candidate first for odd).
All 14 screening arms passed every validity check (`14/14`, markers `20/20`,
no missing markers, clean `/exit`, no grants, child inheritance verified).
Host load was recorded at arm start/end and in checkpoints; the shared
24-core host was busy (sampled 1-minute load roughly 8–14 during this work).

| Candidate | Node options | Paired baseline peak PSS KiB | Candidate peak PSS KiB | Peak PSS reduction | Baseline s | Candidate s | Added elapsed | Tier |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `hgp20` | `--heap-growing-percent=20` | 570,394 | 452,928 | 20.59% | 21.975 | 23.037 | 4.83% | tier2 |
| `hgp50` | `--heap-growing-percent=50` | 625,458 | 475,616 | 23.96% | 21.707 | 22.337 | 2.90% | tier2 |
| `mss8` | `--max-semi-space-size=8` | 525,998 | 626,294 | −19.07% | 23.568 | 30.988 | 31.48% | excluded |
| `mss4` | `--max-semi-space-size=4` | 509,528 | 616,988 | −21.09% | 21.418 | 26.317 | 22.87% | excluded |
| `hgp20_mss8` | `--heap-growing-percent=20 --max-semi-space-size=8` | 633,648 | 378,027 | **40.34%** | 23.026 | 26.330 | 14.35% | **tier1 selected** |
| `hgp50_mss8` | `--heap-growing-percent=50 --max-semi-space-size=8` | 572,357 | 387,394 | 32.32% | 22.004 | 23.998 | 9.06% | tier1 |
| `optimize` | `--optimize-for-size` | 625,915 | 300,400 | 52.01% | 21.205 | 42.411 | 100.00% | excluded |

`--max-semi-space-size` alone did not reduce sampled peak PSS in this
short screen and added latency; it was excluded. `--optimize-for-size`
reduced memory but doubled elapsed time, matching the earlier long-run
observation. The Rust selector chose `hgp20_mss8`
(`--heap-growing-percent=20 --max-semi-space-size=8`) under the frozen tier1
rule (lowest paired peak PSS ratio among candidates meeting both caps). See
`results/selection.json`.

## Final paired reversed-order comparison (100 turns × 1,000 lines)

Frozen order `default → selected → selected → default` (ABBA, two reversed
pairs) with `COPILOT_PROVIDER_MAX_PROMPT_TOKENS=1000000`, 1,000 lines per
reply, 12-minute arm cap. All four arms completed with clean `/exit`, exact
`100/100` visible markers, no missing markers, no grants, loopback-only
network, child flag inheritance verified and unchanged package/engine tree.

| Arm | Pair / order | Peak tree PSS KiB | Last-turn PSS KiB | Peak RSS KiB | Wall s |
| --- | --- | ---: | ---: | ---: | ---: |
| default | pair1 position 1 | 872,433 | 872,433 | 989,928 | 104.601 |
| selected | pair1 position 2 | 495,529 | 484,686 | 603,260 | 119.408 |
| selected | pair2 position 1 | 492,412 | 492,080 | 610,184 | 120.488 |
| default | pair2 position 2 | 857,525 | 784,047 | 970,660 | 100.812 |
| **default median** | — | **864,979.0** | **828,240.0** | **980,294.0** | **102.7065** |
| **selected median** | — | **493,970.5** | **488,383.0** | **606,722.0** | **119.948** |

Frozen evaluation (`results/final_evaluation.json`):

- Median sampled peak tree PSS fell **42.89%** (target >= 25%: **met**).
  Paired reductions were 43.20% (pair1) and 42.58% (pair2).
- Median elapsed time rose **16.79%** (pair1 +14.16%, pair2 +19.52%).
  Target cap <= 15%: **not met** on the frozen median / reversed pair.
  Therefore `checks.pass_targets` is **false**. This is preserved as an
  exploratory unsuccessful latency result; the memory target was met but the
  strict latency criterion was missed by 1.79 percentage points. Host load
  varied during the sequential runs and is recorded per arm; no post-hoc
  rerun or criteria change was made.
- Identical behavior/accounting across all four arms: `100` turn-completion
  requests and responses, one extra provider compaction/summary request at
  turn `62` (`101` provider requests, `101` server responses), compaction
  events `session.compaction_start: 1` and `session.compaction_complete: 1`,
  request-byte drop at turn `63` from `3,423,708` to `166,563` bytes
  (−3,257,145), last request/response `2,124,531` / `51,056` bytes, prompt
  markers in provider bodies `true`, response markers `true`, missing markers
  `[]`. `accounting_identical` is `true`.
- Every arm: clean `/exit` exit `0` with no signal, `tool_grants: []`,
  credentials absent, loopback-only (`["lo"]`, no default route, external
  connect denied), work directory unchanged, no `trustedFolders` persisted,
  disposable root cleaned, `max_prompt_tokens_env: 1000000`, no forced full
  GC.

These are two paired exploratory trials on a shared busy Linux host for one
pinned package and embedded Node build. They are not a claim of native
ownership, a production/live-release memory guarantee or a summary-quality
result. No 650-turn run was performed in this directory; see the spec and
sibling evidence for that separate scope.

## Files

| Path | Purpose |
| --- | --- |
| `criteria.json` | Frozen selection/final criteria (source) |
| `policy_runner.py` | Preflight, freeze guard, screening/final runner; imports `pty_engine24` read-only |
| `selector/Cargo.toml`, `selector/src/main.rs` | Rust selector (tier1/2/3) and final paired evaluator with unit tests |
| `test_policy.py` | Runner/network/small-arm, Rust CLI, frozen criteria, sanitized-output and stored-evidence tests |
| `results/criteria.json`, `results/criteria_freeze.json` | Frozen criteria copy and hash before any arm |
| `results/preflight.json` | Flag support, allowlist, invalid-flag rejection, child inheritance, unchanged package/engine |
| `results/screen_<candidate>_<role>.json` | 14 full screening arm reports with rows/checkpoints and checks |
| `results/screening_runs.json` | Compact screening summary consumed by Rust selector |
| `results/selection.json` | Rust selection decision with per-candidate paired metrics |
| `results/final_<pair>_<role>.json` | 4 full final arm reports with rows/checkpoints and checks |
| `results/final_runs.json` | Compact final summary consumed by Rust evaluator |
| `results/final_evaluation.json` | Rust paired reversed-order evaluation, medians and pass/fail checks |
| `results/screening_progress.log`, `results/final_progress.log` | Sanitized progress logs |
| `selector/Cargo.lock`, `selector/target/` | Offline-built selector artifact (no commits made) |

All stored JSON/log outputs are sanitized: no absolute host paths (`/tmp/`,
`/home/`, `/applications/`), no `Bearer` token text and no `HOME=`. Tests
enforce this, plus reconstructed selection/evaluation equality with the Rust
binary and sibling package/engine unchanged checks inside each report.

## Reproduce

Use the existing package `/tmp/opencode/ozma-js-newer` and built engine
`/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js` (unchanged).

```sh
cd /applications/data/projects/ozma/scripts/intent_pilot/js_runner/j12/policy

# Rust selector tests and release binary (offline cache)
(cd selector && CARGO_NET_OFFLINE=true cargo test --offline && \
  CARGO_NET_OFFLINE=true cargo build --release --offline)

# Criteria freeze must happen before arms
python3 policy_runner.py --mode freeze

python3 policy_runner.py --mode preflight

# 14 screening arms (~20 turns x 1000 lines each)
python3 policy_runner.py --mode screen --turns 20 --lines 1000 \
  --settle 0.02 --checkpoint-every 5 --arm-limit 180

./selector/target/release/j12-policy-select select \
  --criteria criteria.json --input results/screening_runs.json \
  --output results/selection.json

# 4 final arms: default -> selected -> selected -> default
python3 policy_runner.py --mode final --turns 100 --lines 1000 \
  --settle 0.02 --checkpoint-every 10 --arm-limit 720

./selector/target/release/j12-policy-select evaluate \
  --criteria criteria.json --input results/final_runs.json \
  --output results/final_evaluation.json

python3 test_policy.py
```
