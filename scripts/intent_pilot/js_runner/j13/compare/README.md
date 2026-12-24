# J13 context comparison

Offline Rust CLI under `j13/compare/` only, implementing the context
comparison step of `internal/specs/ozma-js-context-j13.md` step 4. It
independently validates the four captured arms (`A1`, `B1`, `B2`, `A2`) and
compares **all six unordered pairs**, including the two within-policy pairs
`A1-A2` and `B1-B2`.

No causal claim is made. Within-policy variation can demonstrate
non-repeatability; absence of variation cannot prove policy causation. No
retrospective gate change is made, and no policy win is claimed. Output always
carries `no_causal_claims: true`, `causal_claims: false`, `wins_claimed:
false`, `winner: null`, and a per-pair `causal_claim: false`.

## Build, test, run

From `j13/compare/`:

```sh
cargo build --offline --release
cargo fmt --check
cargo clippy --offline --locked --all-targets -- -D warnings
cargo test --offline --release
cargo run --offline --release -- ../capture/results
```

The only crate dependency is cached `serde_json`, pinned by `Cargo.lock`; this
directory is its own Cargo workspace. Tests use synthetic fixtures and the
existing J12 confirmation JSON reports as read-only schema controls. Neither
the tests nor this implementation read `../capture/results` or any active job;
the caller runs the CLI on the capture directory after the arms complete.

Exit status:

- `0`: all four arms have valid, complete, cross-checked evidence. Divergences
  between arms are expected observations and do not make the command fail.
- `1`: missing, malformed, incomplete or inconsistent evidence (a sanitized
  JSON document is still emitted with all six comparison entries).
- `2`: usage or output error.

## Input layout and evidence validation

`RESULTS_DIR` must contain the four named arm directories:

```text
RESULTS_DIR/A1/{report.json,context.json}
RESULTS_DIR/B1/{report.json,context.json}
RESULTS_DIR/B2/{report.json,context.json}
RESULTS_DIR/A2/{report.json,context.json}
```

### `report.json` — J12 confirmation shape

Each report is validated independently before its context is cross-checked:

- Complete, clean 650-turn run: `completed: true`, `turns_requested == 650`,
  `turns_completed == 650`, `timed_out: false`, `partial_preserved: false`,
  null failure/pending fields, clean `/exit` status 0 without signal, and
  `completion_checks: {ok: true, errors: []}`.
- J13 reports use the directory label in both `arm` and `j13_arm`, with
  `j13_policy` equal to `default` for A or `fixed` for B and `j13_arm_order`
  exactly A1/B1/B2/A2. These map to the same options as J12 below.
- J12 fixture arm and Node options match the confirmation policy mapping and
  the directory policy: `A*` directories (`A1`, `A2`) require
  `arm: "default"` with `node_options: []`; `B*` directories (`B1`, `B2`)
  require `arm: "hgp50_mss8"` with
  `node_options: ["--heap-growing-percent=50", "--max-semi-space-size=8"]`.
  Reports whose arm/options disagree with their own arm or the directory
  policy are rejected as mislabeled.
- Exact 22-field `row_fields` schema from J12 confirmation, 650 rows with
  contiguous turns 0..649, valid request/response/visible markers
  (`CTXMARK_####`, `ENDREPLY####`), `request_marker_in_body` and `visible_ok`,
  positive request/response bytes, and numeric memory fields.
- `provider_request_timeline` with exactly **651** entries: 650 completion
  requests (one per turn 0..649) plus **one extra compaction request** at the
  duplicate turn (request 63 / zero-based index 62 / turn 62 in the current
  controls). Request indices are sequential 1..651, all entries are delivered
  generated `messages` requests to `/v1/messages` with matching markers and
  null errors, and the extra request is cross-checked against
  `extra_provider_request_count`, `compaction_extra_request_count`,
  `unaccounted_extra_provider_request_count`, `compaction`, and
  `extra_provider_request_turns`.
- Row completion request bytes, response bytes, new/extra request counts and
  cumulative server response counts are cross-checked against the timeline.
- The existing
  `../../j12/confirmation/results/confirmation_default.json` and
  `confirmation_hgp50_mss8.json` reports are used as read-only schema
  controls in the tests; both must produce zero report schema errors.

Missing fields, wrong types, incomplete runs, wrong timeline lengths, wrong
turn coverage, or row/timeline inconsistencies reject the arm.

### `context.json` — observed request contexts

Schema (extra fields at any object level are allowed and ignored/never
echoed):

```json
{
  "schema": 1,
  "arm": "A1",
  "requests": [
    {
      "index": 0,
      "turn": 0,
      "request_bytes": 56513,
      "input_tokens": 14128,
      "messages": [
        {"role": "user", "prompt_ids": [0], "reply_ids": []},
        {"role": "assistant", "prompt_ids": [], "reply_ids": [0]}
      ],
      "ok": true
    }
  ]
}
```

Cross-checks against `report.json`:

- `schema == 1`; `arm` equals the directory name; `requests` is present.
- `requests` length equals the report timeline length (`651`: complete 650
  turns plus one compaction request). Context request `index` is zero-based
  and sequential `0..650`; `turn` equals the report timeline `last_turn` at
  that position; `request_bytes` equals the report timeline `request_bytes`.
- Fixture token formula:
  `input_tokens == max(1, request_bytes // 4)` for every request.
- Every request has `ok == true`; `ok: false` is treated as missing or
  ambiguous observation evidence and rejects the arm (diagnostic error, never
  valid equality).
- `messages` is an ordered, **nonempty** array (empty `messages: []` is
  rejected on every request) of objects with `role` in
  `user | assistant | other`, and ordered `prompt_ids` / `reply_ids` arrays of
  numeric turn IDs `0..649`. Repeats are preserved and allowed.
- Marker IDs must not be in the future: every ID in `prompt_ids` or
  `reply_ids` must be `<=` that request's `turn` (`> turn` is rejected).
- An entirely markerless timeline (no `prompt_ids` or `reply_ids` anywhere
  across all 651 requests) is rejected, including when all four arms carry
  identical blank observations; such evidence never produces valid equality.
- For ordinary completion requests whose report timeline records
  `CTXMARK_####` for the current turn, the current prompt ID (`turn`) must be
  present in `prompt_ids`. The single extra compaction request (identified by
  its position in the report timeline) is handled separately: it may omit the
  current prompt ID, but still must have nonempty messages, valid roles/IDs
  `<= turn`, and is never collapsed into ordinary-call equality.
- The extra compaction request is present as its own ordered entry (turn 62
  repeated at index 62 and 63 in the current controls). Ambiguous repeated-ID
  differences remain explicit diagnostic fields in comparisons; missing,
  empty, markerless or ambiguous evidence rejects an arm rather than yielding
  a valid equality.
- Extra fields are allowed; no raw bodies, headers, user text, credentials or
  paths are needed or emitted.

If any arm has missing or malformed evidence, the top-level `status` is
`"invalid"`, `evidence_valid` is `false`, `evidence_errors` lists the arm
errors, and comparisons involving that arm have `status: "invalid"` and
`evidence_valid: false`. All six pair entries remain present.

## Pairwise comparison output

There are always six entries in `comparisons`, in this order:

```text
A1-B1, A1-B2, A1-A2, B1-B2, B1-A2, B2-A2
```

`policy_relation` is `within_policy` for `A1-A2` and `B1-B2` (same policy
prefix), and `across_policy` for the other four. Within each pair, `left` is
the first listed arm and `right` is the second. Request streams are aligned
by zero-based request index; each pair reports:

- **First divergences**: `first_divergence` (earliest request where turn,
  request bytes, input tokens or ordered messages differ; includes reason
  list and first request's message diff), `first_length_divergence`
  (request bytes/input tokens), and `first_marker_divergence` (messages).
- **Divergence ranges**: contiguous inclusive `[start_index, end_index]`
  ranges where requests differ, with turn bounds, request count, reason
  counts, request-byte delta minimum/maximum/max-absolute, message/role/id/
  order difference counts, and whether the next request reconverges.
- **Request lengths**: equal/differing request counts, delta min/max and
  max-absolute (right minus left), input-token difference counts, and first/
  last differing request index/turn.
- **Messages — order primary, absence vs ambiguous**:
  - The ordered message sequence `(role, prompt_ids, reply_ids)` is compared
    first, preserving every ordered ID array and repeat. `order_only` /
    `message_order_only` / `marker_order_only` distinguish reordering from
    changes in membership or roles.
  - `messages.aggregate.only_in_left` and `only_in_right` list marker kind/id
    pairs (`prompt` or `reply`) with **zero count on the opposite side**:
    unambiguous absence. Each entry includes observed count sets, first
    request index/turn and number of differing requests.
  - `count_differences` lists IDs present on both sides with different
    counts. When either side repeats an ID in such a difference, or when
    order differs while any ID repeats, the IDs are also listed in
    `ambiguous_repeated` and the request is marked `ambiguous`. This keeps
    repetition ambiguity distinct from absence.
  - `role_difference_requests` / `first_role_difference` summarize role
    changes; `first_order_difference` and `first_request_diff` give the first
    differing message/order token details.
- **Drop timing**: each arm summary lists every consecutive request-byte drop
  (`index`, `from_index`, `turn`, `from_turn`, `from_bytes`, `to_bytes`,
  `drop_bytes`) in the ordered 651-request stream, including the extra
  compaction request. Pair `drop_timing` compares drops by ordinal with
  `kind` in `equal`, `timing_shift` (same `drop_bytes` at a different
  request index/turn), `same_timing_changed_baseline_bytes`, `size_change`,
  `only_in_left` or `only_in_right`. It reports first difference, all
  ordinal comparisons, `timing_shifted_drops` (with
  `right_minus_left_index` and `right_minus_left_turn`), size/baseline
  differences, and left/right drop turn/index/byte sequences.
- **Reconvergence**: `first_full_reconvergence`,
  `first_message_reconvergence` and `first_length_reconvergence` (first later
  index where full request state / messages / request bytes equal again),
  last divergence, final request/message/bytes equality, and per-range next
  request reconvergence. If a pair is identical, `identical: true` and first
  divergence fields are null.
- **No causal claims**: each comparison and the top-level document explicitly
  mark causal claims false. Divergence, drop timing and reconvergence are
  descriptive only; variation within a policy can show non-repeatability,
  while agreement cannot establish policy causation.

Output is recursively sanitized: host path prefixes are replaced with
`<path>`, bearer tokens and sensitive `KEY=value` assignments with
`<redacted>`, and no input path, request body, headers, user text, extra field
or credential is emitted. Arm names are fixed `A1`, `B1`, `B2`, `A2`; only
numeric IDs, roles, order, counts, sizes, token counts and summary deltas are
reported.

## Unchanged strict J12 audits

Per spec step 4, the existing strict J12 timeline CLI remains unchanged and
is run separately on the matched report pairs (this tool does not alter or
replace those gates). For example, from `j13/compare/` once capture results
exist:

```sh
python3 - <<'PY'
import itertools, subprocess
arms = ["A1", "B1", "B2", "A2"]
for a, b in itertools.combinations(arms, 2):
    out = subprocess.check_output([
        "../../j12/timeline/target/release/ozma-j12-timeline",
        f"../capture/results/{a}/report.json",
        f"../capture/results/{b}/report.json",
    ])
    print(a, b, len(out))
PY
```

The exact J12 audit report files and any preserved failures belong to the
capture/audit job; this comparison directory only states the requirement and
reads report JSON as schema evidence.

## Tests and files

`cargo test --offline --release` runs 14 tests using synthetic fixtures and
read-only existing J12 confirmation schema controls only:

- J12 confirmation reports accepted with zero schema errors (including both
  `default`/`[]` and `hgp50_mss8`/fixed-options policy mapping).
- Standard synthetic four-arm fixture emits all six pairs, within/across
  policy labels, no wins and no causal claims.
- Identical within-policy pair (`A1-A2`) reports identical streams.
- Divergent pair reports first divergence, ranges, absent vs repeated-id
  ambiguous markers, role/order differences, shifted drop timing, and
  reconvergence.
- Message-only divergence reports range and reconvergence without length
  divergence.
- Mislabeled report arms / wrong `node_options` are rejected for both A and B
  directories.
- Identical blank observations for all four arms — empty message arrays or
  entirely markerless timelines — are rejected and never reported as valid
  equality.
- Extra compaction calls are handled separately from ordinary calls (which
  require the current prompt ID), divergence diagnostics are preserved, and
  future IDs `> turn` are rejected.
- Missing files, malformed JSON, missing arms, incomplete/mismatched reports,
  schema/arm/order/timeline/bytes/token/ok/role/empty-messages/id-range/future-
  id/current-prompt context errors are rejected without panicking.
- Extra fields are allowed, ignored and sanitized; sanitizer removes paths,
  bearer tokens and sensitive environment assignments.
- CLI emits deterministic sanitized JSON with documented exit codes.

| Path | Purpose |
| --- | --- |
| `Cargo.toml`, `Cargo.lock` | Offline crate with cached `serde_json` dependency |
| `src/lib.rs` | Report/context validators, six-pair comparison, summaries and sanitizer |
| `src/main.rs` | CLI argument handling, JSON stdout and exit status |
| `tests/compare_tests.rs` | Synthetic fixtures, schema controls, validation and CLI tests |
| `README.md` | This documentation |

## Limits

- The CLI cross-checks report schema/timeline and observed context records; it
  does not re-run Node/Copilot, run the J12 strict audit gate itself, inspect
  live processes, or read active capture files during tests.
- Valid evidence is not a performance or policy verdict. Divergence,
  drop-timing and reconvergence summaries make no causal claim, and absence
  of within-policy variation cannot prove policy causation.
- Context records only numeric marker IDs, roles, order, counts, sizes and
  fixture token counts; contents and request text are intentionally absent.
- The expected workload is the complete 650-turn sustained shape with one
  extra compaction request (651 requests per arm); incomplete arms are
  preserved as rejected evidence rather than silently dropped.
- Report policy identity is checked against the J12 confirmation arm names
  and options mapping (`default`/`[]` for A, `hgp50_mss8`/fixed options for
  B). Context evidence must contain nonempty messages, at least one marker ID
  overall, no future IDs, and current prompt IDs on ordinary calls; these are
  evidence-validity rules, not retrospective performance gates.
