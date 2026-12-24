# J13 capture — in-memory provider observer and four-arm runs

Scope: spec steps 2 and 3 only, under `j13/capture/`. No sibling files were
edited and no commits were made. Pinned J12 confirmation is reused read-only
by import (`../../j12/confirmation/run_confirmation.py`, including its
same-snapshot `SnapshotMemoryMonitor`, `load_sustained`, preflight helpers and
verification utilities); the pinned `sustained.py`, `pty_engine24.py`,
existing strict `../j12/timeline` Rust CLI/source and J12 confirmation results
are unchanged. All 28 pinned files verified before/after (`results/pins_before.json`).

Important: all four full runs are **diagnostic instrumented** and are
disqualified by the spec from performance comparisons. Elapsed/peak values
below are correctness context only, not policy or performance evidence.

## Predeclared plan and smoke

`plan.json` was frozen before smoke and arms
(`sha256 616e3ce5ccf8d54f8cad46b8c45cf1502d44613d21397056b9ea060cf517e289`);
`results/plan_freeze.json` records the plan and pins-manifest hashes. Fixed arm
order: `A1` (default), `B1` (fixed), `B2` (fixed), `A2` (default). All four
were predeclared, run sequentially, with no rerolls or exclusions and
incomplete-arm preservation configured. Fixed flags:
`--heap-growing-percent=50 --max-semi-space-size=8`.

Each arm: 650 turns × 1,000 lines, 1,000,000 prompt tokens / 32,000 output
tokens, 4,500 s cap, 10-turn checkpoints, separate `unshare -Urn`
loopback-only namespace, disposable home/work, session-only folder
confirmation, no credentials/tool grants/external inference, 1M-token
synthetic Anthropic loopback fixture, no forced full GC.

Smoke verification ran before full trials (`results/smoke/`): 70-turn default
arm `S1` completed `70/70` markers, observed `71` requests (70 completions +
extra compaction call at request index `62` / turn `62`), `71/71` observer
`ok`, missing codes `[]`, ambiguous code `markers_outside_direct_roles`, all
completion/observer/memory-hook/child-inheritance checks passed, and report/
context hashes matched `results/smoke/smoke_summary.json`.

## In-memory provider observer

`observer.py` subclasses the unchanged `SustainedModel` in memory and replaces
only the model-server context factory in process:

- It reads the request body once in memory, parses JSON, and hands the same
  bytes via `BytesIO` to the unchanged `do_POST` implementation. The unchanged
  history record, response streaming/body bytes, response markers, usage
  calculations (`input_tokens = max(1, len(body) // 4)`, `output_tokens =
  max(2, len(reply) // 4)`) and byte accounting are preserved.
- It excludes the top-level `system` field entirely, then scans only parsed
  JSON message content strings for exact fixture markers `CTXMARK_####`
  (`prompt_ids`) and `ENDREPLY####` (`reply_ids`), preserving order and
  repeats. Message roles map to `user`, `assistant` or `other`.
- Role-aware distinction adds `direct_prompt_ids`, `direct_reply_ids`,
  `quoted_prompt_ids`, `quoted_reply_ids`, `role_marker_conflict`,
  `content_types`, `content_chars`; request extras include `kind`,
  `message_count`, `content_type_counts`, marker/conflict/quoted counts,
  `system_present`, `excluded_system_marker_count`, `raw_only_marker_count`,
  `missing` and `ambiguous` evidence codes. Extra fields are numeric/type/
  role/evidence only.
- No request bodies, headers, message text, user text, credentials or private
  paths are ever written; context strings are fixed short roles/types/codes.

Per-arm sidecar `results/<arm>/context.json` uses the Rust-analyst schema:
`{"schema":1,"arm":"A1","requests":[{"index":0,"turn":0,"request_bytes":int,
"input_tokens":int,"messages":[{"role":"user"|"assistant"|"other",
"prompt_ids":[int,...],"reply_ids":[int,...]}],"ok":bool}]}` with zero-based
request index, `turn` equal to sustained `last_turn`, ordered arrays with
repeats, and extra fields allowed. The extra compaction call is a distinct
request entry (zero-based index 62, turn 62, 3,418,569 request bytes; the
turn-62 completion follows at index 63 with 3,423,717 bytes). `ok` is false
only if parse/message/turn evidence is missing; ambiguous quoted-role evidence
is recorded separately and does not fabricate direct-role certainty.

Verification that observation leaves response bytes/usage unchanged: unit
test `test_observer_preserves_response_bytes_usage_and_history` sends identical
requests to original `SustainedModel` and observing servers and asserts exact
HTTP status/header/body bytes and all history/response/usage fields equal;
smoke and full arms also recompute every response byte from the unchanged
synthetic reply formula and match report/timeline request bytes, turns and
`input_tokens`. All observer checks passed.

## Four full diagnostic arms (A1 → B1 → B2 → A2)

All four completed in sequential non-overlapping UTC windows, each with clean
`/exit`, 650/650 markers, 651 provider requests/responses (one extra compaction
request at turn 62), 1 compaction start + 1 complete, 513 separate truncation
events, zero fixture issues, clean workspace/loopback-only/no grants/
credentials, unchanged package/engine/pins, same-snapshot memory hook
`all_ok` (max breakdown ages 0.068–0.076 s) and child flag inheritance.

| Arm | Policy | Order | Observer ok | Missing codes | Ambiguous requests | Content types (text) | Elapsed s* | Peak PSS KiB* |
| --- | --- | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| A1 | default | 1 | 651/651 | `[]` | 587 | 214,818 | 986.142 | 2,834,369 |
| B1 | fixed | 2 | 651/651 | `[]` | 587 | 214,819 | 1,029.761 | 1,746,586 |
| B2 | fixed | 3 | 651/651 | `[]` | 587 | 214,819 | 1,129.726 | 1,662,413 |
| A2 | default | 4 | 651/651 | `[]` | 587 | 214,819 | 946.121 | 3,012,923 |

\*Diagnostic instrumentation disqualifies these runs from performance
comparisons; values are listed only to identify the captured runs.

All arms share ambiguous code `markers_outside_direct_roles`: after
compaction/truncation, a user summary message quotes an earlier reply marker
(and multiple prompt markers), recorded via `quoted_reply_ids`/
`role_marker_conflict` and counted without pretending all markers are direct
role evidence. A1 differs in text content type count by one from the other
arms, consistent with its differing truncation-turn timing below.

## Strict J12 audit outcomes (default report first, gates unchanged)

Existing `../../j12/timeline/target/release/ozma-j12-timeline` was run
unchanged through unique audit links, default report first:

1. **Pair 1: A1 (default) then B1 (fixed)** — `results/audits/pair1_A1_B1.json`,
   exit `1`, top status `invalid`, `complete: true`, `valid: false`,
   `wins_claimed: false`, `winner: null`. Both reports individually validate
   (`status: valid`, `checks_ok: true`, no mismatches/missing checks), but the
   strict matched gate reports: turn 601 request bytes `3,882,731` (A1) vs
   `3,937,876` (B1), timeline entry 602 differs, and compaction drop events
   differ. Details: marker mismatch turns `[]`, response-byte mismatch turns
   `[]`, request-byte mismatch turns `[601]`, timeline mismatch entries
   `[602]`, compaction/truncation counts equal at 1 start + 1 complete + 513
   truncations. This mirrors the one-turn truncation timing divergence
   preserved in J12 confirmation; no reroll/edit/gate change was made.
2. **Pair 2: A2 (default) then B2 (fixed)** — `results/audits/pair2_A2_B2.json`,
   exit `0`, top status `valid`, `complete: true`, `valid: true`,
   `wins_claimed: false`, `winner: null`. Both reports individually validate;
   matched gate passes with zero mismatches, same-turn markers/bytes equal on
   all 650 turns, timeline entries equal, compaction/truncations equal.

Within-policy and cross-policy variation is available for the Rust analyst;
these diagnostic results do not establish policy causation and are not
eligible for performance comparison. No retrospective gate changes.

## Concrete blockers / limits

- No execution blocker: all four predeclared arms completed and both strict
  pair audits were preserved.
- Diagnostic instrumentation disqualifies all four runs for performance
  comparisons; policy attribution cannot be inferred from their memory/timing.
- Exact fixture markers can occur inside quoted summary text; role-based
  direct/quoted fields and `role_marker_conflict` distinguish what is
  observable, but cannot prove full text identity, semantic recall or
  application internal state. Top-level system content is intentionally
  excluded from message evidence.
- Pair 1 strict audit is invalid due the observed one-turn truncation timing
  divergence; preserved without reroll or gate changes. Pair 2 is valid.
- Shared `j13/README.md` was concurrently updated by another J13 worker during
  setup and was therefore excluded from this directory's pin manifest; this
  runner did not edit it and all 28 other pins stayed unchanged.
- Synthetic loopback fixture only; no real inference/accounts/tools; one
  pinned Linux x86-64 package/Node build; no native ownership or live-release
  claim.

## Files

| Path | Purpose |
| --- | --- |
| `plan.json` | Frozen steps 2/3 plan (order, smoke, observer schema, audit order) |
| `observer.py` | In-memory JSON message observer, no body persistence |
| `capture_runner.py` | Freeze/preflight/smoke/arm/run/audit runner reusing J12 confirmation read-only |
| `test_capture.py` | Observer unit tests (markers, quotes, system exclusion, unchanged response/usage/bytes), plan/pins/smoke, four-arm correctness/observer/order, strict audits and sanitization |
| `results/A1/{context.json,report.json}`, `results/B1/...`, `results/B2/...`, `results/A2/...` | Per-arm byte sidecar context and sustained-shaped report |
| `results/smoke/` | Pre-full 70-turn smoke context/report/summary |
| `results/hooks/<arm>.json` | Same-snapshot memory-hook evidence |
| `results/audits/pair1_A1_B1.json`, `pair2_A2_B2.json`, `audit_summary.json` | Strict J12 audit outputs (default first) and preserved failures |
| `results/preflight.json`, `results/plan_freeze.json`, `results/run_summary.json`, `results/run.log`, `results/smoke_run.log` | Preflight, frozen plan, run order/statuses and sanitized logs |

All result JSON/logs and this README are sanitized; tests enforce no host
paths, bearer text, home-environment assignments, raw body/header/fixture
text in sidecars, and no forced-GC options.

## Reproduce and tests

From the repository root:

```sh
cd scripts/intent_pilot/js_runner/j13/capture
python3 -B capture_runner.py --mode freeze
python3 -B capture_runner.py --mode preflight
python3 -B capture_runner.py --mode smoke       # required before full
python3 -B capture_runner.py --mode run         # A1 B1 B2 A2 sequential; then audits
python3 -B capture_runner.py --mode audit       # standalone strict pair audits
python3 -B capture_runner.py --mode verify-pins
python3 -B test_capture.py
```

`test_capture.py` covers marker ordering/roles/repeats, quoted-history flags,
system exclusion, malformed/missing-turn evidence, unchanged response bytes/
usage/history versus original model server, frozen plan/pins/preflight, smoke
before full, all four arms' order/correctness/sidecar schema/no-body
persistence/same-snapshot hooks/child flags, strict pair audit recomputation
with default first, audit failure preservation, sanitization and no forced GC.
