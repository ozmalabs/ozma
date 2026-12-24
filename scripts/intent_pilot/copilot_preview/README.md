> Publication copy: `results/report.summary.json` contains aggregate results. The original trial report, CLI executable and session data are omitted.

# Copilot transparent preview feasibility

Scope: `internal/specs/copilot-transparent-preview.md`.
This is a disposable local PTY feasibility experiment only. It is an external
residency control, not native JS lowering, and it does not establish a
production or shipping benefit.

## Launcher and policy

- Source: `launcher/src/lib.rs`, `launcher/src/main.rs`.
- Target: explicit absolute, unmodified path
  `/tmp/opencode/e-copilot/node_modules/@github/copilot-linux-x64/copilot`.
  No `PATH` lookup or shell is used, so there is no launcher recursion.
- Behavior: pass-through `exec` of the pinned Copilot CLI 1.0.129 with the
  original arguments, inherited environment, stdin/stdout/stderr, terminal
  and working directory.
- Opt-in: only `COPILOT_PREVIEW_ALLOCATOR_POLICY=disposable` sets
  `MALLOC_ARENA_MAX=2` and `MALLOC_TRIM_THRESHOLD_=131072` in the executed
  process. Unset or any other value leaves stock environment behavior intact.
- No installed configuration or Copilot files are changed. The pinned binary
  SHA-256 was
  `d1eadd609a339dfd7131a677b375885dee1eeedf27fffe93c06a40d1db0a5bb3`
  both before and after the experiment.
- `policy-wrapper.sh` is experiment-only glue because the sibling
  `claude_bench/acquire/terminal.py` replaces its child environment. It sets
  the opt-in marker and execs the Rust launcher, which execs Copilot.

## Matched protocol and measurements

Unmodified `../claude_bench/acquire/terminal.py` ran against the stock binary
(A) and the policy wrapper (B) using the shared loopback Anthropic-fixture
model. Two matched order-balanced pairs ran: pair 1 `AB`, pair 2 `BA`
(four trials total). Each trial used 40 turns (41 terminal rows, end markers
`ENDREPLY0000` through `ENDREPLY0040`), 1,000-line responses, `--settle .12`
and a 40x120 PTY. Values are KiB for process-tree `smaps_rollup` samples after
the settle interval; idle is the 10 s quiet sample. Wall is the full
`terminal.py` invocation time in seconds, including startup and its final
quiet wait.

| Pair / order / arm | Wall s | Peak Pss | Peak Rss | Peak Pss_Anon | Idle Pss | Idle Rss | Idle Pss_Anon |
|---|---:|---:|---:|---:|---:|---:|---:|
| 1 AB stock | 61.070 | 504,039 | 508,100 | 316,300 | 432,305 | 436,416 | 244,616 |
| 1 AB policy | 65.286 | 489,296 | 493,432 | 301,564 | 416,267 | 420,436 | 228,568 |
| 2 BA policy | 63.731 | 499,229 | 503,416 | 311,500 | 412,309 | 416,512 | 224,596 |
| 2 BA stock | 63.517 | 512,116 | 516,292 | 324,376 | 425,658 | 429,836 | 237,920 |
| Median stock | 62.294 | 508,077 | 512,196 | 320,338 | 428,981 | 433,126 | 241,268 |
| Median policy | 64.508 | 494,262 | 498,424 | 306,532 | 414,288 | 418,474 | 226,582 |

Paired policy minus stock changes:

| Pair | Wall s | Peak PSS | Peak RSS | Peak anon PSS | Idle PSS | Idle RSS | Idle anon PSS |
|---|---:|---:|---:|---:|---:|---:|---:|
| 1 AB | +4.216 (+6.90%) | -14,743 (-2.92%) | -14,668 (-2.89%) | -14,736 (-4.66%) | -16,038 (-3.71%) | -15,980 (-3.66%) | -16,048 (-6.56%) |
| 2 BA | +0.214 (+0.34%) | -12,887 (-2.52%) | -12,876 (-2.49%) | -12,876 (-3.97%) | -13,349 (-3.14%) | -13,324 (-3.10%) | -13,324 (-5.60%) |

## Exact continuity

- All 41 expected response end markers matched in all four trials (41/41 per
  trial; `terminal.py` would have failed otherwise).
- Request marker counts were identical across all four trials at every row:
  `[1, 2, ..., 41]` for turns 0..40.
- Response byte lengths matched across all four trials per turn.
- This checks marker/request continuity on the synthetic no-tool workload; it
  does not prove full interactive, tool, or transcript compatibility.

## Feasibility reading

The policy was executable transparently and preserved the observed marker and
response continuity. Both pairs showed lower sampled peak and idle PSS/RSS,
mostly in anonymous PSS, around 12.5-15 MB peak and 12.8-16 MB idle. File-backed
PSS did not meaningfully change. Wall time did not improve (two slow pairs out
of two, +6.9% and +0.34%). With only two synthetic pairs on one pinned
executable, this supports only P1/P2 feasibility for further disposable tests.
It does not demonstrate repeatable whole-tree production benefit, backend-owned
work, or full interactive compatibility, so no transparent accelerator is
claimed or shipped.

## Files and reproduction

- `launcher/`: Rust pass-through launcher and tests.
- `policy-wrapper.sh`: experiment-only opt-in wrapper for `terminal.py`.
- `run_pairs.py`: runs the matched pairs and writes compact sanitized results
  to `results/report.json`.
- `test_preview.py`: fast unit tests for validation, compaction and continuity.
- `results/report.json`: exact per-trial and paired summaries (no raw paths,
  credentials or unsanitized logs).

```sh
cd ozma/scripts/intent_pilot/copilot_preview
cargo build --offline --release --manifest-path launcher/Cargo.toml
cargo test --offline --manifest-path launcher/Cargo.toml
python3 -m unittest -v test_preview.py
python3 run_pairs.py
```
