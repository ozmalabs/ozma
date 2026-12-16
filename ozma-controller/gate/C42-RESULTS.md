# C4.2 results: streamed `secrets.seal` / `secrets.unseal`

C4.2 lets a capability seal and unseal payloads over the 16 KiB single-shot
limit through the core key store, with the single-shot envelope byte for
byte, so the cameras port can seal v2 segments without the key leaving the
store (CAM-SEGMENT-SEAL). Branch `controller-migration/c4-2-streamed-seal`
on INT-2 (`d3b17888e`). Recorded 2026-12-16 on a shared host.

Inputs (read-only): `ozma-controller/gate/C7-RESULTS.md`,
`INT2-RESULTS.md`; the cameras port README
(`ozma-wt/ozma-r-cameras/ozma-cameras/README.md`, *Segment sealing*,
*Needs*); `controller/camera_recording.py` (v2 segment format) and
`controller/key_store.py` (the worktree's copies, identical to the main
checkout's); contract sdk-a47 `2586ada` (ABI 1.4,
`spec/prose/core/controller-capability.md`: *Streamed rpc*, *rpc body
limit*, *Ending a body after an early answer*); `capabilities/core/` in the
main checkout (core minor 5); plan row C4.2.

## Design

### Wire shape

Both methods keep their names and gain a streamed form (ABI 1.1 streamed
rpc, so cameras' manifest at contract minor 1.1 can use it):

| Call | Request | Answer |
|---|---|---|
| `secrets.seal`, `streamed: true`, `response_stream: true` | `{handle, content_length, aad_b64?, usage?: "data"}`; the plaintext as `stream` data frames, ended by `close` | `{streamed: true, algorithm, key_id, sealed_format, sealed_length}`, then the sealed bytes as data frames, then `close` |
| `secrets.unseal`, `streamed: true`, `response_stream: true` | `{handle, content_length, aad_b64?}`; the sealed bytes as data frames, ended by `close` | `{streamed: true, plaintext_length}`, then the plaintext as data frames, then `close` |
| either, `streamed: true` without `response_stream` | as above | the inline single-shot answer (`{sealed, …}` / `{plaintext_b64}`) when the plaintext is at most 16 KiB, else `resource_exhausted` |

`sealed_format` says how the sealed bytes are laid out:

* `nonce-ct` (camera profile: `cameras.footage`, purpose `footage`): raw
  `nonce(12) ‖ ciphertext ‖ tag(16)`. The single-shot `sealed` of the same
  message is its standard base64. This is the part of a v2 segment after
  `profile ‖ header_len ‖ header`.
* `json-v1` (policy profile, every other secret): the UTF-8 text of the
  single-shot `sealed` JSON itself (`{"alg","ct","kid","nonce","v"}`), so
  a streamed value is a valid single-shot value and the reverse.

`content_length` is required and the body must be exactly that long. The
key store answers only after the body's `close`, because the ABI ends a
request body as soon as its call is answered (revision 5, *Ending a body
after an early answer*); there is no full-duplex streamed rpc.

### Chunking

There is no chunked format. A payload is one AEAD message with one nonce,
computed incrementally (`ozma-controller-keystore/src/stream.rs`,
`StreamAead`):

* ChaCha20 (12-byte nonce) or XChaCha20 (24-byte nonce) keystream from the
  `chacha20` crate, seeked to block 1 after the Poly1305 key is taken from
  block 0;
* Poly1305 from the `poly1305` crate over `aad ‖ pad16 ‖ ct ‖ pad16 ‖
  le64(len aad) ‖ le64(len ct)`, with a 16-byte carry so frame boundaries
  do not matter.

These are the same two crates and the same construction `chacha20poly1305`
0.10 uses (`src/cipher.rs`), only fed piecewise. Frames on the wire are
32 KiB of raw data from the caller (any size up to the 64 KiB frame works)
and 24 KiB from the core (a multiple of 3, so `json-v1` base64 frames stay
whole).

Both directions go through a spool: an unnamed temporary file
(`tempfile::tempfile_in`, `O_TMPFILE`, 0600) in `<state>/keystore-spool`
(0700) that only ever holds ciphertext and disappears with its stream.

* **Seal**: each frame is encrypted in place as it arrives and the
  ciphertext appended to the spool. After `close` (and a length check) the
  handle is checked again, the tag computed, and the answer streamed from
  the spool (`nonce`, `ct`, `tag`; or `prefix`, base64(`ct ‖ tag`),
  `suffix` for `json-v1`).
* **Unseal**: the ciphertext goes to the spool (for `json-v1`, the `ct`
  member is base64-decoded on the fly; the other members, at most 4 KiB,
  are kept and checked as the single-shot unseal checks them: `v`, `alg`
  allowed by the crypto policy, `kid` of this secret, nonce length). After
  `close`, the handle is checked again and the Poly1305 tag is verified
  over the whole spool. Only then is the head sent and the plaintext
  streamed, decrypted from the spool frame by frame. The tag is computed a
  second time during that read; a spool that changed after verification
  ends the stream with close 1011.

Fail closed: a body that is aborted (close with a code), lost (no close),
late (deadline), shorter or longer than `content_length`, reordered,
truncated (by length or consistently), tampered anywhere or under the wrong
AAD, secret or handle is a fault (`invalid_request`, `uncertain` for the
deadline) and no plaintext frame exists. Limits: 1 GiB of plaintext
(`MAX_STREAM_BYTES`), at most 8 streams in progress
(`resource_exhausted`), `usage: mac-key` stays inline. Memory per call is
a few frames: the spool is read 24 KiB at a time, the answer channel holds
8 frames.

### AAD and nonce scheme

Unchanged from the single-shot seal (`src/secrets.rs`):

* Camera profile: ChaCha20-Poly1305, a fresh 12-byte OS-random nonce per
  message, the caller's `aad_b64` as the associated data. For a v2
  segment the capability passes `profile ‖ header_len ‖ header`
  (`camera_recording._segment_aad`).
* Policy profile: the policy's first available AEAD (XChaCha20-Poly1305
  under the SDK default policy), a fresh 24-byte nonce, associated data
  `"ozma:controller-keystore:seal:v1\0" ‖ secret ‖ "\0" ‖ alg ‖ "\0" ‖
  kid ‖ "\0" ‖ caller aad`. An AEAD the policy allows but that has no
  incremental implementation here (AES-256-GCM) is `unsupported` for the
  streamed form only.

One key and nonce per message, and 1 GiB is far under ChaCha20's 2^32
block counter (256 GiB).

### Compatibility argument

1. ChaCha20 is a keystream indexed by byte position and Poly1305 is a
   polynomial over the 16-byte blocks of one fixed byte string. Feeding that
   string piecewise, with the partial block carried, evaluates the same
   polynomial, so the output is the same function of (key, nonce, aad,
   plaintext) as the one-shot AEAD. The only random input is the nonce.
2. The streamed bytes map to the single-shot value by a fixed encoding:
   base64 for `nonce-ct`, identity for `json-v1`. The `json-v1` text is
   produced by the same serializer as the single-shot seal (the envelope is
   serialized with a marker for `ct` and split there), so it holds whatever
   member order `serde_json` uses in the build.
3. Checked three ways: `stream::tests::incremental_equals_one_shot` (both
   AEADs against `chacha20poly1305`, lengths 0 to 70 001, AAD 0 to 77
   bytes, pieces 1 to 4096 bytes); `streamed_envelope_is_the_single_shot_envelope`
   (the service output against `providers().seal` and `ChaCha20Poly1305`
   with the streamed nonce, sizes 0 B to 3 MiB, both profiles, and
   single-shot and streamed values opening each other at ≤ 16 KiB); and
   Python's `cryptography` writing the identical v2 file with Rust's nonce
   (200 KiB and 3 MiB).

### Key stays in the store

`SecretKey` (`src/secrets.rs`) builds the `StreamAead` (keystream and MAC
state, `zeroize` on drop in both crates) and is dropped before the answer
streams; key bytes are not copied anywhere else. No method returns key
material: `service::stream_tests::streamed_answers_carry_no_key_material`
checks every streamed head and body for hex and base64 of the root, both
secret keys and the `key_store.py` master, and any 8-byte window of them in
the raw bytes; the spool directory is 0700 with no named entries; the
method set is still the 12 C4 methods and export-shaped calls
(`secrets.export`, `secrets.key`, `secrets.read`, `secrets.seal_stream`)
are `unsupported`, inline and streamed. The C4 test
`no_handle_api_returns_key_material` still passes.

## Contract delta (proposed: C42-STREAMED-SEAL)

Additive, proposed for core contract minor 6. Not applied to the SDK or
the main checkout. The core implements it now: the streamed request
schemas live in `ozma-controller/capabilities/core-delta/c42-streamed-seal.schema.json`
and `src/contract.rs` merges them beside the unchanged contract copy
(`check_streamed_request`, used by `ControllerCore::admit` when the call has
a body). When the contract adopts the delta, regenerate the copy and drop
the overlay.

Proposed `contract.md` text, *Decisions*:

> **C42-STREAMED-SEAL (minor 6).** `secrets.seal` and `secrets.unseal`
> accept a streamed body (ABI 1.1 `streamed: true`) and a streamed result
> (`response_stream: true`) for payloads over 16 KiB, such as camera
> segments (CAM-SEGMENT-SEAL). The envelope is the single-shot one: one
> AEAD message, no chunked format. The request carries `content_length`
> instead of `plaintext_b64` / `sealed`; the answer, given after the body's
> `close`, is `{streamed: true, algorithm, key_id, sealed_format,
> sealed_length}` (seal) or `{streamed: true, plaintext_length}` (unseal),
> followed by the bytes as data frames. `sealed_format` `nonce-ct` (camera
> profile) carries raw `nonce ‖ ct ‖ tag`, whose base64 is the single-shot
> `sealed`; `json-v1` carries the single-shot `sealed` text. Unseal
> answers only after the whole ciphertext authenticated; a body that is
> aborted, truncated, longer than `content_length`, reordered or tampered is
> `invalid_request` with no plaintext. A streamed result that ends with a
> close code is not valid plaintext. Without `response_stream`, a streamed
> body is answered inline up to 16 KiB, else `resource_exhausted`. Limits:
> 1 GiB plaintext, `usage: mac-key` inline only; too many streams in
> progress is `resource_exhausted`. Unchanged: the inline forms, the 16 KiB
> single-shot limit, handles, AAD binding, faults.

Operations table: `secrets.seal` and `secrets.unseal` rows get
*streamed optional, response_stream optional* (as `nodes.http`), minor 6
for the streamed form, with the text above.

Schema (`$defs` additions; `secretHandle` is the contract's):

```json
"rpc-stream.secrets.seal.request": {
  "type": "object", "additionalProperties": false, "required": ["handle", "content_length"], "x-ozma-minor": 6,
  "properties": {
    "handle": {"$ref": "#/$defs/secretHandle"},
    "content_length": {"type": "integer", "minimum": 0, "maximum": 1073741824},
    "aad_b64": {"type": "string", "maxLength": 5464},
    "usage": {"const": "data", "default": "data"}
  }
},
"rpc-stream.secrets.seal.response": {
  "type": "object", "additionalProperties": false, "x-ozma-minor": 6,
  "required": ["streamed", "algorithm", "key_id", "sealed_format", "sealed_length"],
  "properties": {
    "streamed": {"const": true}, "algorithm": {"type": "string"}, "key_id": {"type": "string"},
    "sealed_format": {"enum": ["nonce-ct", "json-v1"]},
    "sealed_length": {"type": "integer", "minimum": 0}
  }
},
"rpc-stream.secrets.unseal.request": {
  "type": "object", "additionalProperties": false, "required": ["handle", "content_length"], "x-ozma-minor": 6,
  "properties": {
    "handle": {"$ref": "#/$defs/secretHandle"},
    "content_length": {"type": "integer", "minimum": 0, "maximum": 1431659884},
    "aad_b64": {"type": "string", "maxLength": 5464}
  }
},
"rpc-stream.secrets.unseal.response": {
  "type": "object", "additionalProperties": false, "required": ["streamed", "plaintext_length"], "x-ozma-minor": 6,
  "properties": {"streamed": {"const": true}, "plaintext_length": {"type": "integer", "minimum": 0}}
}
```

The `rpc-stream.` prefix keeps the definitions apart from the
`rpc.<method>.request` rule (one request schema per method) that the
generator and `contract::tests` enforce. If the generator gains a
`streamed_request` slot per method, these move there. The unseal maximum is
the `json-v1` text of the largest plaintext (`ceil((2^30 + 16) / 3) * 4 +
4096`); `contract::tests` checks both maxima equal the key store's
constants.

## Gate results

Every run on loopback only (ephemeral ports from the tests; nothing bound
7380; the running controller, the main checkout, other worktrees and the
SDK were not touched; fixtures only: each test makes its own controller
directory, master key and `key_store.py` store with a fixed test password).
Logs: `/tmp/c42-gates/*.log`.

| Gate | Result |
|---|---|
| A 200 KiB Python v2 segment, Python seals → Rust unseals streamed (`tests/stream_wire.rs` with `gate/segment_v2.py`, `/usr/bin/python3`, cryptography 50.0.2) | **PASS**; also 3 MiB + 5 B |
| Rust streamed seal → Python `_decrypt_segment` | **PASS** (200 KiB, 3 MiB) |
| Byte-identical where deterministic | **PASS**: Python `_encrypt_segment` with Rust's nonce writes the identical file (205 010 and 3 145 943 bytes); the service output equals the one-shot AEAD for both profiles |
| 0 B, 1 B, 16 KiB, 16 KiB + 1, 200 KiB, 5 MiB over the wire, both profiles | **PASS**: round trip; streamed values ≤ 16 KiB open single-shot; sealed lengths 28, 29, 16 412, 16 413, 204 828, 5 242 908 (`nonce-ct`) and 134, 134, 21 978, 21 978, 273 198, 6 990 638 (`json-v1`) |
| Single-shot ↔ streamed at the service | **PASS**: 0 B to 3 MiB + 7 B, framings of 1, 4093 and 32 768 bytes; a 16 KiB + 1 single-shot seal is still `resource_exhausted` |
| Truncated / reordered / tampered mid-way, fail closed | **PASS**: over the wire (early close, consistent truncation, two frames swapped, one bit flipped at 100 000): `invalid_request`, 0 plaintext bytes released; at the service, both profiles, also last byte missing, tag tampered, aborted 1011, ended without close, longer than declared, trailing data, wrong AAD, another secret's handle, aborted and truncated seals, a handle closed mid-stream (`not_found`) |
| Tampered Python segment in Rust / tampered Rust segment in Python | `invalid_request` / `SegmentIntegrityError` (exit 3) |
| Memory bounded, 128 MiB payload (`cargo test --release --test stream_rss`) | **PASS**: peak RSS (`VmHWM`, reset after the fixture) 8 824 KiB before, 11 500 KiB after the seal, 11 896 KiB after the unseal: **+3 072 KiB** for 128 MiB each way (bound asserted: 64 MiB). Seal 976 ms, unseal 919 ms over the in-process wire. Debug build, 8 MiB: +2 488 KiB |
| Key never leaves the store | **PASS**: `streamed_answers_carry_no_key_material` (above), `no_handle_api_returns_key_material`, `x509_and_mac_responses_carry_no_key_material` |
| Single-shot path unchanged | **PASS**: C4 service tests unchanged and passing; C4 gate `compat.py` 51 ok lines with `/usr/bin/python3` and 52 with `/tmp/c4-venv/bin/python` (as at INT-1, C7, INT-2), `compat_mesh_ca.py` 30/30 with each, 0 failures |
| `cargo build`, `cargo clippy --all-targets -- -D warnings` for ozma-controller-keystore, ozma-controller, ozma-capability | clean (the C4 gate also ran them with ozma-controller-auth and ozma-capability-workload: clean) |
| `cargo test` for the same three crates (`--no-fail-fast`) | all pass: 38 test binaries, 249 tests, 0 failures, 0 skips |
| C4 gate (`ozma-controller-keystore/gate/run_gate.sh /usr/bin/python3 /tmp/c4-venv/bin/python`) | **PASS**: build, clippy, tests (34 binaries, 261 tests), release build, compat as above |
| C7 conformance (`tests/c7_conformance.rs`) | **PASS**, same as INT-2: 36 methods, 158 schema-valid lister answers, 1 documented fault (`input` `secrets.seal` `not_found`), 36 host denials, 12 core denials, 24 `invalid_request`, 32 fault cases, 0 failures |
| B5 against the real core on the live set (`tests/b5_real_core.rs`, main checkout read-only) | **PASS** 11/11; 165 core calls: 68 schema-valid answers passed on, 47 `denied`, 33 `not_found`, 15 `unavailable`, 2 `conflict` (identical to INT-2) |
| B5 in ozma-capability (`b5_set`, `b5_bus`, `b5_edges`) | pass (see the flake below) |
| Integrated core (`ozma-controller/tests/c42_streamed_seal.rs`, new) | **PASS**: a capability with cameras' manifest shape at ABI 1.1 and its two `secret` leases; 200 KiB streamed both profiles through `ControllerCore` (admission, delta schema, routing); heads valid against the delta's response schemas; tampered → `invalid_request`; missing `content_length` or `plaintext_b64` with a body → `invalid_request`; a body on `settings.get` → `unsupported`; a single-shot 16 KiB value opens streamed |

Flakes and findings during the runs:

* **Found and fixed** (`27a959f5f`, ozma-capability): `CoreClient::call_stream`
  spawned the body pump before writing the call, so under load a body frame
  could reach the host before the rpc that attaches the body's feed. The
  host acknowledged and dropped that frame (`Conn::feed` with no feed for
  the stream), and the core then waited for a body that never completed
  until the deadline (`uncertain`). It showed as one of three parallel
  `stream_wire` runs ending after 282 s with `uncertain`. The pump now
  waits until the call frame is on the connection. The new
  `ozma-capability/tests/streamed_core_call.rs` (512 streamed core calls
  from 64 tasks) fails without the fix (`no reply … by its deadline`) and
  passes with it (5 runs); `stream_wire` passed in 3 parallel runs after it.
  This affects every capability-side streamed call (also `nodes.http`
  bodies), not only seal.
* `ozma-capability` `b5_bus::hot_update_fences_provider_generations`
  failed once in the first full run, before any ozma-capability change
  (`calls failed across the swap: ["Unavailable"]`, a timing assertion
  about a hot update under parallel load); it passed in the later full run
  and in the C4 gate.
* The known `ttl_close_and_limits` flake did not occur.

## Changes

| Crate | Change |
|---|---|
| ozma-controller-keystore | `src/stream.rs` (new): `StreamAead`, spool, body reader, base64 in pieces, answer streams, limits. `src/secrets.rs`: `SecretKey::stream_alg`, `stream_nonce`, `stream_aead`, `stream_format`, `stream_envelope` (the key stays in the module). `src/service.rs`: `seal_streamed`, `unseal_streamed`, `CoreService::call_streamed`, `set_spool_dir`, `streams_in_progress`; `src/service_stream_tests.rs`. Dependencies `chacha20`, `poly1305` (both with `zeroize`, already in the lock file), `bytes`, `tempfile`, `tokio`. Tests `tests/stream_wire.rs`, `tests/stream_rss.rs`, `tests/stream_support/`; `gate/segment_v2.py`. README |
| ozma-controller | `src/contract.rs`: the delta overlay and `check_streamed_request`. `src/core_service.rs`: `admit` checks a streamed call against its streamed form; `serve` routes a streamed `secrets.seal`/`unseal` to the key store. `capabilities/core-delta/c42-streamed-seal.schema.json`. `tests/c42_streamed_seal.rs` |
| ozma-capability | `src/client.rs`: the body pump waits for the call frame (above). `tests/streamed_core_call.rs`. The host needed no change: C7's `CoreService::call_streamed` and `CoreReply::Streamed` relay the streamed answers |

Not touched: the contract copy (`ozma-controller/capabilities/core/`), C5
and C6 areas (state import/export, legacy shims), other crates.

## What the cameras cut still needs

* **Use the streamed form** in `ozma-cameras/src/core.rs` (`CoreFootageCipher`,
  lines ~198-216): call `secrets.seal` through `CoreClient::call_stream` with
  `{handle, aad_b64: profile ‖ header_len ‖ header, content_length}`, the
  segment file as the body (32 KiB frames), `response_stream: true`, and
  append the answer's frames (`sealed_format` `nonce-ct`) after the header.
  Keep failing closed when the core answers `invalid_request` or
  `unsupported` for the streamed form (a core without C4.2) and when the
  answer stream ends with a close code. The 16 KiB inline path can stay
  for small segments or go.
* **Its ozma-capability**: the port builds against `../ozma-capability`;
  it needs `CoreClient::call_stream` (B1.2/INT-2) and the body-ordering fix
  `27a959f5f`. Its `StreamedRpc` trait (today only against the mock
  mesh-connect) can then sit on `call_stream` for both the seal and
  mesh-connect's streamed upload.
* **Deadlines**: pass a `timeout_ms` that covers sending the segment and the
  core's verification; the answer stream must end within the deadline plus
  the core's 30 s grace. A streamed answer cannot be replayed from a
  receipt (ABI: a retry gets `uncertain`), so a failed seal is retried as a
  new call.
* **Contract adoption**: the A-lane adopts C42-STREAMED-SEAL as core minor
  6; cameras then requires `min_minor: 6` (today 4) and the core drops the
  overlay. Its mock core should serve the streamed form (or the port runs
  its crypto suite against the real core through an adapter as in C7).
* **Disk for the spool**: the core needs free space in its state directory
  for the segments being sealed at once (at most 8 streams).
* Unchanged from the cameras README: mesh-connect serving the streamed
  upload, the snapshot 307 / data-plane decision with video-streams, the
  `media-dataplane` lease and the other leases, and the legacy state
  import.

## Limits and open points

* The in-process cipher object the plan row allows as an alternative was
  not built; the streamed form covers process and in-process capabilities
  alike.
* The streamed `json-v1` unseal reads the envelope the core writes (members
  outside `ct` within 4 KiB, no escapes in `ct`); any other text is refused
  (fail closed). Only the Rust core writes policy-profile envelopes.
* The spool is re-verified while plaintext streams: a spool changed after
  verification is detected only at the end (close 1011), after some
  plaintext frames went out. The spool is an unnamed file of the core's
  process, so changing it takes the core's own user or root.
* The host still acknowledges and drops stream frames for a stream it does
  not know (`Conn::feed`); with the client fix no such frame is sent, but a
  misbehaving capability gets a silent drop rather than a fault.

## Commits (on `d3b17888e`)

| Commit | Subject |
|---|---|
| `bd41f1e82` | feat(controller-keystore): stream secrets.seal and secrets.unseal |
| `72c3f516c` | test(controller-keystore): streamed seal over the wire, Python v2 segments, peak RSS |
| `6043642fe` | feat(controller): route streamed secrets.seal/unseal to the key store |
| `27a959f5f` | fix(capability): send a streamed call's body only after the call frame |
| (this file) | docs(controller): record the C4.2 results |
