# `ozma-media-intent`

Shared Rust playback intent core for the native and browser media players
(M2/M3). It is a standalone crate (`[workspace]`, `cdylib` + `rlib`) with no
dependencies and no `wasm-bindgen`/`wasm-pack` tool requirement. The raw wasm
module exports the ABI directly.

## Reducer API

```rust
use ozma_media_intent::{Player, State};

let mut player = Player::default();
let accepted = player.dispatch(op, generation, sequence);
```

`Player::dispatch(op, generation, sequence) -> u32` returns:

| Code | Meaning |
|---|---|
| `0` | Refused: unbound, wrong/stale generation, stale/duplicate sequence, unknown op |
| `1` | Accepted pending action (effect request) |
| `2` | Accepted observation |
| `3` | Accepted binding change (`bind` or `unbind`) |

| Op | Name | Requirement |
|---|---|---|
| 1 | `bind` | `generation > 0` and strictly greater than every previously bound generation. Cancels pending work, clears the receipt, resets sequence to 0 and confirms `Ready`. |
| 2 | `unbind` (feedback loss) | Current bound generation only. Cancels pending work, clears the receipt, becomes `Unknown` and refuses until a newer bind. Still allowed after a terminal `ended`/`failed`. |
| 3 | request play | Bound non-terminal generation, strictly increasing sequence |
| 4 | request pause | Bound non-terminal generation, strictly increasing sequence |
| 5 | request seek | Bound non-terminal generation, strictly increasing sequence |
| 6 | request stop | Bound non-terminal generation, strictly increasing sequence |
| 7 | observed playing | Bound non-terminal generation, strictly increasing sequence |
| 8 | observed paused | Bound non-terminal generation, strictly increasing sequence |
| 9 | observed seeked | Bound non-terminal generation, strictly increasing sequence; preserves confirmed playing/paused, otherwise confirms `Ready` |
| 10 | observed ended | Bound non-terminal generation, strictly increasing sequence; terminal for that generation |
| 11 | observed failed | Bound non-terminal generation, strictly increasing sequence; terminal for that generation |

A single sequence counter is shared by requests and observations. After a bind
the counter is 0, so the first accepted request or observation uses sequence 1.
Refused input never advances the sequence or changes binding/pending/state.

`state()` / the wasm `state` export returns:

| Value | State |
|---|---|
| 0 | `Unknown` (unbound or feedback lost) |
| 1 | `Ready` (bound, no confirming transport state; also confirmed seek readiness) |
| 2 | `Playing` |
| 3 | `Paused` |
| 4 | `Ended` |
| 5 | `Failed` |

Only observations (ops 7–11) confirm playback states. An accepted request stays
pending and leaves `state()` unchanged even before any feedback arrives.

`observed ended` and `observed failed` are terminal for the current generation:
the service has released, `is_terminal()` is true, and every further request or
observation returns `0` without changing state, sequence, pending or receipt.
`unbind` with the current generation is still accepted (returning to `Unknown`),
and a strictly newer `bind` directly returns to `Ready`; the same generation
cannot be reused.

Pending effects are settled only by matching owner feedback or a terminal
event:

| Pending request | Matching observation |
|---|---|
| `play` | `observed playing` |
| `pause` | `observed paused` |
| `seek` | `observed seeked` |
| `stop` | `observed paused` or `observed ended` |

An unrelated non-terminal observation (for example `seeked` while play is
pending) is still accepted as state/receipt feedback, but it leaves the
pending request outstanding and does not increment cancellation. Matching
feedback clears pending without cancellation. A terminal `ended`/`failed`
always clears pending; when it does not match the pending request it is counted
as a cancellation.

The reducer tracks:

- `pending`: the latest accepted effect request (`PendingEffect { op, generation, sequence }`) until matching feedback, terminal release, binding loss or a newer request;
- `receipt`: the latest accepted owner observation (`Receipt { op, generation, sequence, state }`);
- `effect_count`, `observation_count`, `cancellation_count` (pending requests
  superseded by a newer request, invalidated by unbind/rebind, or cleared by an
  unmatched terminal release).

An accepted new request supersedes an older pending request (cancellation).
Unbind or a newer bind cancels pending work and discards the old receipt.
`reset()` restores the default state including the highest accepted generation.

## Runtime playback admission gate

The parent crate exports a reusable live-input admission gate for the authored
media declarations, backed by the actual pinned SDK I2 `verify` and
`resolve_candidates` functions. It includes the single pinned SDK source file
from `qualification/sdk/interface_intent.rs` directly (no second SDK copy) and
does not link the qualification fixture/adapter exports into production. It
uses the unchanged authored declarations in `spec/` (no rule stripping).

Public Rust API:

```rust
pub fn ozma_media_intent::admit_playback(input: &[u8]) -> bool
```

Raw WASM ABI (`wasm32` targets only; native callers use the pure slice
`admit_playback(&[u8])` API without any shared mutable pointer):

```text
admission_buffer() -> *mut u8   // stable, 4096 writable bytes in linear memory
admit_playback_json(len: u32) -> u32 // 1 admitted, 0 refused/invalid
```

JavaScript writes one UTF-8 JSON document (at most 4096 bytes) at the pointer
returned by `admission_buffer()` and calls `admit_playback_json(len)` with the
byte length. The existing `dispatch` / `state` / `reset` reducer ABI is
unchanged and keeps its own process-local `Player`.

The input is a single flat JSON object with exactly these fields (unknown,
missing, duplicate or mistyped fields are rejected):

| Field | Type |
|---|---|
| `owner_id`, `encoder_id`, `destination_id`, `session_id` | nonempty valid identity string (trimmed, no control characters, <= 512 bytes) |
| `generation` | positive integer (`> 0`) |
| `sequence` | nonnegative integer |
| `feedback` | boolean |
| `writer_count` | integer (must be exactly `1`) |
| `stop_reachable` | boolean (must be `true`; zero-step Stop reachability) |
| `status_available` | boolean (must be `true`; host capability to present observed playback status alongside active output, not proof of physical output) |
| `operation` | `"play"` \| `"pause"` \| `"seek"` \| `"resume"` \| `"stop"` |
| `state` | `"ready"` \| `"playing"` \| `"paused"` \| `"ended"` \| `"failed"` \| `"unknown"` |

Admission rules:

- identities must be valid; `feedback` must be current (`true`);
  `writer_count` must be exactly one, `stop_reachable` must be `true` and
  `status_available` must be `true`; `ended`, `failed` and `unknown` states
  are refused.
- initial `ready` from `playback/open` permits `operation: "play"` with
  `sequence: 0` before any observation; later `playing`/`paused` states
  require `sequence > 0`. Any other `sequence == 0` input is refused.
- the gate builds a verifier snapshot, candidate bindings and witnesses only
  from the supplied live fields: one transport writer on the declared owner
  surface, current `media-playback-owner` feedback, single-writer,
  `stop_reachable` for the `reachable` predicate, `status_available` for the
  independent `perceptible-together` predicate, and same-surface. It never
  synthesizes catalog/track confirmation, hardware evidence or a fixture
  trace result. The complete authored declaration is verified unchanged via
  `verify`, and the authored playback-phase rules (verbatim, with only the
  explicit catalog and track-selection rule IDs excluded; any future/unknown
  mandatory rule, including one scoped without a phase, stays in scope) are
  resolved via `verify`/`resolve_candidates` requiring an admitted selected
  candidate and satisfied mandatory rules.

Limits: this is a local predicate over caller-supplied state, not hardware
attestation, authority, physical audio/video observation or a live I5 owner
trace. `stop_reachable` and `status_available` are independent host
assertions, not measurements of physical Stop reachability or perceptibility.
Unrelated catalog/track-selection rules remain in the full authored
declaration and are not fabricated; playback admission evaluates the declared
playback scope while keeping unknown/future mandatory rules visible. The
4096-byte raw buffer ABI (`admission_buffer` / `admit_playback_json`) is
compiled only for wasm32 targets; native callers use the pure slice API
`admit_playback(&[u8])`, which has no process-wide mutable buffer pointer.
Callers of the WASM ABI must serialize writes and calls on the shared buffer.

Admission tests live in `tests/admission.rs` (native live-input mutations and
native slice tests), unit tests in `src/admission.rs` (independent Stop-rule
witnesses and scope-filtering safety), and `tests/wasm_runner.mjs` (real WASM
module with live buffer mutations). They cover valid initial ready play,
positive sequences for playing/paused, terminal/unknown refusal,
identity/feedback/writer/Stop/status mutations, absent fields, exact
schema/type/duplicate rejection and buffer bounds.

## Declaration binding (build-time)

`build.rs` invokes `python3 build/spec_binding.py` (standard-library `json`
only, no extra dependencies) to compile `spec/media-application-ir.json` and
`spec/media-interface-intent.json` into `task_bindings.rs` in `OUT_DIR`. The
compiler rejects duplicate JSON keys through `object_pairs_hook`, and the build
fails closed when any mapped task is missing, ambiguous, renamed from its
stable task id, or mismatches the required contract (`media`), contract revision
(`1`), permission (`media.playback.write`), confirmation flag, `playback` update
slot, interface phase/mode/role, control activation/cadence/arguments, or
feedback requirement (`media-playback-owner`, `confirmed`, 5000 ms,
`monotonic`). The interface document's application id and revision must match
the Application IR exactly. Malformed JSON is rejected.

Compiled Rust API (generated constants and binding table re-exported at the
crate root):

- `TASK_PLAY = "media.play"`, `TASK_PAUSE = "media.pause"`,
  `TASK_SEEK = "media.seek"`, `TASK_STOP = "media.stop"`
- `REQUEST_OP_PLAY = 3`, `REQUEST_OP_PAUSE = 4`, `REQUEST_OP_SEEK = 5`,
  `REQUEST_OP_STOP = 6`
- `TaskBinding` / `TASK_BINDINGS` with the compiled contract, revision,
  permissions, confirmation, intent task, control and feedback metadata
- `task_binding(task_id) -> Option<&'static TaskBinding>`
- `request_op_for_task(task_id) -> Option<u32>`
- `declared_request_ops() -> &'static [u32]` (derived from the mapping, `[3, 4, 5, 6]`)
- `Player::dispatch_task(task_id, generation, sequence) -> u32`

`dispatch_task` resolves the stable task id through the compiled mapping and
delegates to `dispatch` with the mapped request op. Unmapped or unknown task
ids return `0` without changing pending, sequence or state. The raw numeric
`dispatch(op, generation, sequence)` ABI, `state()` and `reset()` are
unchanged and remain the exported WASM ABI.

### Tasks still implemented by the host

Only `play`, `pause`, `seek` and `stop` are bound to this reducer. The
following declared tasks remain host implementations and are intentionally
refused by `dispatch_task` (`media.resume` is not aliased to `play` because it
needs host resume-position and explicit-intent handling):

- `media.library`
- `media.browse`
- `media.search`
- `media.details`
- `media.track.select`
- `media.resume`

## Raw wasm exports

One process-local `Player` backs the raw C ABI:

```text
// Native and wasm32:
dispatch(op: u32, generation: u32, sequence: u32) -> u32
state() -> u32
reset()

// wasm32 only (native callers use `admit_playback(&[u8])`):
admission_buffer() -> *mut u8
admit_playback_json(len: u32) -> u32
```

The release module has no imports and exports `memory`, `dispatch`, `state`,
`reset`, `admission_buffer` and `admit_playback_json`. Native builds do not
expose the raw admission pointer/buffer exports.

## Build

```sh
./build-web.sh
```

This runs `cargo build --locked --release --target wasm32-unknown-unknown` and
copies the module to `../controller/ui/public/media-intent.wasm`. An optional
first argument or `OZMA_MEDIA_INTENT_OUT` overrides the output path. Build
output directory precedence is `OZMA_MEDIA_INTENT_TARGET_DIR`, then the
caller's `CARGO_TARGET_DIR`, then `<crate>/target`; the script passes the
resolved directory to `--target-dir` and reads the artifact from it. No binary
artifact is checked in (`.gitignore` excludes `target/` and `*.wasm`).

## Tests

```sh
cargo test
python3 tests/validate_fixtures.py
```

- `tests/admission.rs` exercises the public native slice API `admit_playback`
  with live-input mutations (valid ready play, sequence rules,
  identity/feedback/writer/Stop/status mutation, absent fields, terminal
  refusal, strict JSON schema). Unit tests in `src/admission.rs` check the
  independent witnesses and playback-scope filtering safety; the WASM raw
  buffer ABI is exercised by `tests/wasm_runner.mjs`.

- `tests/native.rs` runs the shared `tests/trace.tsv` through `Player` and
  checks pending/receipt/cancellation tracking, unmatched observations,
  terminal `ended`/`failed` release and rebind rules, refused binding changes,
  seeked semantics, reset, dispatch by stable task id and the native ABI
  exports.
- `tests/spec_binding.rs` runs `tests/test_spec_binding.py`, which imports the
  exact `build/spec_binding.py` compiler used by `build.rs` and tests
  deterministic generation, CLI output and mutation/rejection for missing,
  ambiguous, renamed, malformed and mismatched declarations (contract,
  revision, permission, confirmation, updates, application identity, interface
  task/control joins, activation, arguments and feedback).
- `tests/wasm_exec.rs` rebuilds the real `wasm32-unknown-unknown` module into
  `target/wasm-test-build` (or uses an explicit `OZMA_MEDIA_INTENT_WASM`) and
  runs the same trace against the instantiated WebAssembly module in Node.js
  (`tests/wasm_runner.mjs`).
- `tests/fixtures.rs` invokes `tests/validate_fixtures.py`, which validates the
  shared fixtures against the pinned SDK main JSON Schemas and checks semantic
  references, task coverage, predicate argument types against the vocabulary,
  SDK I2-compatible rule subjects and group relations, required mandatory
  rules (no rule stripping), grouping/accessibility preservation, documented
  compatibility extensions and negative cases (duplicate IDs, dangling
  references, stale application revision, unknown predicates/arguments,
  argument type mismatches, unsupported group relations, group rule subjects,
  stripped mandatory rules, duplicate JSON keys, schema type failures).

## Shared application and interface-intent fixtures

- `spec/media-application-ir.json`: `org.ozma.application/1` document for
  `org.ozma.media` (`media-app-r1`) with ten tasks covering library, browse,
  search, details, track selection, resume, play, seek, pause and stop, plus
  service/local state slots.
- `spec/media-interface-intent.json`: `org.ozma.interface-intent/1` companion
  (`media-intent-r1`) with content, controls, tasks, groups and mandatory /
  should rules for those ten tasks. Playback status starts as `unknown`; all
  transport controls require confirmed feedback from `media-playback-owner`,
  single-writer transport, zero-action Stop reachability with audience
  `viewer` and `visual`/`audible` perceptibility, and track-selection feedback
  or the declared guard. The should-rule transport preference keeps
  `group.transport` as its predicate subject and names the five transport
  controls as SDK-accepted rule subjects.
- Pinned SDK I2 compatibility: group relations use only the implemented
  `same-surface` and `writer-exclusivity` constraints (`group.catalog-navigation`
  keeps `same-surface`; `group.transport` keeps `same-surface` and
  `writer-exclusivity`). The original `group.catalog-navigation` `affinity`
  relation is retained in the top-level
  `extensions["org.ozma.media/i2-compatibility"]` record with the alternative
  mandatory expression documented as `same-surface`; no rule is stripped.
- `spec/media-predicate-vocabulary.json`: the pinned
  `org.ozma.interface-predicate/1` vocabulary used by the rules. All predicate
  arguments in the intent match the vocabulary types; the qualification crate
  verifies that the unmodified authored intent is admitted by the pinned SDK
  I2 `verify`/`resolve_candidates` for a valid plan and rejects bad plans.
- `spec/schemas/`: byte-for-byte copies of SDK main (`ozma-sdk` commit
  `ac4f7cd`) `application-draft-1.schema.json` (SHA-256 `9ba98637…`),
  `interface-intent-draft-1.schema.json` (SHA-256 `fe002dbf…`) and
  `interface-predicate-v1.schema.json` (SHA-256 `c9f7ae93…`). When a local SDK
  main checkout is reachable the validator additionally checks the copies
  match it; otherwise validation is fully offline.

## Scope

This crate is a local reducer, live-input admission gate and shared
description; it performs no media I/O, owns no catalog or provider data and
makes no claim about physical audio or video output. Local generation and
sequence are independent of controller playback-session generation/sequence
per `docs/media-intent.md`. The admission gate includes the qualification
crate's single pinned SDK I2 source file directly for live-input playback
admission without linking qualification fixture exports. The nested
`qualification/` crate runs the pinned SDK I2 verifier and I5 readiness
corpus natively and under WASM without modifying the SDK or claiming live
owner runtime evidence.
