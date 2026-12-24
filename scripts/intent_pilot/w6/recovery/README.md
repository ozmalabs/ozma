# W6 E2 failure and recovery qualification

Recovery-only implementation and run of the E2 table in
`docs/ozma-web-client-intent-tiering.md`. Files here live entirely under
`ozma/scripts/intent_pilot/w6/recovery/`; no sibling directory was modified,
no commits were made, and the new interactive view being built in a sibling
directory was deliberately not imported or waited on.

## Run

```sh
cd ozma/scripts/intent_pilot/w6/recovery
python3 run_e2.py
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest -v test_e2.py
cargo test --manifest-path rust_policy/Cargo.toml --offline
```

`run_e2.py` writes the sanitized `results/e2-report.json` and exits non-zero
when promotion is blocked. `test_e2.py` checks the harness, sanitizer, Rust
policy model, actual CLI loopback workflow, and report consistency.

## What is actual integration and what is a model/harness

| Evidence kind | Meaning |
|---|---|
| `actual_rust_cli` | The existing built `../../rust/target/debug/intent-pilot` binary in **both** `--mode native` and `--mode package`, run against a real loopback fault-injection server. |
| `actual_w6_browser` | Real Chromium and Firefox loading the **unmodified** W6 site (`../../fixture.py`, `../../index.html`, `../../components/`) through that loopback server. |
| `recovery_harness_browser` | Real browser driving recovery-only `/e2/` pages in `fixtures/` for delayed responses, lifecycle controls, dirty edits, real renderer crash, bfcache restore and keyboard handoff. These are not the production view or a production B2 shell. |
| `rust_policy_model` | Independent Rust lifecycle policy in `rust_policy/` (19 scenarios plus 6 unit tests). It is not linked into the existing CLI or production shell. |

Every HTTP request is counted independently at the loopback server
(`e2_server.py`): method, target, route, profile/tenant cookies, fault label and
POST count. No request body or raw header value is recorded. Each case asserts
the exact server-side request list/count, including no redirect follow, no
retry, no automatic full-page request and no forbidden POST.

Seeded secret/content/draft markers are present only in source constants and
synthetic responses/page content. The report stores paths, hashes, counts and
safe status categories only; the serialized report and generated files under
`results/` are scanned for the seeded markers (`artifact_scan.passed`).

Browsers observed: Chromium `159.0.8154.6` (the full Chromium executable
from the local Playwright cache is used for stability; the bfcache case also
removes Playwright's default `--disable-back-forward-cache`) and Firefox
`146.0.1`. The recovery report records the exact evidence in each case.

## E2 row coverage

1. **Changed lazy chunk/worker with unchanged route; unmodified control**
   - Unmodified W6 control in Chromium/Firefox: two-row fixture content, both
     component sub-packs `offline-candidate`, exact API/component requests, no
     live adapter inferred (`observe.candidate.live_access == false`).
   - Changed lazy chunk: `/e2/lazy.html` dynamically imports the actual W6
     `/components/message-list.js` bytes; stage 2 serves changed bytes at the
     same route (`__ozmaMessageListRev = "changed"`). The dependent
     `message-list` pin invalidates to `engine`, while `channel-controls` stays
     an `offline-candidate`, and evidence digests change.
   - Changed worker: `/e2/worker.html` runs `/components/e2-worker.js` v1 then
     v2 at the same route; bytes/hashes and dependent evidence change.
   - Actual pair of Rust CLI modes still passes the four-request declared
     workflow while the lazy chunk and worker are changed; unrelated declared
     bindings remain usable. No live adapter is inferred.

2. **Reorder identical labels, delete selected row, remount, duplicate cursor or generation gap**
   - Actual W6 browser: duplicate cursor and generation gap are rejected
     atomically with exact request counts and a fresh read succeeds; identical
     labels reorder on fresh read with stale DOM handle disconnected and no
     duplicate rows; deleting the selected row detaches the stale node; repeated
     renders/remounts have no duplicate rows or duplicated event requests.
   - Actual Rust CLI both modes: duplicate cursor, duplicate row, sequence gap
     and valid delete/cached return are checked at exact server counts.
   - Independent Rust policy model: reorder/delete-selected/remount/duplicate-
     cursor/generation-gap invalidate the snapshot and reject stale targets
     until a fresh read.

3. **Switch tenant, log out, revoke or disable while a response is delayed**
   - Actual Rust CLI: foreign-tenant response rejected with no retry and no
     snapshot in both modes.
   - Real browser recovery harness (Chromium/Firefox): server holds the
     channel-b response; each lifecycle action clears rows and cache
     immediately; releasing the late response drops it without painting or
     caching; no cross-profile request is sent; switch-tenant then fetches only
     the new profile/tenant, while logout/revoke/disable deny new requests.
   - Independent Rust policy model: session generation purge and late-result
     drop for all four actions.
   - **Integration gap:** the existing CLI is a fixed single-tenant run and has
     no session lifecycle commands.

4. **Redirect, 401/403, 429, malformed/oversized body, timeout after dispatch**
   - Actual Rust CLI both modes: 302/307 redirect, 401/403/429/503,
     malformed JSON, malformed shape, 70 KB oversized body, 3 s socket timeout
     and connection drop all reject with exact one-request server counts, no
     redirect follow, no retry, no full-page request and no POST. Error messages
     preserve numeric status codes and a distinct timeout message; they do not
     emit separate named denied/throttled/unavailable reason labels.
   - Actual W6 browser Chromium/Firefox: same fault matrix with exact server
     counts and observed failures listed below.
   - Independent Rust policy model classifies denied, throttled and
     unavailable semantically.

5. **Pressure during dirty edit, crash, back/forward restore, keyboard handoff**
   - Actual W6 browser: keyboard-only channel switch/older/events workflow and
     keyboard error-control check; full-Chromium back/forward control. The
     failure observed is focus loss to `BODY` after async actions (see below);
     the unmodified fixture uses `Cache-Control: no-store`, so back/forward
     performed a fresh full load with a fresh API request.
   - Real browser recovery harness: dirty edit under a real browser pressure
     event is protected with draft/focus preserved and no POST/request; real
     renderer crash (`chrome://crash` / `about:crashcontent`) restore hides
     cached content until revalidation and lands focus on the verified target or
     safe-shell control; bfcache restore with `pageshow.persisted == true` hides
     cached content before revalidation (success and failure); keyboard handoff
     forwards neither draft nor keystrokes and focuses a verified target or
     safe-shell control without replaying POST/input.
   - Independent Rust policy model covers pressure eligibility protections,
     crash/bfcache restore revalidation, no replay and handoff focus.
   - **Integration gap:** B2 pressure/crash/restore/handoff controls are not
     wired into a production shell or the interactive view; the pressure event
     in the browser harness is a recovery-only custom event, not an `ozmad`
     signal.

## Result and honest failures

The saved report has **100 cases: 85 passed, 15 failed**, and
`promotion_blocked: true`. Evidence-kind counts: `actual_rust_cli` 18,
`actual_w6_browser` 43, `recovery_harness_browser` 20,
`rust_policy_model` 19. Every actual Rust CLI case, recovery harness case and
Rust policy case passed; **all 15 failures are in the unmodified W6 browser
control**:

1. **Focus loss after async actions** (rows 2 and 5, both browsers): W6
   disables the focused button while `busy`, so focus moves to `BODY` after
   events/older/switch/delete and after a 503 error. This fails
   "focus lands on a verified target or safe shell control" in the L0 control.
2. **Malformed shape and oversized body accepted** (row 4, both browsers):
   W6 checks required fields but ignores an unknown extra field and parses a
   70 KB valid JSON body without a size cap.
3. **No timeout/unavailable state** (row 4, both browsers): a held response
   leaves W6 in its `Loading`/busy state past the check window and paints the
   late result when released; timeout is not distinguished from unavailable
   errors.
4. **Firefox auto-retry on connection reset** (row 4, Firefox): the server
   observed 10 `/history?channel=a` requests from the single page load
   (Chromium observed 1). W6 JavaScript made one fetch; the browser network
   layer retried the reset connection, which still violates zero-retry request
   count at the server.

Production E2 is therefore **not passed**. In addition to those failures, the
two integration gaps above mean the lifecycle/B2 behavior demonstrated by the
recovery harness and policy model is not yet an integration result for the
existing CLI or for the new interactive view.

## Interactive view follow-up (`../view/target/release/w6-view`)

Separate runner:

```sh
python3 interactive.py
PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest -v test_interactive.py
```

`interactive.py` runs the actual `../view/target/release/w6-view` binary in
both real modes (`native` and `package`) under a private Xvfb display, through
its stdin/stdout JSON protocol, against the recovery E2 loopback server. Its
results are in a separate sanitized file,
`results/interactive-report.json`; the earlier L0/browser
`results/e2-report.json` is left byte-for-byte intact (recorded with matching
SHA-256 before/after and the same 15 failures).

**22/22 interactive cases passed** (11 scenarios x 2 modes), including:

- `restore_handoff_subsequent` and `disable_restore_subsequent`: handoff and
  disable clear content without a request, refused actions make no request,
  restore revalidates fresh rather than exposing stale cached rows, and
  subsequent older/events/channel interactions succeed with exact request
  counts and no duplicates.
- `restore_failure_then_fresh`: a 503 during restore leaves no snapshot/stale
  rows, makes no retry, then a fresh read and subsequent older interaction
  succeed; `delayed_disable_restore` holds a channel-b response at the server,
  confirms prompt cancellation/disable replies and no late paint/reply/retry,
  then restores and continues with exact request counts.
- `failure_response_open` (503) and `failure_response_events` (401): rejected
  with no retry, no stale/partial rows; events failure preserves the previous
  [3,4] sequence-0 snapshot until an explicit fresh events read succeeds.
- `duplicate_cursor`, `sequence_gap`, `malformed_json`, `malformed_shape` and
  `oversized` (70 KB): all rejected with no retry and no stale rows/duplicates;
  explicit fresh reads succeed afterward.

**Scope distinction:** this interactive report covers only the actual
`w6-view` binary under Xvfb against the recovery E2 server. It does not change
the L0 browser failure report, does not claim recovery-policy/browser-harness
results as integration for this binary, and does not test any other sibling
view. No failures were found in these 22 interactive cases; the 15 L0 browser
failures remain documented above and in the unchanged `e2-report.json`.
