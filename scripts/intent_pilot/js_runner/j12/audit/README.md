# J12 report audit

Offline Rust CLI that audits a matched pair of standard engine24 reports with
any positive number of turns. It does not run the Node/Copilot experiment or
use the network. The only crate dependency is the cached `serde_json`, pinned
by `Cargo.lock`; the crate is its own Cargo `[workspace]`.

There are two explicit modes:

- default strict control mode for `engine24_loader_default.json` /
  `engine24_loader_optimize.json`;
- `--governor-summary FILE` mode for the governor pair
  `../governor/results/governor_default.json` and
  `../governor/results/governor_adaptive.json` plus
  `../governor/results/governor_summary.json`.

Governor reports both use `arm: loader_default` and empty `node_options`,
because the generated wrapper supplies `--require` and the numeric stats
directory. Control mode still rejects that pair, and governor mode rejects
control reports; the original strict checker is shared and not weakened.

## Build, test, run

From this directory:

```sh
cargo build --offline
cargo test --offline
./target/debug/ozma-j12-audit \
  ../../session/newer/results/engine24_loader_default.json \
  ../../session/newer/results/engine24_loader_optimize.json \
  --output results/audit.json
./target/debug/ozma-j12-audit \
  ../governor/results/governor_default.json \
  ../governor/results/governor_adaptive.json \
  --governor-summary ../governor/results/governor_summary.json \
  --output results/governor_audit.json
```

The two positional inputs are default first and the comparison arm second.
`--governor-summary FILE` is the only switch that selects governor mode.
`--output <path>` writes the same sanitized JSON that otherwise goes to stdout.
Exit status is `0` only for a diagnostic pass, `1` for fail, rejected or
incomplete evidence, and `2` for usage or file-read errors. Input paths are not
echoed into the report; only sanitized basenames appear.

## Frozen diagnostic decision

Thresholds are fixed from `internal/specs/ozma-js-residency-j12.md` section 4
and are repeated in every audit output:

- `min_peak_pss_reduction_pct = 25.0`: optimize's independently recomputed
  peak sampled tree PSS must be at least 25% lower than default's.
- `max_added_elapsed_time_pct = 15.0`: optimize elapsed time must be no more
  than 15% above default's.
- Identical visible markers and request/compaction accounting, clean `/exit`,
  no timeouts/failures, independent peak recomputation, contamination and
  namespace checks, and no unexpected tool grants are correctness gates.
- A default/optimize pair is one pair, so a pass is always marked
  `exploratory: true`, `confirmed: false`, and is not a confirmed claim.

Decision statuses:

- `rejected`: any validation error; never passes.
- `incomplete`: structurally valid but required evidence is missing (for
  example no observed compaction, missing checkpoints or baseline, or a
  missing reported peak); never passes.
- `fail`: valid and complete, but at least one diagnostic threshold is missed.
- `pass`: valid, complete, correctness gates met, and both thresholds met;
  still exploratory single-pair evidence.

## Validation and analysis

The audit rejects, without panicking on malformed JSON:

- wrong arm/order or arm settings, non-standard `row_fields`, wrong row
  length, row/turn count mismatch, non-contiguous turns, and any missing,
  repeated, or mismatched request/response/visible marker;
- unclean close, nonzero exit, signal, non-`/exit` close, timeout, recorded
  failure, partial result, pending incomplete request, or missing completion
  checks;
- credential/environment contamination, workspace contamination or persisted
  trust, non-loopback-only namespaces, default routes, external connectivity,
  unexpected auth headers, sensitive path/secret patterns, or tool grants;
- incomplete request accounting across rows, `counts_distinct`,
  `request_response_evidence`, and per-turn extra request records;
- incomplete compaction accounting across event types/counts, extra provider
  requests, byte drop events recomputed from rows, flags, and logs;
- reported peak PSS/RSS or last-turn PSS that disagrees with per-row values, or
  inconsistent row memory accounting.

Reported values are never trusted for the decision: peak PSS, RSS, anonymous
PSS, and file PSS are independently recomputed from `rows`, and any mismatch
with reported `peak_pss_kib` / `peak_rss_kib` rejects the pair. Analysis output
includes paired same-turn optimize/default ratios for PSS, anonymous PSS, file
PSS, RSS, request bytes, and response bytes (plus summary statistics), latency
delta/ratio/percent overhead, recomputed peaks and deltas, and pre/post
compaction memory retention from rows-derived request-byte drops. Missing
evidence is listed in `missing_data` rather than silently treated as success.

## Governor summary mode

Governor mode layers strict governor checks on top of the unchanged report
checker:

- both reports must be the loader-default shape with empty node options;
- summary identity fields must match the frozen research string, engine
  runtime `v24.22.1`, `100` turns, `1000` lines, `1000000` prompt-token limit,
  sequential order `default`, `adaptive`, and pinned engine/preload/wrapper/
  addon SHA-256 digests;
- summary `default` and `adaptive` snapshots must match every compact field of
  the corresponding report (including counts, compaction drops, close,
  workspace, baseline, peaks, and elapsed), preventing stale or swapped
  pairing; the recomputed comparison deltas/percentages must match the summary;
- embedded adaptive runtime counters must be all-numeric, have exactly two
  main-thread records forming one loader-parent to active-app-child tree, and
  match every recomputed child-coverage field;
- frozen governor policy settings are checked on every runtime record:
  `560 MiB` high watermark (`587202560` bytes), `460 MiB` low watermark
  (`482344960` bytes), `4000 ms` max duty, `15000 ms` cooldown, and `250 ms`
  interval;
- no runtime errors are allowed: addon loaded, init status `1`, no unsupported
  engine/load/init/sample/apply failures, timer `unref`, and main-thread only;
- trigger/restore accounting must balance (`high_triggers` equals
  `apply_on_ok` and equal low/duty/manual/exit restores; `apply_off_ok` equals
  those restores; manual restores are zero);
- the active app child must have positive actual triggers/on-applies/samples,
  and every runtime record must exit inactive (`mode=0`, `enabled=0`,
  `state=0`);
- peak/last pressure and heap/anon byte counters must be internally consistent;
- when the sibling `adaptive_runtime` directory exists next to the summary file,
  its `governor-*.json` files must match the embedded runtime counters exactly.

The audit recomputes all ten summary gates (`visible_marker_rows_equal`,
`request_response_rows_equal`, `compaction_observed_equal`, `both_clean_exit`,
`both_completed`, `peak_pss_reduction_at_least_25pct`,
`elapsed_increase_at_most_15pct`, `adaptive_child_coverage`,
`child_high_triggers_positive`, `all_stats_numeric`), compares them to the
summary claims, and emits `governor.gates`, `all_gates_passed`,
`governor_gate_passed`, and `full_gate_passed`. Any identity, stale-pairing,
coverage, setting, error, exit, or gate mismatch rejects the pair; the decision
still requires the same frozen `25%` PSS and `15%` elapsed thresholds and
remains one exploratory pair (`confirmed: false`).

## Audited 100-turn evidence

- Control pair (`results/audit.json`): valid and complete with identical
  marker/request/compaction accounting and clean exits. Independently
  recomputed peaks are default PSS `980309 KiB` / RSS `1027012 KiB` /
  anonymous PSS `891680 KiB` and optimize PSS `473021 KiB` / RSS `523688 KiB` /
  anonymous PSS `387476 KiB` (peak PSS reduction `51.7478%`, meeting the 25%
  target). Elapsed time rises from `93.17 s` to `182.799 s` (`+96.1994%`),
  exceeding the 15% limit, so the frozen decision is `fail`
  (`passed: false`) as a single exploratory pair. Post-compaction anonymous PSS
  lows are `701752 KiB` default and `338620 KiB` optimize.
- Governor pair (`results/governor_audit.json`): valid and complete, full
  governor gate recomputed true. Default/adaptive peaks are PSS `874818` /
  `640028 KiB` (reduction `26.8387%`, meeting the 25% target) and elapsed
  `102.888` / `108.745 s` (`+5.6926%`, within the 15% limit), so the frozen
  decision is `pass` (`passed: true`) as a single exploratory pair
  (`exploratory: true`, `confirmed: false`). Recomputed coverage has parent
  `433` samples with `0` triggers and active app child `399` samples with `3`
  high triggers, `3` low restores, `3` apply-on and `3` apply-off acknowledgements,
  ending inactive. All ten summary gates match recomputation, and the sibling
  runtime files match the embedded counters.

## Files

- `src/lib.rs`: validation, governance checks, recomputation, metrics,
  decision and helpers.
- `src/main.rs`: offline CLI and sanitized output writer.
- `tests/audit_tests.rs`: control-mode existing-evidence test, synthetic
  passing and incomplete cases, variable turn counts, and tampered negative
  fixtures.
- `tests/governor_tests.rs`: actual governor pair full-gate test, stale/forged
  pairing/identity/settings/error/exit/coverage/gate mutations, runtime-file
  mismatch, malformed input, and control-mode isolation.
- `results/audit.json`: sanitized audit of the existing control 100-turn
  evidence.
- `results/governor_audit.json`: sanitized audit of the existing governor
  100-turn pair and summary.
