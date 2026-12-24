# J12 timeline validation and paired comparison

Offline Rust CLI under `j12/timeline/` only. It independently validates
650-turn sustained reports in the shape of
`../sustained/results/sustained_default.json` and compares each additional
report against the first (`BASE.json`) as a descriptive paired difference.
It does not run Node/Copilot, use the network, modify reports, or read any
running-job or partial file. The only dependency is the cached `serde_json`
crate pinned by `Cargo.lock`; this directory is its own Cargo workspace.

No policy win is claimed by this tool. Output always carries
`wins_claimed: false`, `winner: null` and a descriptive-only note. The
decision fields are only about evidence validity/completeness, not about
which arm is better.

## Build, test, run

From `j12/timeline/`:

```sh
cargo build --offline --release
cargo fmt --check
cargo clippy --offline --locked --all-targets -- -D warnings
cargo test --offline --release
cargo run --offline --release -- ../sustained/results/sustained_default.json
cargo run --offline --release -- \
  ../sustained/results/sustained_default.json \
  ../sustained/results/sustained_optimize_for_size.json > controls.json
```

The CLI accepts `BASE.json [MORE.json ...]`: the first file is the baseline;
every following file is independently validated and compared with the first.
All inputs must be complete 650-turn sustained JSONs in the reference shape.
The current completed controls are `../sustained/results/sustained_default.json`
(base) and `../sustained/results/sustained_optimize_for_size.json`
(comparison); `controls.json` is the sanitized output of the two-report
command above. Tests use only the completed default and synthetic mutations;
other final reports are left for the caller.

## Controls document

`controls.json` is the checked paired-control output for the two completed
650-turn reports: `sustained_default.json` as baseline and
`sustained_optimize_for_size.json` as comparison. Both reports validate as
complete/valid, the matched checks pass, and paired deltas are emitted with
`wins_claimed: false` and `winner: null`. Regenerating it with the command
above must produce a byte-identical file to the existing `controls.json`
(for example, write to a temporary path and compare with `cmp -s`). No
partial or running-job report is read to produce or verify it.

Output is sanitized JSON on stdout. Input paths are never echoed: labels are
sanitized basenames (duplicates get `#2`, `#3`, ...), and all output strings
are passed through a recursive sanitizer that redacts host paths
(`/tmp/`, `/home/`, `/applications/`, `/root/`, `/var/`, `/etc/`, `/usr/`,
`/opt/`, `/proc/`, `/dev/`), bearer tokens, and sensitive `KEY=value`
assignments (including `HOME=`, `TOKEN=`, `KEY=`, `SECRET=`, `PASSWORD=`).
No raw model traffic, heap contents, environment values or credentials are
emitted.

Exit status:

- `0`: every report is independently complete/valid and every comparison is
  matched with complete paired deltas;
- `1`: evidence is invalid, mismatched or incomplete (the JSON document is
  still emitted with the findings);
- `2`: usage, file-read or JSON-parse error (for read/parse errors a sanitized
  invalid document is still emitted).

## What is validated independently

Every report is checked without trusting reported derived values. Findings
are split into `missing_checks` (a requested check/field is absent, making the
report `incomplete`) and `mismatches` (a present value disagrees with the
independent calculation or expected invariant, making it `invalid`).

- **Original loader/engine source identity** (`source_identity`):
  `host`, `entry`, `engine_runtime_version`, `copilot_version`,
  `pins.engine`, `pins.package`, `pins.pty_engine24`, and `integrity_after`
  must match the frozen original source pins: embedded Node `v24.22.1`,
  Copilot `1.0.63`, original `npm-loader.js` entry, engine SHA-256
  `39fc8a2d...`, loader/index/app hashes, package tree hash
  `067ea5ed...` and 316 files, read-only helper hash `c9b70483...`, and
  before/after package and engine integrity.
- **Workload shape** (`workload`, `rows_and_turns`): 650 requested/completed
  turns, 1,000 lines per reply, 1,000,000 prompt-token and 32,000
  output-token settings, pinned model/provider/host, exact `row_fields`,
  650 rows of 22 typed fields, contiguous turns, valid monotonically
  increasing UTC sample timestamps and elapsed timestamps, elapsed/timestamp
  agreement, row PSS = anonymous + file PSS, RSS >= PSS, positive memory and
  process counts, and positive bounded turn latencies.
- **Marker truth and counts** (`markers`): each row's request marker
  (`CTXMARK_####`), response marker, visible end marker (`ENDREPLY####`),
  request-marker-in-body flag and visible-ok flag are verified from the rows.
  Observed/missing/checked counts, `counts_distinct` marker fields,
  `request_response_evidence` marker fields and all marker booleans are
  recomputed and compared.
- **Every timeline delivery** (`timeline_delivery`): every entry in
  `provider_request_timeline` is parsed and checked for sequential request
  index, `messages` kind, `/v1/messages` path, expected request/response
  markers, nonnegative positive byte counts, generation and delivery flags
  (`response_generated == true`, `response_delivered == true`), `error ==
  null`, valid UTC timestamps, response completion after request, and
  duration/timestamp agreement. Undelivered requests are listed by request
  index. For each turn, the last timeline request for that turn is its
  completion request and any earlier request for the same turn is an extra
  request; every turn 0..649 must have a completion, and each completion's
  markers, bytes and timestamps are matched against the corresponding row.
  `new_requests`, `extra_requests_this_turn`, `server_response_count` and
  cumulative counts are also cross-checked.
- **Extra compaction versus truncations** (`compaction_and_truncations`):
  the shape has 650 completion requests plus exactly **1 extra compaction
  request** (request index 63 at turn 62), not 513 requests. Separately,
  session events contain 1 `session.compaction_start` + 1
  `session.compaction_complete` = 2 compaction events and **513
  `session.truncation` events**, totaling 515 session events. Event counts,
  derived totals, event types, log-count consistency, extra-request
  group/accounting records, and request-byte drop events are independently
  recomputed from rows and timeline. The drop events must match rows exactly
  (6 drops, first/max drop 3,257,145 bytes from turn 62 to 63); the single
  extra request must associate with the compaction drop and leave zero
  unaccounted extras. `compaction.legacy_lumped_event_count` is an optional
  legacy duplicate of `all_event_count`: when present it must agree with the
  recomputed all-event total (515), and when absent it is not a missing check;
  `all_event_count` itself remains required, and a report that provides only
  the legacy duplicate without `all_event_count` is incomplete.
- **Distinct request/response accounting** (`counts_and_accounting`):
  completion requests, extra provider requests, auxiliary `count_tokens` and
  other requests, generated/delivered responses, matched completion
  responses, provider requests without completed output, provider request
  paths/fields, and `request_response_evidence` are recomputed and compared.
- **Exit and run integrity** (`exit_and_integrity`): completion flags,
  `failure`/`failure_detail`/pending request null, `completion_checks`,
  clean `/exit` with EOF, status 0 and no signal, workspace disposable/session
  trust unchanged and cleaned, fixture issue count/list empty, no credential
  environment flags, loopback-only network with no default route/external
  access, and no tool grants.
- **Recomputed sampled peak PSS/RSS** (`memory_samples`): baseline memory and
  process breakdown are internally checked; peak sampled PSS, anonymous PSS,
  file PSS, RSS and final-turn PSS are recomputed from `rows` and compared
  with reported `peak_pss_kib`, `peak_rss_kib` and `last_turn_pss_kib`; all 65
  checkpoints are checked against their turn's row and against timeline
  prefix counts. Reported peaks are never trusted for decisions or deltas.
- **Per-100-turn segments** (`per_100_turn_segments`): seven segments
  `0-99`, `100-199`, ..., `500-599`, `600-649` (last has 50 turns). Segment
  wall time is the boundary difference in row `elapsed_s` (first segment from
  0 to turn 99's elapsed timestamp); turn latency uses row
  `turn_elapsed_s`. `p50` and `p95` use linear interpolation on the sorted
  sample (R type 7), recorded in the output as
  `linear_interpolation_r7`. Sum of per-turn latencies and segment peak PSS
  are also emitted.
- **PSS sampled integral** (`pss_sampled_integral`): trapezoidal integral of
  row `pss_kib` over row `elapsed_s` timestamps, using the interval from the
  first completed sample (turn 0) to the last completed sample (turn 649).
  Since integration uses timestamp differences, it is exactly the integral
  with the first sample as time zero. Output reports `kib_seconds` units
  (`pss_sampled_integral_kib_s`), `duration_s`, interval count, first/last
  elapsed timestamps and mean PSS over that interval.
- **Memory growth after turn 200** (`memory_growth_after_turn_200`): final
  turn PSS minus the sampled PSS at 0-based row `turn == 200` (anchor row is
  the sample at `turns_completed == 201`), plus percent growth, anonymous PSS
  and RSS growth, peak PSS after turn 200 and its growth over the anchor, and
  elapsed time after the anchor. The definition is included in the output.

## Comparison behavior

Each `MORE.json` produces a `comparisons[]` entry against the first input:

- `matched` checks that both reports describe the same workload/config and
  that the same 650 turns have identical request/response/visible markers and
  identical request/response byte counts. Timeline entries (request index,
  turn, markers, paths and byte counts) must match entry-for-entry; compaction
  event counts (including 513 truncations), request-byte drops and extra
  request indices must also match. Differences are listed by turn/index in
  `matched.mismatches` and detail arrays.
- `paired_deltas` contains descriptive baseline/comparison/delta/percent
  objects for reported elapsed time, recomputed peak PSS/anonymous/file PSS
  and RSS, last-turn PSS, sampled PSS integral and mean, post-200-turn growth
  metrics, and each per-100-turn segment's wall time, summed latency, p50/p95
  latency and peak PSS. Missing metrics are listed under `paired_deltas.missing`
  and make the comparison incomplete.
- `wins_claimed` is always `false` and `winner` is always `null`.

Status semantics:

- Report `status: "valid"` only when every check ran and passed;
  `"incomplete"` when any requested check/field is missing; `"invalid"` when
  any mismatch exists (an invalid report can also have missing checks, shown
  by `complete: false`).
- Top-level `status` is `"invalid"` if any report or comparison has a
  mismatch, else `"incomplete"` if any report or comparison has missing
  checks, else `"valid"`. `complete` and `valid` booleans are explicit so a
  partial/missing-check report can never look silently passed.

## Reference checks on the completed default

Running on `../sustained/results/sustained_default.json` yields `status:
"valid"`, `complete: true`, and recomputes: 650 visible markers; 651 timeline
entries all generated/delivered (650 completion requests + 1 extra compaction
request at index 63/turn 62); 2 compaction session events and 513 truncation
events (515 total); 6 request-byte drops; clean `/exit` status 0; sampled peak
PSS 2,781,648 KiB and peak RSS 2,888,056 KiB; sampled PSS integral
1,993,755,583.043 KiB·s over 1,074.120 s; post-turn-200 PSS growth
1,575,406 KiB (1,175.05 to 2,713.53 MiB); and seven 100-turn segments with
latency percentiles as specified above. These are descriptive validation
numbers, not a policy claim.

## Tests and files

`cargo test --offline --release` runs 17 tests against the completed default
and synthetic mutations only (in memory and temporary files under the crate's
own target directory). Tests cover the optional legacy duplicate counter,
source-identity mutations, marker/count mutations, timeline delivery failures,
compaction-versus-truncation mutations, exit/workspace/fixture changes,
recomputed peak/RSS mismatches, missing requested checks reporting
`incomplete`, paired mismatches and segment deltas, percentile/integral math,
sanitization, CLI JSON/exit codes, and non-object JSON handling. No test or
tool run reads a running/partial result; `controls.json` is the only paired
document produced from both completed sustained reports.

| Path | Purpose |
| --- | --- |
| `Cargo.toml`, `Cargo.lock` | Offline crate with cached `serde_json` dependency |
| `src/lib.rs` | Validation groups, independent recomputation, paired comparison, sanitizer and document builder |
| `src/main.rs` | CLI argument handling, file reading, stdout JSON and exit codes |
| `tests/timeline_tests.rs` | Default-report, legacy-counter and synthetic-mutation tests plus CLI tests |
| `controls.json` | Byte-stable paired control output for the completed default and optimize_for_size reports |
| `README.md` | This documentation |

## Limits

- Validation is limited to the report contents and the frozen source-identity
  pins; it does not re-read the original loader/engine files or raw session
  logs on disk.
- It verifies the expected 650-turn shape (1 extra compaction request and 513
  truncation events) rather than choosing a policy or comparing unlike
  workloads.
- Paired deltas are descriptive single-pair differences; no statistical
  significance, causal attribution, winner, memory-saving claim or
  production/live-release claim is made.
- Tests use only the completed default report and synthetic mutations;
  `controls.json` is generated from the two completed sustained reports
  (default and `optimize_for_size`) for the paired control document. Other
  final reports are left for the caller to run.
