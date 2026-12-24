# J12 independent long validation — `hgp50_mss8` (650 turns × 1,000)

Scope: one independent long validation only under `j12/long_static/`. No
sibling files were edited and no commits were made. This reuses
`../sustained/sustained.py` **read only** (`sha256
e2a538e3ab789c03bb6634099c425e847522becffa4acea9e61484ceb370a8ca`) by
importing it in-process with bytecode writes disabled (`-B` /
`sys.dont_write_bytecode`) and configuring the candidate constants only in
memory. The existing default result
`../sustained/results/sustained_default.json` (`sha256
842210dddb3c9d5398ffd2e84e0482a1d71347a1fa711d1d966527ff5cf8689f`) is
compared read only; **default was not rerun**. The loopback environment in
`../../session/newer/pty_engine24.py` (`sha256
c9b70483504628ee3d18fd9e0c583ed8f54f6376962e14957756920c70d2f7d8`) is
unchanged.

Label: `independent_long_validation_hgp50_mss8`.

## Frozen plan and preflight

`plan.json` was frozen before the long arm ran:
`sha256 0014325793cc317c4e237fd7ab6716b8a950c78059e8fc8b3e8f6d1f8fc052c4`.
`results/plan.json` is the byte copy and `results/plan_freeze.json` records
the plan and dependency hashes. Only `hgp50_mss8` flags were used:
`--heap-growing-percent=50 --max-semi-space-size=8`. No other candidates, no
tuning, no default rerun.

Preflight (`results/preflight.json`) confirmed all checked V8 flags are
supported; the candidate option pair is accepted with matching
`process.execArgv`; an invalid flag is rejected; both the `npm-loader.js`
launcher and `index.js` app child carried both options; the package tree,
engine and `pty_engine24.py` hashes were unchanged; no forced-GC options were
present.

## Method

- Workload unchanged from `../sustained/sustained.py`: embedded Node
  `v24.22.1` `ozma-js`, official Copilot `1.0.63` `npm-loader.js` (optional
  native packages omitted), `650` turns, `1,000` generated lines per reply,
  `COPILOT_PROVIDER_MAX_PROMPT_TOKENS=1000000`,
  `COPILOT_PROVIDER_MAX_OUTPUT_TOKENS=32000`, `settle_s=0.02`, `4,500 s`
  (75-minute) arm cap, checkpoints every `10` turns, partial rewritten every
  turn.
- Isolation: `unshare -Urn` private user/network namespace, loopback only, no
  default route, external connect denied, disposable home and empty work
  directory, session-only folder confirmation, no credentials/GitHub token/
  API key/bearer token, no tool grants, deterministic synthetic Anthropic
  Messages loopback provider.
- Evidence: per-turn rows with UTC timestamps/elapsed/turn latency and
  PSS/PSS-anon/PSS-file/RSS/process count; 65 checkpoints with process tree
  breakdown; separate request/response/extra-request/auxiliary accounting;
  separate compaction and truncation counts; app-child cmdline inheritance
  observed through `/proc` at baseline and all 65 checkpoints; background host
  load samples every 10 seconds; cleanup and package/engine/helper integrity
  checks.

## Results vs existing default (default not rerun)

| Metric | Existing default | `hgp50_mss8` | Delta |
| --- | ---: | ---: | ---: |
| Sampled peak tree PSS (KiB) | 2,781,648 | 1,691,658 | −1,089,990 (−39.185%) |
| Sampled peak PSS anonymous (KiB) | 2,752,412 | 1,602,424 | −1,149,988 (−41.781%) |
| Sampled peak PSS file (KiB) | 88,874 | 89,234 | +360 (+0.405%) |
| Sampled peak tree RSS (KiB) | 2,888,056 | 1,738,444 | −1,149,612 (−39.806%) |
| Last-turn PSS (KiB) | 2,778,654 | 1,629,362 | −1,149,292 |
| Total elapsed (s) | 1,079.143 | 1,107.012 | +27.869 (+2.583%) |

Both runs: `650/650` markers, `650` matched completion responses, `651`
provider requests/responses (one extra compaction request), zero unaccounted
extra requests, zero fixture issues, clean `/exit` exit `0` with no signal.

## Same-turn markers and bytes

`results/comparison.json` compares all 650 turns directly against the existing
default report:

- Turns compared: `650`; expected turn indices `0..649`: yes.
- Same-turn visible/prompt/response markers match: `650/650`; marker mismatch
  turns `[]`; default and candidate visible markers `650/650`; missing markers
  `[]` on both. Prompt markers in provider bodies and response markers in
  server responses are `true` on both.
- Request bytes identical on all `650` turns (650 matching, 0 mismatches);
  response bytes identical on all `650` turns (650 matching, 0 mismatches).
  Last request/response bytes are `3,894,395` / `52,056` for both.

## Compaction and truncation reported separately

| Event/accounting | Existing default | `hgp50_mss8` | Equal |
| --- | ---: | ---: | :---: |
| `session.compaction_start` | 1 | 1 | yes |
| `session.compaction_complete` | 1 | 1 | yes |
| Compaction events (start+complete) | 2 | 2 | yes |
| `session.truncation` events | 513 | 513 | yes |
| Other events | 0 | 0 | yes |
| All compaction/truncation events | 515 | 515 | yes |
| Extra provider requests (compaction summary) | 1 | 1 | yes |
| Unaccounted extra provider requests | 0 | 0 | yes |
| Request-byte drop events | 6 | 6 | yes |
| Compaction-associated drops | 1 | 1 | yes |
| Other request-byte drops | 5 | 5 | yes |

The single compaction-associated drop is turn `62 → 63`, from `3,423,717` to
`166,572` bytes (−3,257,145). The five other request-byte drops have the same
hash across both reports. Truncation events (`513`) are counted separately
from compaction start/complete events and are not reported as compactions.

## App child flag inheritance, cleanup, load, and limits

- **App child flag inheritance:** preflight observed both `npm-loader.js` and
  `index.js` process entries carrying both flags. During the long run,
  `66/66` process-breakdown samples (baseline + 65 checkpoints) showed both
  launcher and `index.js` app child with both expected options
  (`child_inherited_options: true`).
- **Cleanup:** clean `/exit` (`exit_status: 0`, no signal), no tool grants,
  credentials absent, loopback-only (`["lo"]`, no route, external connect
  denied), workspace empty at start, work directory unchanged, no persisted
  trusted folder, disposable root cleaned, zero fixture issues, package tree/
  engine/`pty_engine24.py` unchanged; the three pinned dependency files are
  byte-identical (hash manifest checked before/after). Other concurrently
  changing sibling optimize-arm files were not touched or claimed.
- **Host load:** 112 background samples every 10 s on this 24-CPU shared host
  (`load1` min/median/mean/max/first/last = 3.28/6.26/6.39/9.58/5.63/3.43;
  `load5` median/max = 7.31/8.11; `load15` median/max = 8.22/8.69). Load is
  concurrent and uncontrolled; the existing default reference ran at a
  different time.
- **Limits:** single new long run compared with the single existing default
  report (default not rerun); no repeated trials, statistical significance,
  production or live-release claim; host load differs between runs; synthetic
  deterministic loopback model only; no real inference, account, credentials,
  tool grants or external network; V8 tuning only (no native backing or
  ownership change); results apply only to this pinned Linux x86-64 package
  and embedded Node build. Truncation events are separate from compaction.

## Files

| Path | Purpose |
| --- | --- |
| `plan.json` | Frozen predeclared long-validation plan |
| `run_long_static.py` | Freeze/preflight/run/comparison runner; imports `../sustained/sustained.py` read only |
| `test_long_static.py` | Plan, dependency preservation, preflight, stored long report, comparison, sanitization and no-forced-GC tests |
| `results/plan.json`, `results/plan_freeze.json` | Frozen plan copy and hashes |
| `results/sibling_files_before.json` | Hashes of the three read-only reused dependency files |
| `results/preflight.json` | Flag support, allowlist, child inheritance and integrity preflight |
| `results/long_static_hgp50_mss8.json` | Sanitized 650-turn report with rows, 65 checkpoints, inheritance, load samples, cleanup |
| `results/comparison.json` | Sanitized comparison against existing default, same-turn markers/bytes, separate compaction/truncation, load, correctness and limits |
| `results/run.log` | Sanitized checkpoint progress log |

All stored JSON/log outputs are sanitized (no absolute host paths, bearer
text or home-environment assignment text); tests enforce this.

## Reproduce and tests

Run from the repository root (no absolute paths needed). Use `-B` so the
read-only `../sustained` import never writes bytecode into sibling
directories:

```sh
cd scripts/intent_pilot/js_runner/j12/long_static

python3 -B run_long_static.py --mode verify-siblings
python3 -B run_long_static.py --mode preflight
python3 -B run_long_static.py --mode run
python3 -B run_long_static.py --mode verify-siblings
python3 -B test_long_static.py
python3 -B run_long_static.py --mode net-check-only
```

`test_long_static.py` covers frozen plan/dependency hashes, unchanged
reference default and read-only `sustained.py`, preflight inheritance/network,
stored 650-turn correctness/memory/checkpoints/compaction-vs-truncation,
exact comparison recomputation against the existing default report, host load
and cleanup, sanitized outputs, and absence of forced-GC options. No sibling
changes and no commits; no native ownership or live-release claim.
