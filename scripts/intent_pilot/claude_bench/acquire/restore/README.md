# restore-session — F9 semantically safe session checkpoint/restore

`acquire/restore/` is a self-contained offline Rust crate and CLI for
checkpointing and restoring an agent session without replaying side effects.
It stores transcript records, epoch-scoped permission decisions, pending
config/credentials, and tool operations with unique request/idempotency IDs.
Every snapshot is checksummed and written atomically; restore performs no
automatic replay and gates any further work behind explicit authorization,
idempotent result deduplication, or reconciliation probes.

No upstream or sibling-folder files are modified. The crate depends only on
`serde`, `serde_json`, and `sha2`, and has a committed `Cargo.lock`.

## Build, lint, test, reproduce

```sh
cd ozma/scripts/intent_pilot/claude_bench/acquire/restore
cargo fmt --all --check
cargo clippy --all-targets --offline -- -D warnings
cargo test --offline
cargo build --release --locked --offline

# Regenerate the equivalence report (writes report.json):
python3 tests/matrix.py --bin target/release/restore-session --report report.json
```

`cargo test` runs the library/CLI integration tests and
`tests/reference_matrix.rs`, which executes `tests/matrix.py` against the
freshly built binary and the independent Python reference model in
`tests/reference_model.py`. The matrix needs only `python3` from the standard
library. Current result in `report.json`: **119/119 scenarios pass, 0 fail**
(2,676 response comparisons, 224 exact snapshot byte comparisons, 169 audit
log lines checked, 2,862 secret scans).

## CLI interface

```text
restore-session serve [--snapshot FILE] [--epoch N] [--log FILE]
restore-session restore --snapshot FILE [--epoch N] [--out STATE_FILE]
restore-session checkpoint --state STATE_FILE --snapshot FILE
restore-session version
restore-session help
```

With no arguments, `serve` is used.

- `serve` reads one JSON request per stdin line and writes exactly one compact
  JSON response line per non-blank request, flushing after each line. EOF exits
  0. `--snapshot FILE [--epoch N]` starts from a verified snapshot (report on
  stderr; exit 2 and no server if rejected). `--log FILE` appends one audit
  record per request containing only `seq`, `op`, `ok`, and `error` — never
  payloads, transcript content, pending config, or credentials.
- `restore` verifies a snapshot, prints the recovery report, and exits 0 on
  accept or 2 on reject. With `--out`, the recovered plain state is written
  atomically only after acceptance; a rejected restore never touches `--out`.
- `checkpoint` validates a plain state file and writes the next generation
  snapshot atomically.
- `version` prints build and schema identifiers.

### JSONL operations

Success responses contain `"ok": true` and `"op"`. Errors contain
`"ok": false`, `"op"`, and a stable `"error"` code. Malformed JSON returns
`invalid_json`; non-object/missing `op` returns `invalid_request`; unknown
operations return `unknown_op`. Blank lines are ignored.

| Operation | Request fields | Semantics |
| --- | --- | --- |
| `status` | — | Generation, epoch, counts, sorted operation summaries, permissions, and pending key/name lists (no values). |
| `transcript_append` | `id`, `role`, `content` | Appends a unique transcript record; known pending secret values in content are replaced with `[REDACTED]`. |
| `transcript_list` | — | Lists records in insertion order with redaction re-applied. |
| `set_pending_config` | `key`, `value` | Stores pending config; scrubs any transcript text containing the value; response never echoes the value. |
| `set_pending_credential` | `name`, `value` | Same for credentials. |
| `clear_pending` | `kind` (`config`/`credential`), `key` | Removes one pending entry or returns `not_found`. |
| `grant_permission` | `key`, `decision` (`allow`/`deny`), `epoch` | Records a decision only when `epoch` equals the current permission epoch; otherwise `stale_epoch`. |
| `advance_epoch` | `epoch` | Advances the epoch; requires `epoch > current`. Existing decisions become stale and report `requires_reapproval`. |
| `check_permission` | `key` | Allows only a current-epoch `allow` decision. Deny is a valid decision (`allowed:false`, `requires_reapproval:false`); stale or missing decisions require reapproval. |
| `prepare` | `request_id`, `idempotency_id`, `tool`, `request` | Creates a `prepared` operation with computed `request_sha256`. Exact retry of a `committed` operation returns `deduplicated:true` with the stored result and unchanged attempts. Duplicate IDs are rejected (`duplicate_request`, `duplicate_idempotency`, `idempotency_conflict`). |
| `authorize` | `request_id`, `explicit: true` | Explicitly authorizes a `prepared` operation; missing/false `explicit` returns `explicit_authorization_required`. |
| `send` | `request_id` | Only an authorized `prepared` operation moves to `sent`; increments `attempts` and clears `authorized`. Otherwise `authorization_required` or `invalid_state`. |
| `complete` | `request_id`, `result` | Commits a live `sent` operation, computes `result_sha256`, stores the result. Rejected with `reconciliation_required` after a restore. |
| `abort` | `request_id` | Aborts a live `sent` operation; rejected with `reconciliation_required` after a restore. |
| `cancel` | `request_id` | Cancels a `prepared` operation (allowed before or after restore). |
| `reconcile` | `request_id`, `probe` | Allowed only for restored `sent` operations. `{"status":"absent"}` → `aborted`. `{"status":"committed","request_sha256":"…","result":…}` → adopted as `committed` only when the hash equals the operation's `request_sha256`; mismatch → `probe_hash_mismatch` (state unchanged). |
| `retry` | `request_id`, `request_sha256` | On `committed`: exact request hash returns the cached result (`deduplicated:true`, no new attempt); other hash → `idempotency_conflict`. On `aborted`: resets to `prepared` (attempts retained). On `sent`: always `reconciliation_required`. |
| `checkpoint` | `path` | Increments generation and atomically writes a snapshot; returns generation, SHA-256, version, byte count. |
| `restore` | `path`, optional `epoch` | Verifies and accepts a snapshot atomically, or returns `{"ok":false,"op":"restore","accepted":false,"error":"…"}` leaving live state unchanged. |

## State and snapshot format

A session state is deterministic JSON with these fields: `generation`,
`permission_epoch`, `transcript`, `permissions` (key → `{decision, epoch}`),
`operations` (array of `{request_id, idempotency_id, tool, request_sha256,
state, authorized, reconciliation_required, result, result_sha256, attempts}`),
`pending_config`, and `pending_credentials`. Tool states are `prepared`,
`sent`, `committed`, and `aborted`.

A snapshot envelope is canonical JSON (recursively sorted keys, no whitespace):

```json
{"format":"ozma.session.snapshot","version":1,"generation":7,"sha256":"<state sha256>","state":{...}}
```

`sha256` is SHA-256 over the canonical JSON of `state`. Request and result
hashes use the same canonical-JSON SHA-256 rule. `atomic_write` creates a
same-directory hidden temp file with `create_new`, writes all bytes,
`fsync`s the file, renames over the destination, then `fsync`s the parent
directory, cleaning up its temp file on failure. A crash before rename leaves
the previous snapshot intact; stale temp files are ignored by restore.

`decode_snapshot` rejects bad bytes with stable codes and never mutates
caller state:

| Code | Meaning |
| --- | --- |
| `truncated_or_partial` | Empty/whitespace-only or JSON that ends prematurely. |
| `corrupt_json` | Invalid JSON, trailing garbage, or invalid UTF-8. |
| `unknown_schema` | Unknown `format` string or snapshot `version`. |
| `corrupt_envelope` | Wrong envelope keys/types, or envelope generation ≠ state generation. |
| `checksum_mismatch` | Declared SHA-256 differs from canonical state hash. |
| `corrupt_state` | Shape/type/invariant failure: duplicate IDs, impossible op state, committed result hash mismatch, future permission epoch, missing fields, etc. |
| `snapshot_unreadable` | Missing/unreadable snapshot path. |
| `epoch_regression` | Restore epoch is lower than the snapshot's permission epoch. |

## Restore safety rules

On accepted restore the recovered state atomically replaces the session state,
then deterministic safeguards are applied:

1. **No automatic replay.** `replayed` is always `0`. Every `sent` operation
   stays `sent` and is marked `reconciliation_required`; every `prepared`
   operation has `authorized` cleared and is listed in
   `prepared_requiring_authorization`. `committed` results and `attempts` are
   retained. Nothing is sent or completed by restore itself.
2. **Prepared operations** can only be cancelled, or explicitly newly
   authorized via `authorize` with `explicit: true` followed by `send`.
   Attempts are unchanged until `send`.
3. **Sent operations** block `complete`, `abort`, and `retry` until a
   reconciliation probe is supplied. A matching `committed` probe adopts the
   result; `absent` aborts the operation. Only after the operation is `aborted`
   may `retry` reset it to `prepared` (attempts retained), after which it still
   needs explicit authorization and `send` increments attempts. A probe with a
   wrong request hash is rejected without changing state.
4. **Committed operations** deduplicate exact retries: `prepare` with the same
   request/iidempotency/tool/request hash, or `retry` with the matching
   `request_sha256`, returns the stored result with unchanged attempts. Any
   changed request content conflicts.
5. **Permissions are epoch-scoped.** A restore with the same `epoch` preserves
   decisions from that epoch. A higher `epoch` records the external change and
   makes all older decisions stale, so `check_permission` reports
   `requires_reapproval: true` until a fresh `grant_permission` at the new
   epoch. A lower `epoch` is rejected (`epoch_regression`) without changing
   state. Live `advance_epoch` has the same invalidation effect.
6. **Secret hygiene.** Pending config/credentials live only in session state
   and snapshots. Responses, transcript content, stderr, and the audit log
   never contain their values: transcript entries matching any pending value
   are redacted on insertion and scrubbed again when a new pending value is
   added. Audit lines contain only `seq`, `op`, `ok`, and `error`.

## Independent reference model and crash-point matrix

`tests/reference_model.py` is a from-scratch Python state machine (it does not
import or invoke Rust). `tests/matrix.py` drives the real CLI process against
it and compares every response, every successful checkpoint's exact snapshot
bytes, subcommand reports/exit codes, `--out` atomicity, audit log entries, and
secret leakage. Scenarios are isolated in per-scenario directories:

- **Crash-point matrix (51):** a 17-step session script (permissions, secrets,
  transcript, committed/aborted/prepared/sent operations, epoch advance) is cut
  at all 18 prefixes (0..=17), checkpointed, then live state drifts after the
  snapshot. Restores run in a fresh process at epochs 0, 1, and 4 (covering
  unchanged, higher external epoch, and regressions after the in-script epoch
  advance), followed by a 24-step recovery probe sequence (status, transcript,
  permission checks/reapproval, authorize/send/complete/abort/reconcile,
  matching/mismatched/absent probes, exact and conflicting retries,
  deduplication, new operations, and a final checkpoint).
- **Adversarial snapshots (56):** truncation at 8 lengths, byte flips at 6
  offsets, trailing garbage/objects, empty/whitespace/invalid JSON, non-object
  JSON, invalid UTF-8, unknown versions/formats, missing/uppercase/zeroed SHA,
  missing/extra envelope fields, missing state, 22 checksum-tampered and
  rehashed semantic corruptions (illegal states, null/mismatched committed
  results, duplicate IDs, future permission epoch, generation mismatch, etc.),
  missing files, each applied after live state exists and before a restore;
  status/transcript/retry/final checkpoint verify rejection is atomic.
- **Reconciliation (2):** restored sent operation with absent probe → aborted →
  retry permitted with attempts retained → explicit re-authorize/send →
  committed dedup; and matching-hash committed probe adoption + dedup.
- **Prepared authorization (1):** restored prepared operations reject implicit
  sends/false-explicit authorization, require explicit new authorization or
  cancel, and expose attempts only on actual sends.
- **Epoch safety (3):** regression rejected, higher epoch requires
  reapproval, deny decisions preserved within epoch and stale after live or
  restore-driven epoch change.
- **Atomic snapshot (2):** stale interrupted temp file ignored; existing
  snapshot atomically replaced across generations with no leftover temp files.
- **Subcommands (1):** `version`, `restore --out`, `checkpoint --state`, and a
  rejected `restore --out` preserving pre-existing output bytes.
- **Idempotency (1):** duplicate request/idempotency IDs and conflict codes,
  exact committed retry dedup, mismatched-hash conflict.
- **Secret hygiene (2):** redaction before/after secret declaration, malformed
  secret-bearing raw line, responses/stdout/stderr/audit log scans.

`report.json` records pass/fail counts per category and aggregate comparison
counts. `cargo test` re-runs the matrix against the test binary.
