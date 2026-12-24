# J12 static review — alternate follow-up evidence

Independent, offline Rust validator for the existing four reports
`../policy/alternate/results/alternate_pair{1,2}_{default,selected}.json`.
It only reads those files (or copies passed as arguments); it does not run
trials, write running-job state, inspect sibling runners, or modify anything
outside this directory. It is a standalone Cargo `[workspace]` whose only
dependency is cached `serde_json`, pinned by `Cargo.lock`.

## Build, test, run

From this directory:

```sh
cargo build --offline
cargo test --offline
cargo clippy --offline --all-targets -- -D warnings
./target/debug/ozma-j12-static-review \
  --results-dir ../policy/alternate/results \
  --output results/static_review.json
```

With no path arguments the binary defaults to
`../policy/alternate/results/alternate_pair{1,2}_{default,selected}.json`.
`--results-dir DIR` reads the four standard filenames from `DIR`; otherwise
four report paths may be passed in any order (runs are identified by their
`pair_id` and `role`, and duplicates/missing runs are rejected).
`--output <path>` writes the sanitized JSON report; otherwise it is printed to
stdout. Exit status is `0` for a complete pass, `1` for fail, rejected, or
incomplete evidence, and `2` for usage or I/O failure. Input paths are not
echoed; only sanitized basenames appear.

## Verification performed

- **Fixed 100-turn/follow-up identity:** exactly four runs covering
  `pair1_default`, `pair1_selected`, `pair2_selected`, `pair2_default` with
  fixed run IDs/arms, candidates (`default` vs `hgp50_mss8`), pair IDs, ABBA
  positions (`default` first in `pair1`, `selected` first in `pair2`), phase
  `final`, frozen label, criteria SHA-256, parent criteria SHA-256, and plan
  SHA-256; all require 100 turns, 1000 lines, `1,000,000` prompt-token ceiling,
  `32,000` output-token ceiling, `0.02 s` settle, and `720 s` arm limit.
- **Same-turn markers/lengths/accounting:** 100 rows of the standard 16-field
  layout, contiguous turns `0..99`, exact `CTXMARK_####` and `ENDREPLY####`
  markers, in-body prompt markers, visible markers, request/response bytes,
  new and extra requests, cumulative server responses, per-row memory
  consistency, counts/evidence/extra-request records, and one compaction with
  rows-derived request-byte drop. Cross-run same-turn marker/length and
  request/response accounting sequences, counts, evidence, extra turns, and
  compaction accounting must be identical.
- **Independent recomputation:** peak PSS, peak RSS, and last-turn PSS are
  recomputed from each run's rows and checked against the reported values;
  all ratios/targets use recomputed peaks.
- **Targets:** J12 frozen targets (`>=25%` peak PSS reduction and `<=15%` added
  elapsed) are evaluated on the ratio of the two default/selected arm medians
  and separately for each individual pair. Per-pair ratios, reductions, added
  elapsed fractions, fixed order, and outcome are reported; paired medians are
  reported too.
- **Contamination and clean semantics:** clean `/exit` exit `0` with no
  signal, no timeout/failure/partial result, zero missing markers, credentials
  and ambient environment absent, credentials not forwarded to children,
  loopback-only namespace with no default route/external connect, workspace
  unchanged/cleaned and no persisted trusted folder, loopback BYOK provider,
  no auth headers, no tool grants, and all 18 completion checks explicitly
  true.
- **Host load:** start/end `load1`, load averages, CPU count, runnable count,
  and `load1_delta` are checked for presence, numeric sanity, and delta
  agreement within rounding tolerance.
- **Child inheritance evidence:** `process_evidence` must show loader and app
  child seen, addon options checks true, both `npm-loader.js` and `index.js`
  entries under `ozma-js`, expected options present and equal to the run's
  fixed options, and matching process count.
- **Fixed flags:** default runs require empty node options; selected runs
  require exactly `--heap-growing-percent=50 --max-semi-space-size=8` on the
  arm, expected list, and every loader/app-child process entry. Forbidden
  full-GC substrings (`expose-gc`, `gc-global`, `stress-compaction`, `full-gc`,
  `gc-interval`) are rejected; `forced_full_gc_flags` must be an observed empty
  array and `no_forced_full_gc` must be true.

## Unavailable evidence vs observed absence

The output keeps these distinct:

- `unavailable_evidence`: required evidence metadata is absent or null, so it
  cannot be checked (for example missing `process_evidence`,
  `forced_full_gc_flags`, `node_options`, `host_load`, checkpoints, or a
  completion-check key). With no structural errors the result is
  `valid: true`, `data_complete: false`, status `incomplete`, and it never
  passes.
- `observed_absence`: the evidence is present and affirmatively records a
  required failure/absence (for example `app_child_seen: false`,
  `all_expected_options_present: false`, a missing expected option, missing
  `index.js`/`npm-loader.js` process entry, `child_inheritance` check false, or
  a selected node-options list missing a fixed flag). This is a validation
  error: `valid: false`, status `rejected`.
- Per-run `evidence.child_inheritance` and `evidence.fixed_flags` entries carry
  `status` (`verified`, `unavailable`, `observed_absence`, or `invalid`).

Missing required structural data, malformed JSON, marker/count/compaction
mismatches, non-clean exits, contamination, non-loopback namespace, tool
grants, peak tampering, fixed-flag violations, child-inheritance failures, and
cross-run accounting mismatches are rejected rather than treated as a pass.

## Existing evidence result

`results/static_review.json` is the sanitized review of the existing four
reports. All four arms are valid, complete, clean, 100/100 turns, with
identical same-turn markers/accounting, verified child inheritance and fixed
flags, and recomputed peaks matching reported peaks.

| Arm median | Default | Selected | Ratio | Change vs target |
| --- | ---: | ---: | ---: | --- |
| Peak PSS KiB | 888266.5 | 532559.0 | 0.599549 | -40.0451% (target >=25% reduction: met) |
| Elapsed s | 102.9065 | 116.0835 | 1.128048 | +12.8048% (cap <=15%: met) |

Individual pairs:

- `pair1` (`default -> selected`): peak PSS ratio `0.583611` (`-41.6389%`,
  memory target met); elapsed ratio `1.160609` (`+16.0609%`, latency cap
  missed); outcome `meets_memory_target_misses_latency_cap`.
- `pair2` (`selected -> default`): peak PSS ratio `0.615850` (`-38.4150%`,
  memory target met); elapsed ratio `1.095839` (`+9.5839%`, latency cap met);
  outcome `meets_both_targets`.

Frozen median evaluation passes (`status: pass`, `passed: true`,
`exploratory: true`, `confirmed: false`) while the report explicitly sets
`all_individual_pairs_meet_targets: false` and records
`individual_target_failures: ["pair1:latency_cap_not_met"]`. This preserves
the predeclared median rule without hiding the pair1 latency exception.

## Files

- `src/lib.rs`: independent validation, recomputation, medians, pair outcomes,
  evidence classification, and decision.
- `src/main.rs`: offline CLI and sanitized output writer.
- `tests/static_review_tests.rs`: actual-evidence test, input-order/duplicate
  tests, marker/turn/accounting/compaction/contamination mutations, peak and
  target-failure tests, child-inheritance/fixed-flag absence tests,
  unavailable-vs-observed tests, malformed/sensitive input tests, and
  sanitization checks.
- `results/static_review.json`: sanitized review of the existing alternate
  evidence.
