# J13 step 1 — length-only history reconstruction

Small standalone offline Rust analyzer for the six archived J12 final reports:

- `../../j12/sustained/results/sustained_default.json`
- `../../j12/sustained/results/sustained_optimize_for_size.json`
- `../../j12/long_static/results/long_static_hgp50_mss8.json`
- `../../j12/long_governor/results/long_governor_adaptive.json`
- `../../j12/confirmation/results/confirmation_default.json`
- `../../j12/confirmation/results/confirmation_hgp50_mss8.json`

It executes J13 step 1 only. It reads only those archived files; no running-job
state, new trials, sibling edits, raw bodies, headers or credentials are used
or written. It is its own Cargo `[workspace]` using the cached `serde_json`
dependency pinned by `Cargo.lock`.

## Build, test, run

From this directory:

```sh
cargo build --offline
cargo test --offline
cargo clippy --offline --all-targets -- -D warnings
./target/debug/ozma-j13-history --output results/history.json
```

`--j12-root DIR` changes the root used to locate the six standard relative
paths; default is `../../j12`. `--output <path>` writes sanitized JSON instead
of stdout. Exit `0` means analyzed, `1` rejected (malformed/mismatched archive
data), `2` usage or I/O failure. Input paths are not echoed; only sanitized
basenames appear.

## Reconstructed drop sequence

Every report is validated as 650 complete zero-based turns with the standard
22-field row layout, exact `CTXMARK_####` / `ENDREPLY####` visible/prompt
markers, request/response accounting, and compaction drops recomputed from
`rows[][request_bytes]`. The analyzer recomputes all 649 adjacent byte-length
deltas, all 649 per-request-floored fixture input-token deltas, drop positions,
adjacent byte slopes and adjacent token differences, and distinct-slope
distributions. All six arms have the same ten distinct byte slopes and the same
six drop sizes in the same order:

| Drop | From -> target turn | From -> to bytes | Drop bytes | Byte slope before / after | Fixture input token difference across drop |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 62 -> 63 (all six) | 3,423,717 -> 166,572 | 3,257,145 | 59,536 / 54,388 | -814,286 |
| 2 | 136 -> 137 (all six) | 4,172,896 -> 3,957,559 | 215,337 | 55,388 / 1,243 | -53,835 |
| 3 | 156 -> 157 (all six) | 3,981,176 -> 3,928,274 | 52,902 | 1,243 / 1,243 | -13,226 |
| 4 | 275 -> 276 (all six) | 3,968,948 -> 3,914,046 | 54,902 | 243 / 243 | -13,726 |
| 5 | 438 -> 439 (all six) | 3,953,412 -> 3,898,510 | 54,902 | 243 / 243 | -13,726 |
| 6 | 601 -> 602 (five arms) | 3,937,876 -> 3,882,974 | 54,902 | 243 / 243 | -13,726 |
| 6 | 600 -> 601 (`confirmation_hgp50_mss8`) | 3,937,633 -> 3,882,731 | 54,902 | 243 / 243 | -13,726 |

The first drop is compaction-associated (extra provider request at turn 62);
the other five are non-compaction drops. Five arms share an identical
per-turn `request_bytes` sequence; `confirmation_hgp50_mss8` differs at exactly
zero-based turn 601 (`3,937,876 -> 3,882,731`, `-55,145` bytes), then
reconverges at turn 602. The observed turn-601 **byte** delta decomposes exactly
as `-(54,902 + 243) = -55,145`: the sixth drop arrives one turn earlier while
the majority sequence carries its normal 243-byte slope into turn 601. All six
arms have identical same-turn markers, response bytes, request/response
accounting counts, and drop size sequences.

## Per-request floored fixture tokens vs byte-delta equivalent

The fixture server computes its reported usage from each request or reply
separately: `input_tokens = floor(request_bytes / 4)` and
`output_tokens = floor(response_bytes / 4)`. Therefore token differences must
floor each request first, then subtract or sum those integers. Byte deltas
divided by 4 are a separate equivalent ratio and can differ by one token or
more after per-request flooring. These are fixture-server reporting values, not
application-internal tokenizer estimates.

- At turn 601: majority `3,937,876 // 4 = 984,469`; discordant
  `3,882,731 // 4 = 970,682`; fixture input-token difference
  `970,682 - 984,469 = -13,787`. The byte delta `-55,145` has a byte/4
  equivalent of `-13,786.25`; that ratio is **not** the actual fixture input
  token difference.
- Summing per-request fixture input tokens over the 650 recorded per-turn rows:
  majority `571,382,980`; `confirmation_hgp50_mss8` `571,369,193`; difference
  `-13,787` (which also equals the sum of per-turn token differences).
- Byte totals over the same recorded per-turn rows differ by `-55,145` bytes
  (`2,285,532,748` vs `2,285,477,603`), whose byte/4 equivalent is `-13,786.25`.

Recorded per-turn row totals cover only the 650 `rows[].request_bytes` entries.
They explicitly exclude the separate extra provider request (the compaction
summary request at turn 62): one extra request totaling `3,418,569` bytes is
reported separately as excluded scope metadata in every arm. Row-scoped request
byte totals and row-scoped fixture input-token totals do not include that extra
request.

Fixture floors under the same per-object flooring rule:

- Request floor `56,513` bytes -> `14,128` fixture input tokens.
- Response floor `50,056` bytes -> `12,514` fixture output tokens; response
  ceiling `52,056` bytes -> `13,014` fixture output tokens.

The JSON includes per-arm fixture floors and response transitions, all 649
adjacent byte deltas and per-request-floored fixture input-token deltas, token
total/telescoping checks, all 15 pairwise run comparisons (differing turns,
first difference, byte and token differences, markers/accounting/drop-sequence
equality), sequence equivalence groups, and divergence reconstruction.

## Previous audit failure labels preserved

The prior strict timeline audit of the confirmation pair remains preserved
verbatim with `status: invalid`, `valid: false`, `wins_claimed: false`,
`winner: null`:

1. `matched.compaction: request-byte drop events differ between reports`
2. `matched.same_turn: turn 601 request_bytes baseline 3882731 != comparison 3937876`
3. `matched.timeline: entry 602 differs between reports`

The analyzer also recomputes that the same-turn label values match the archived
confirmation rows (`3,882,731` vs `3,937,876`; fixture input tokens `970,682`
vs `984,469`, difference `-13,787`) and that entry 602 differs while
reconverging at turn 602.

## Limits and bounds

- These are length-only records: `request_bytes` and `response_bytes` per turn
  cannot identify which prompt, history element, compaction summary, tool
  schema, session state, user/system text or other field was sent.
- No raw request bodies, headers, user text, credentials or private paths are
  present, reconstructed or written. Serialized length differences can include
  JSON framing, escaping, ids, timestamps, retained history or fixture text.
- Fixture input-token figures use `floor(request_bytes / 4)` separately per
  request and are not app-internal tokenizer estimates or real-model token
  counts; byte-delta/4 ratios are kept distinct from actual per-request-floored
  usage differences.
- Row totals exclude any separate extra provider request; those extra requests
  are reported separately as excluded scope metadata and are not folded into
  the 650 recorded per-turn totals.
- Five archived arms are identical in request length and one confirmation arm
  differs at one turn; a single discordant archived run cannot establish policy
  causation or reproducibility, and no reroll/new trial was performed.
- Fixture floor values describe the synthetic 650 x 1,000-line fixture only.
  No policy winner is claimed and no prior gate was changed.

## Files

- `src/lib.rs`: archive validation, recomputation, per-request token flooring,
  drops, slopes, fixture floors, comparisons, divergence decomposition, prior
  failure labels and limits.
- `src/main.rs`: offline CLI and sanitized writer.
- `tests/history_tests.rs`: archived six-arm reconstruction, explicit
  per-request floor-vs-byte-delta tests, row-total extra-request exclusion
  tests, input contract, marker/row/accounting/compaction mutation tests,
  recomputation and response/fixture-floor mutation tests, malformed/sensitive
  input tests and sanitization checks.
- `results/history.json`: sanitized analysis of the six archived J12 reports.
