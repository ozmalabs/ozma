# J12 long governor — 650-turn adaptive memory-saver trial

Separate follow-up under `j12/long_governor/` only. It runs one 650-turn,
1,000-line-per-reply PTY arm on embedded Node 24 with the original
`@github/copilot@1.0.63` `npm-loader.js`, using the existing opt-in native
memory-saver governor at its frozen adaptive defaults. It reuses the completed
`../sustained/sustained.py` read-only and compares against the stored
`../sustained/results/sustained_default.json`; the default arm is **not**
rerun. No governor source/policy, preload default, addon, host, sibling
evidence or controls were edited or rebuilt.

## Frozen inputs

| Input | SHA-256 / state |
| --- | --- |
| `../sustained/sustained.py` | `e2a538e3ab789c03bb6634099c425e847522becffa4acea9e61484ceb370a8ca` (read-only reuse) |
| `../sustained/results/sustained_default.json` | `842210dddb3c9d5398ffd2e84e0482a1d71347a1fa711d1d966527ff5cf8689f` (stored comparison only) |
| `../governor/preload.cjs` | `82207726b9c4b04da2c00054dd215a298682a82ff0fc3baf8d90c325398f9258` (frozen) |
| `../governor/build/ozma_governor.node` | `1acf7195d58e431e554c9fe095b9aad9848688c244fb8c9a7fe91052c511d6c9` (existing built addon, not rebuilt) |
| `../governor/src/lib.rs` | `2bddb0084f56ea64a895667b56d40574c30ed611aac05dcedc20153feb873c90` |
| `../governor/csrc/governor_addon.cc` | `6d37f627787605ae45d0163513ed33f9005614da3e75871e4b98d6a286762ecb` |
| `../governor/csrc/governor_ffi.h` | `dce6cf1d36958ae4a1bf1eb86d10309c260b8f208ef0871ec08152edde8ce212` |
| Governor defaults | high `560 MiB`, low `460 MiB`, max duty `4,000 ms`, cooldown `15,000 ms`, interval `250 ms` |

The generated wrapper (`results/wrappers/engine_governor_long.sh`) adds
`--require ../governor/preload.cjs` and a numeric-only stats directory only
when the invocation entry is `*/npm-loader.js`; other probes pass through
unchanged. The preload and addon hashes are verified before and after the run.

## Method

- Reuses `../sustained/sustained.py` through an import without editing it:
  same verified embedded Node `v24.22.1` `ozma-js` host, original loader
  pins, `unshare -Urn` loopback-only network namespace, disposable HOME/work
  root, deterministic synthetic Anthropic Messages loopback provider,
  `COPILOT_PROVIDER_MAX_PROMPT_TOKENS=1000000`,
  `COPILOT_PROVIDER_MAX_OUTPUT_TOKENS=32000`, `CTXMARK_####` prompt markers,
  1,000-line replies ending `ENDREPLY####`, session-only folder confirmation,
  no credentials/tools/grants, and the same clean `/exit` check.
- One adaptive arm only: 650 turns, 1,000 lines, 75-minute cap (`4,500 s`),
  checkpoints every 10 turns, settle `0.02 s`. Partial JSON is rewritten every
  turn and any incomplete/failed report is preserved rather than replaced.
- Request/response handling is checked separately from compaction and
  truncation: 650 turn-completion requests, 650 completion responses, all
  provider requests/responses, extra compaction requests and unaccounted
  extras are accounted independently; compaction events (`compaction_start`,
  `compaction_complete`, request-byte drops) and `session.truncation` counts
  are reported separately. Exact `CTXMARK_####` provider-body markers and
  visible `ENDREPLY####` terminal markers are checked per turn.
- Governor evidence uses numeric-only per-process stats files and the actual
  parent/child process pair created by the official loader. Validation requires
  the active app child (main thread, addon loaded/initialized, matching parent
  `ppid`) to have positive samples and actual high-trigger/restore transitions,
  zero apply failures, positive active time, exact frozen config values and
  restored default mode at exit.
- Comparison reads the existing stored `sustained_default.json` and computes
  exact marker/request-response row equality, separate compaction/truncation
  equality, count equality, clean-exit equality and elapsed/PSS/RSS deltas. No
  default arm is run by this directory.

## Results

## Results

Recorded 2026-12-24 (UTC). One adaptive arm completed within the `4,500 s`
cap: **650/650 turns**, **65 checkpoints** (every 10 turns), **650/650 exact
visible `ENDREPLY####` markers**, **0 missing markers**, **0 fixture issues**,
clean `/exit` (`status 0`, no signal), disposable root cleaned, workdir
unchanged, no trusted folder persisted, no credentials/tools/grants. All
“long governor gates” passed.

Compared with stored `../sustained/results/sustained_default.json` (not rerun):

| Metric | Default (stored) | Adaptive (this run) | Delta |
| --- | ---: | ---: | ---: |
| Completed turns / visible markers | 650/650 | 650/650 | equal |
| Provider requests / responses | 651/651 | 651/651 | equal |
| Turn-completion requests / matched responses | 650/650 | 650/650 | equal |
| Extra compaction requests / unaccounted extras | 1/0 | 1/0 | equal |
| Compaction events (`start` / `complete`) | 1/1 | 1/1 | equal |
| Truncation events (`session.truncation`) | 513 | 513 | equal |
| All session events | 515 | 515 | equal |
| Compaction request bytes | 3,423,717 -> 166,572 | 3,423,717 -> 166,572 | equal |
| Exact visible marker / request-response rows | — | — | 650/650 semantic rows equal (timestamps excluded) |
| Clean `/exit`, exit status | yes, 0 | yes, 0 | equal |
| Elapsed | 1,079.143 s | 1,185.169 s | +106.026 s (+9.825%) |
| Sampled peak tree PSS | 2,781,648 KiB | 2,549,250 KiB | -232,398 KiB (-8.355%) |
| Sampled peak tree RSS | 2,888,056 KiB | 2,642,396 KiB | -245,660 KiB (-8.506%) |
| Peak checkpoint anonymous PSS | 2,734,512 KiB | 2,241,632 KiB | -492,880 KiB (-18.024%) |
| Last-turn PSS | 2,778,654 KiB | 1,525,128 KiB | -1,253,526 KiB (-45.113%) |

Request-response verification excluded only naturally varying wall-clock
timestamps from row equality and separately confirmed every request and
response timestamp is present; turn markers, in-body prompt markers, request
bytes, response markers/bytes, request counts, response counts and visible
markers matched for all 650 rows. Compaction and truncation accounting were
verified separately and matched because the adaptive arm produced the same
compaction request/event/byte-drop and `session.truncation` counts, with zero
unaccounted extra requests. (Comparison uses only the shared semantics of the
two reports; the stored default's legacy lumped count field is not present in
the current reused `sustained.py` schema, while `all_event_count` matches at
515.)

### Actual loader parent and app-child governor stats

Two numeric-only stats files were produced in `results/adaptive_runtime/` for
the actual processes created by the official loader:

| Process | PID / PPID | Samples | High triggers | Restores (low / duty / exit) | Apply on/off ok | Active total | Max active | Final mode / enabled |
| --- | --- | ---: | ---: | --- | --- | ---: | ---: | --- |
| Loader parent | 1973191 / 1973170 | 4,733 | 0 | 0 / 0 / 0 | 0 / 0 | 0 ms | 0 ms | 0 / 0 |
| Active app child | 1973208 / 1973191 | 3,367 | 74 | 21 / 53 / 0 | 74 / 74 | 245,453 ms | 4,828 ms | 0 / 0 |

The app child (main thread, addon loaded, `init_status: 1`, matching parent
`ppid`) had actual repeated transitions: 74 high-pressure engages, 21 low
restores and 53 max-duty restores (plus `cooldown_blocks: 2,139`,
`cooldown_expirations: 52`, `cooldown_ms_total: 799,724`), zero apply/sample
errors, and restored default state at exit. Effective config matched frozen
defaults exactly: `high_bytes: 587,202,560` (560 MiB), `low_bytes: 482,344,960`
(460 MiB), `max_duty_ms: 4,000`, `cooldown_ms: 15,000`,
`interval_ms: 250`. Peak pressure was `2,646,175,744` bytes; all recorded
stats values are numeric. Integrity after the run confirms the wrapper,
preload, existing addon, governor sources, `sustained.py`, stored default
report, host binary and package were unchanged (package tree
`067ea5edc3979a266acf42298ea95308a5cb38a4c5df073807c6b5d2a29657f9`, 316
files; engine `39fc8a2de280e91d00d836e330ab744b9b95f5ecbeac6464a69b75676b46ca8f`).

## Files and reproduction

| Path | Purpose |
| --- | --- |
| `long_governor.py` | One-arm 650-turn runner reusing `sustained.py` read-only, wrapper generation, stats/child validation, default comparison, gates and failure preservation |
| `test_long_governor.py` | Frozen-hash, wrapper, numeric stats/child transition, comparison/compaction/truncation and stored-result tests |
| `results/long_governor_adaptive.json` | Final 650-turn adaptive report with rows, 65 checkpoints, stats/child validation, comparison, gates and integrity hashes |
| `results/adaptive_runtime/governor-*.json` | Numeric-only loader-parent and app-child governor stats files |
| `results/wrappers/engine_governor_long.sh` | Generated opt-in wrapper used for the adaptive arm |
| `results/run_adaptive.log` | Preserved run/checkpoint stdout log |
| `results/sustained_default.partial.json` | Present only if the adaptive arm failed/timed out; preserved failure report |
| `README.md` | Setup, frozen pins, accounting, results and limitations |

```sh
cd ozma/scripts/intent_pilot/js_runner/j12/long_governor
python3 long_governor.py
python3 -m unittest -v test_long_governor.py
```

`long_governor.py` refuses to overwrite an existing final report, wrapper or
stats directory, so reruns cannot silently replace preserved evidence.

## Limits

- **Shared-host, single-pair:** this is one sequential adaptive arm compared
  with one previously stored default arm on a shared Linux host. Concurrent
  jobs/load, host state and time drift were not controlled; it is not a
  randomized or repeated median and cannot establish stable production gains.
- **Single host/fixture:** one pinned Linux x86-64 sample, embedded Node
  `24.22.1`, original `@github/copilot@1.0.63`, synthetic deterministic
  loopback model with no real inference, account, tools, edits or prompts.
  No production/live-release or general speed claim follows.
- **Sampling:** the governor samples at 250 ms with cumulative numeric
  counters written at process exit; transient peaks and individual transition
  timestamps are not captured. The wrapper/preload is inherited only because
  the official loader propagates `process.execArgv` to its app child.
- **Isolation:** network denial applies only inside the arm's private
  `unshare -Urn` user/network namespace; no sibling edits or default rerun
  were performed, and controls remain untouched.
