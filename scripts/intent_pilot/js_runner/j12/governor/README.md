# J12 governor — native hysteresis around V8 memory-saver mode

This directory contains an **opt-in** policy experiment only. A native Rust
hysteresis state machine controls V8's supported
`v8::Isolate::SetMemorySaverMode(bool)` interface through a tiny C++20 N-API
addon bridge. It is loaded explicitly with `--require` at the main application
isolate and never modifies Copilot, prompts, compaction, sessions or the host
binary.

No forced GC, heap snapshot, inspector hook, symbol patch or object-eviction
hook is used. Only numeric counters and aggregates are recorded.

## Target API and blocker check

- Header inspected read-only:
  `/tmp/opencode/ozma-engine24/pkg/headers/node-v24.22.1/include/node/v8-isolate.h:844`
  declares `void SetMemorySaverMode(bool memory_saver_mode_enabled);`.
- The pinned library
  `/tmp/opencode/ozma-engine24/pkg/extracted/package/libnode.so.137` exports
  `_ZN2v87Isolate18SetMemorySaverModeEb` (`nm -D --defined-only`).
- Engine: `/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js`
  (`v24.22.1`). No symbol blocker was found in this pinned target.

If an engine does not export the symbol, the addon is linked with
`-Wl,-z,now` and no direct `libnode` dependency, so `require()` fails eagerly
and safely. `preload.cjs` catches the load error and continues in fallback
mode: `addon_loaded: 0`, `unsupported_engine: 1`, no crash and no terminal
noise. This was tested on the Node 22 `ozma-js` binary and system Node 20.

## Files and layout

| Path | Purpose |
| --- | --- |
| `src/lib.rs` | Rust hysteresis state machine, numeric counters, `/proc/self/smaps_rollup` anonymous query, C ABI exports and unit tests |
| `Cargo.toml` | Standalone crate (`rlib` + `staticlib`), no third-party dependencies |
| `csrc/governor_ffi.h` | C ABI shared with the C++ bridge |
| `csrc/governor_addon.cc` | Tiny C++20 N-API bridge: numeric marshalling and the one `SetMemorySaverMode` call |
| `preload.cjs` | Opt-in `--require` preload: main-thread guard, 250 ms unref timer, numeric stats, exit cleanup |
| `build.sh` | Offline Cargo release build plus C++20 addon link |
| `scripts/run_pair.py` | Sequential default vs adaptive 100-turn comparison using read-only `../../session/newer/pty_engine24.py` |
| `tests/test_governor.py` | Integration tests: toggle, duty/cooldown, exit restore, worker protection, unsupported fallback, actual loader child coverage |
| `results/governor_default.json` | Saved 100-turn default PTY arm |
| `results/governor_adaptive.json` | Saved 100-turn adaptive PTY arm |
| `results/governor_summary.json` | Comparison, gates and per-process numeric runtime counters |
| `results/adaptive_runtime/` | Per-process numeric-only counter files from the adaptive arm |
| `results/calibration/` | Preserved exploratory 30/60-turn calibration attempts (numeric aggregates) |
| `results/verification.json` | Test/clippy/build/symbol/gate summary |
| `results/pair_run.log` | Preserved pair run log with checkpoints and summary |
| `results/wrappers/engine_governor.sh` | Generated wrapper used only for the adaptive arm |

## Policy design

`preload.cjs` starts a 250 ms timer and calls `.unref()` so the timer does not
keep the process alive. Every tick it passes `process.memoryUsage()` numbers
(`heapUsed`, `heapTotal`, `external`, `rss`) to the native addon. Rust reads
`Anonymous:` from `/proc/self/smaps_rollup` for the same process (falling back
to `rss` if unavailable). Pressure is
`max(heapUsed + external, anonymous_bytes)`.

Defaults (overridable for tests with numeric environment variables):

| Setting | Default | Environment override |
| --- | ---: | --- |
| High watermark | 560 MiB | `OZMA_GOVERNOR_HIGH_MIB` |
| Low watermark | 460 MiB | `OZMA_GOVERNOR_LOW_MIB` |
| Maximum active duty | 4,000 ms | `OZMA_GOVERNOR_MAX_DUTY_MS` |
| Cooldown after duty restore | 15,000 ms | `OZMA_GOVERNOR_COOLDOWN_MS` |
| Sampling interval | 250 ms | `OZMA_GOVERNOR_INTERVAL_MS` |

State transitions:

1. **Default -> Active:** pressure at/above high watermark calls
   `SetMemorySaverMode(true)`.
2. **Active -> Default:** pressure at/below low watermark calls
   `SetMemorySaverMode(false)`.
3. **Active -> Cooldown:** after the maximum duty window, calls
   `SetMemorySaverMode(false)` and ignores high pressure until cooldown
   expires (`cooldown_blocks` counts those samples).
4. **Disable / exit / addon env cleanup:** restores `SetMemorySaverMode(false)`
   if memory saver was engaged.
5. **Worker threads:** preload checks `worker_threads.isMainThread`; a worker
   skips addon initialization, creates no timer and never touches the main
   isolate.

Only numeric counters are exposed by `stats()` or written to
`OZMA_GOVERNOR_STATS_FILE` / `OZMA_GOVERNOR_STATS_DIR`:
`addon_loaded`, `init_status`, `unsupported_engine`, `load_error`, `init_error`,
`sample_errors`, `timer_unref`, `samples`, `high_triggers`, `low_restores`,
`duty_restores`, `cooldown_blocks`, `cooldown_expirations`, `manual_restores`,
`exit_restores`, `apply_on_ok`, `apply_off_ok`, `apply_failures`,
`active_ms_total`, `max_active_ms`, `cooldown_ms_total`,
`peak_pressure_bytes`, `peak_heap_used_bytes`, `peak_heap_total_bytes`,
`peak_external_bytes`, `peak_anon_bytes`, `last_*_bytes`, `state`, `mode`,
`enabled`, configuration values, `pid`/`ppid`, `main_thread`/`worker_thread`.
No heap content, prompt text, paths or credentials are reported.

## Build and test

Requirements: Linux x86-64, Rust/Cargo, `g++`, Python 3 with `pexpect`/`psutil`
for the PTY comparison, and the pinned Node 24 headers. No network is needed.

```sh
cd ozma/scripts/intent_pilot/js_runner/j12/governor
bash build.sh
CARGO_TARGET_DIR=build/cargo-target cargo test --offline
CARGO_TARGET_DIR=build/cargo-target cargo clippy --offline --all-targets -- -D warnings
python3 -m unittest -v tests/test_governor.py
```

`OZMA_NODE_INCLUDE` can override the header directory. `build.sh` writes
`build/ozma_governor.node`; no source or binary outside this directory is
edited.

## 100-turn comparison

The pair runner invokes the existing read-only
`../../session/newer/pty_engine24.py` twice with `--arm loader_default`,
`--turns 100`, `--lines 1000`, the official `npm-loader.js`, the original
1.0.63 package, `COPILOT_PROVIDER_MAX_PROMPT_TOKENS=1000000`, synthetic
loopback-only Anthropic provider, disposable HOME/work directory, no tools and
no credentials. The real engine runs unchanged in the default arm. In the
adaptive arm a generated wrapper adds `--require .../preload.cjs` only for
`npm-loader.js`; `--version` probes pass through untouched. Both processes
created by the official loader (loader parent and active app child) inherit
the preload through Node's `process.execArgv`.

```sh
python3 scripts/run_pair.py
```

### Recorded result (one sequential pair, default then adaptive)

Shared-host load was visible during the pair (other J12 jobs were running; the
contemporaneous default itself took `102.888 s` versus `93.170 s` in the
earlier stored default report). This is one exploratory pair per the J12 spec,
not a repeated median.

| Metric | Default | Adaptive | Change |
| --- | ---: | ---: | ---: |
| Completed turns / visible markers | 100/100 | 100/100 | equal |
| Provider requests / server responses | 101/101 | 101/101 | equal |
| Extra compaction request turns | turn 62 | turn 62 | equal |
| Compaction request bytes | 3,423,702 -> 166,557 | 3,423,702 -> 166,557 | equal |
| Clean `/exit`, exit status | yes, 0 | yes, 0 | equal |
| Elapsed | 102.888 s | 108.745 s | +5.857 s (+5.693%) |
| Sampled peak tree PSS | 874,818 KiB | 640,028 KiB | -234,790 KiB (-26.839%) |
| Sampled peak tree RSS | 988,376 KiB | 755,756 KiB | -232,620 KiB |
| Last-turn PSS | 804,893 KiB | 576,252 KiB | -228,641 KiB |

All gates passed: peak PSS reduction >=25%, elapsed increase <=15%, identical
visible marker rows, identical request/response rows, identical compaction
accounting, both completed, both clean `/exit`, child coverage present, child
triggers positive, all stats numeric. Workspace checks: disposable roots
cleaned, work directories unchanged, no trusted folder persisted.

### Actual child coverage and counters

Two numeric counter files were written in `results/adaptive_runtime/`:

| Process | Samples | High triggers | Low restores | Active total | Max active | Exit mode |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Loader parent (`ppid` outside stats) | 433 | 0 | 0 | 0 ms | 0 ms | 0 |
| Active app child (`ppid` = parent pid) | 399 | 3 | 3 | 4,488 ms | 3,177 ms | 0 |

The active terminal isolate is the app child; it loaded the addon, sampled
399 times, toggled memory saver 3 times, restored below the low watermark 3
times and ended in default mode. The loader parent loaded the governor too but
had zero triggers. No worker in the pair was active; worker protection is
verified separately by the integration test.

### Preserved exploratory attempts

`results/calibration/` keeps the 30/60-turn tuning attempts and their numeric
summaries. The selected defaults (`560/460 MiB`, `4 s` duty, `15 s` cooldown)
came from the last 60-turn exploratory run (`peak_pss_kib: 651,821`,
`elapsed_s: 67.607`); earlier attempts either tracked memory too weakly or
spent too much time in memory-saver mode. Those exploratory runs are not
counted as matched 100-turn results.

## Tests and verification

- Rust unit tests: 9 passed — hysteresis low restore, max duty + cooldown,
  low-pressure cooldown, manual disable restore, exit restore count,
  external/anonymous pressure, failed apply, invalid config, smaps parser.
- Cargo clippy (`--all-targets -- -D warnings`): clean.
- Integration tests: 6 passed:
  1. Real V8 toggle via addon, `disable()` restores default, numeric-only
     stats and stats file, timer `unref` set.
  2. Duty-window restore and cooldown blocking/expiration with repeated
     triggers.
  3. Exit while active restores default (`exit_restores: 1`, `mode: 0`).
  4. Worker thread with `--require` skips addon initialization and cannot
     overwrite main process stats.
  5. Unsupported engines (Node 22 `ozma-js`, Node 20) run normally and report
     `unsupported_engine: 1`, `addon_loaded: 0`.
  6. Actual loader run (1-turn PTY) produces separate parent and app-child
     numeric stats files with matching `ppid` and positive child samples and
     triggers.

## Independent validation — frozen policy (no further tuning)

A second validation run used the frozen defaults (`560/460 MiB`, `4 s/15 s`,
`250 ms`) without changing policy source. Hashes of `preload.cjs`, `src/lib.rs`,
`csrc/governor_addon.cc`, `build/ozma_governor.node` and the original
`results/governor_default.json`, `results/governor_adaptive.json`,
`results/governor_summary.json` matched before and after validation. The
original pair remains at `results/governor_default.json` and
`results/governor_adaptive.json`; three new pairs were saved in separate
directories under `results/validation/` in sequential order **BA, AB, BA**
(original was **AB**), all four included with none excluded.

- Per-pair evidence:
  `results/validation/pair_BA_1/`, `pair_AB_2/`, `pair_BA_3/` (reports,
  wrapper, numeric runtime stats, `load.json`, logs).
- Full aggregate: `results/validation/aggregate.json`
  (`paired_metric_aggregate`, `telemetry_aggregate`, `compaction_summary`,
  per-pair targets/correctness/issues, all load samples).
- Verification: `results/validation/validation_verification.json`.
- Runs used a fixed clean runner environment (`HOME`, `TMPDIR`, `PATH`,
  `LANG`); wrapper contained no threshold environment overrides; all adaptive
  runtime stats reported the frozen config exactly
  (`high_bytes 587202560`, `low_bytes 482344960`, `max_duty_ms 4000`,
  `cooldown_ms 15000`, `interval_ms 250`).

### Per-pair results (KiB; B minus A differences)

| Pair / order | Peak PSS default -> adaptive | Peak PSS-anon default -> adaptive | Elapsed default -> adaptive | Peak PSS diff | PSS-anon diff | Elapsed diff | Both targets (total + time) |
| --- | --- | --- | --- | ---: | ---: | ---: | --- |
| pair1 original **AB** | 874,818 -> 640,028 | 852,744 -> 617,296 | 102.888 -> 108.745 s | -234,790 (-26.839%) | -235,448 (-27.611%) | +5.857 s (+5.693%) | yes |
| pair2 **BA** | 891,272 -> 708,599 | 868,228 -> 663,280 | 102.433 -> 106.458 s | -182,673 (-20.496%) | -204,948 (-23.605%) | +4.025 s (+3.929%) | **no** |
| pair3 **AB** | 923,198 -> 923,715 | 910,320 -> 904,184 | 107.103 -> 109.478 s | +517 (+0.056%) | -6,136 (-0.674%) | +2.375 s (+2.217%) | **no** |
| pair4 **BA** | 951,392 -> 638,022 | 928,968 -> 619,372 | 102.435 -> 109.660 s | -313,370 (-32.938%) | -309,596 (-33.327%) | +7.225 s (+7.053%) | yes |

Both target counts across four pairs: peak total PSS reduction >=25% **2/4**,
peak PSS-anon reduction >=25% **2/4**, elapsed increase <=15% **4/4**, both
total-PSS-and-time targets **2/4**, both anon-PSS-and-time targets **2/4**.
The two failed pairs are preserved and included; nothing was excluded.
`pair2_BA` missed peak reduction at -20.496% (anon -23.605%) with time
+3.929%. `pair3_AB` had essentially no peak reduction (+0.056% total PSS,
-0.674% anon) despite 6 high triggers, 2 low restores, 4 duty restores and
21,862 ms active time; its adaptive peak reached 923,715 KiB / anon 904,184
KiB. This shows the adaptive policy is not repeatably meeting the 25% peak
gate under these paired runs.

### Four-pair medians and ranges

| Metric | Default median (min..max) | Adaptive median (min..max) | Paired diff median (min..max) | Paired % median (min..max) |
| --- | --- | --- | --- | --- |
| Peak PSS total | 907,235 (874,818..951,392) | 674,313.5 (638,022..923,715) | -208,731.5 (-313,370..+517) | -23.667% (-32.938..+0.056%) |
| Peak PSS anon | 889,274 (852,744..928,968) | 641,326 (617,296..904,184) | -220,198 (-309,596..-6,136) | -25.608% (-33.327..-0.674%) |
| Elapsed (s) | 102.662 (102.433..107.103) | 109.112 (106.458..109.660) | +4.941 (+2.375..+7.225) | +4.811% (+2.217..+7.053%) |
| Peak RSS | 1,024,852 (988,376..1,064,516) | 779,790 (755,756..1,042,652) | -217,378 (-306,668..-3,184) | — |
| Last-turn PSS total | 821,437.5 (804,893..861,956) | 578,541 (562,061..913,170) | -227,468 (-273,689..+51,214) | — |
| Last-turn PSS anon | 800,196 (784,700..847,064) | 553,952 (543,380..894,472) | -231,960 (-269,888..+47,408) | — |

### Telemetry, compaction and parity

- Child telemetry across the four adaptive arms: samples median 400
  (range 386..401), high triggers median 2.5 (2..6), low restores median 2
  (2..3), duty restores median 0 (0..4), cooldown blocks median 0 (0..176),
  cooldown expirations median 0 (0..3), active ms total median 5,311
  (2,742..21,862), max active ms median 3,227.5 (2,230..4,256), peak anon
  bytes median 664,983,552 (638,889,984..940,457,984). Parent loader had 0
  high triggers in all pairs; child ended mode 0 and enabled 0 in all four
  pairs; all runtime values were numeric.
- Compaction was identical in all eight arms: one observed compaction at
  turn 62 -> 63, request bytes `3,423,702 -> 166,557` (`-3,257,145`).
- Exact byte/marker parity: all eight arm reports had one identical row/
  accounting hash (`all_arms_exact_byte_marker_parity: 1`), 100/100 visible
  markers, 101/101 provider requests/responses, identical response bytes and
  identical compaction; clean `/exit` in 4/4 pairs. Child coverage 4/4;
  frozen config 4/4; wrapper threshold overrides 0; external environment
  identity differences 0.
- Shared-host load (monitored for the three new pairs; original pair predates
  the monitor): pair2 load1 mean/max 10.322/12.694, pair3 13.003/16.551,
  pair4 9.475/10.750; `ozma_js` processes mean/max 7.144/10, 10.301/15,
  8.665/12. Host load at aggregation was `[8.807, 10.052, 9.515]`.
- After validation, `cargo test --offline` (9/9), `cargo clippy
  --all-targets -- -D warnings` and `python3 -m unittest -v
  tests/test_governor.py` (6/6) all still pass.

## Limits

- Separate research only; no edits outside this directory. The pinned package,
  sibling session reports and read-only `pty_engine24.py` were not modified.
- One 100-turn pair under shared-host load is exploratory; no claim of
  production speed, summary quality, or stable median benefit follows.
- Only the synthetic loopback provider and synthetic text turns were used.
  No real account, credentials, tools, file edits or external inference were
  used.
- The policy controls V8's collector policy only. It does not replace a
  representation, evict live JS values, or establish ownership/lifetime of
  retained objects.
- Sampling is deliberately low-frequency (250 ms) and may miss transient
  peaks; raw heaps are never persisted.
- Worker threads are protected by skipping governor initialization there; child
  processes receive the preload only when Node propagates `process.execArgv`
  as the official loader does in the interactive path.
