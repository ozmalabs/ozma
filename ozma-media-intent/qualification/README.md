# Media I2/I5 qualification crate

Isolated standalone qualification crate for the media playback interface. It
lives under `ozma-media-intent/qualification/` as its own `[workspace]` with
its own `Cargo.lock`. It does not edit the SDK checkout, controller workspace
or native player crate. The parent `ozma-media-intent/spec/` declarations are
embedded read-only after correction for pinned SDK I2 compatibility.

The crate feeds the real, unmodified authored media declarations into the
pinned SDK I2 `verify` / `resolve_candidates` functions, wraps them in a thin
conservative media adapter, and executes the authoritative I5 media-owner
readiness corpus natively and as a real `wasm32-unknown-unknown` module in
Node.js.

## Provenance

| Input | Pin |
|---|---|
| SDK verifier | `ozma-sdk-coherence` commit `ac4f7cd7e59e2b2618de3bbd8f42f87f1bab5144` (captured on `main`; verification accepts detached HEAD and does not require `main`) |
| SDK path | `rust/ozma-interaction/src/interface_intent.rs`, git blob `72226f07e7bf1b7bdb32393dd481de8127b452bc` |
| SDK source SHA-256 | `93009c1484eaaac9c541c220691d8c0738b0e4e9c193038c0e0c3acfc74f7b63` |
| License | MIT, Copyright (c) 2026 Ozma Labs Pty Ltd (`sdk/LICENSE-MIT`, SHA-256 `ced3c8d4e041ca3920abb09d692d804f4ed7cd3cb6dd3bf8f21e5409c093f7b8`) |
| I5 vectors (authoritative docs, embedded directly) | `docs/media-migration/i5-readiness-vectors.json`, SHA-256 `741fafa02588be6f79161df77ce0923e4d8ae8a27426756ba6db60fc1afe014a` |
| Media intent | `spec/media-interface-intent.json`, SHA-256 `e2f91805e6a8a4f4365376fd8b4dcb2f023af954387ea4eb4f4c431af62cc9e8` |
| Media vocabulary | `spec/media-predicate-vocabulary.json`, SHA-256 `984665ec4b705307eda8029bfc21f7287bc8bb262dcc3dc6a509e7040eae0974` |
| Media application | `spec/media-application-ir.json`, SHA-256 `2ba9064dad00feeddcd1ba91ae5bfeef12ca5ec07063f19085a939f041b80cc2` |
| Nested lockfile | `Cargo.lock` SHA-256 `15654805fc549355dd25ae0a5ba4953ae44b7fbbb01b4e9ad816feb64ee94f8b` (`serde_json 1.0.157`, matching SDK lock version) |

The SDK file is a byte-for-byte copy (`sdk/interface_intent.rs`) compiled as a
module without edits; its MIT SPDX header and `LICENSE-MIT` are retained.
`tests/provenance.rs` runs `tests/verify_provenance.py`, which checks every
digest and the SDK copy's Git blob ID (`git hash-object --no-filters`), confirms
there is no duplicate local I5 vector file, and always verifies the I5 inputs
even offline. For an explicit `OZMA_SDK_COHERENCE=<checkout>` it requires a
checkout containing the pinned commit and compares `git show <pin>:rust/...`
byte-for-byte; missing/invalid explicit paths fail closed. Without the
environment variable it auto-detects an existing sibling
`ozma-sdk-coherence` checkout; without one, offline verification still passes.
Detached HEAD checkouts are supported and `main` is not required.

## Layout

- `src/lib.rs` — SDK module inclusion, embedded parent declarations, embedded
  authoritative I5 corpus, JSON result envelope, raw WASM ABI
  (`qual_input_reserve`, `qual_set_input`, `qual_run_owner`,
  `qual_run_owner_authoritative`, `qual_run_adapter`, `qual_result_ptr`).
- `src/adapter.rs` — thin media adapter, snapshot/topology/witness projection,
  conservative preflight and policy checks around SDK
  `verify`/`resolve_candidates`.
- `src/owner.rs` — Rust port of the I5 `MediaOwnerTrace` state machine and
  vector corpus runner with full-state refusal checks.
- `fixtures/adapter-trace.json` — ordered negative/positive adapter traces
  shared by native and WASM tests.
- `tests/` — native tests, provenance check, WASM build and Node runner.

The I5 corpus is not copied here: `src/lib.rs` embeds
`../../../docs/media-migration/i5-readiness-vectors.json` directly and
exposes it through `qual_run_owner_authoritative`; the Node runner also checks
that supplying the authoritative file yields byte-identical result JSON.

## Authored declaration I2 compatibility

The parent-authored declaration was corrected (no rules removed) so the real
unmodified media intent passes pinned SDK reference and group checks:

- `rule.stop-reachable-with-status` now uses
  `modalities: ["visual", "audible"]`, matching the pinned vocabulary's
  `string[]` type while preserving viewer accessibility semantics.
- `rule.transport-single-surface-preference` names its five transport controls
  as `subjects` (SDK reference checking accepts content/control/task subjects)
  and keeps `group.transport` as the predicate subject.
- `group.catalog-navigation` uses the implemented `same-surface` relation;
  its original `affinity` relation is retained in the top-level
  `extensions["org.ozma.media/i2-compatibility"]` with `same-surface`
  documented as the conservative alternative expression. `same-surface`
  enforces one observed catalog surface for all members.
- No rule was stripped, and all other mandatory rules/groups keep their
  semantics.

## How the real declarations are used

- `adapter::evaluate_state` / `resolve_plans` call the pinned SDK `verify`
  and `resolve_candidates` with the real authored intent, an authored
  owner/encoder/destination topology, candidate bindings and predicate
  witnesses.
- The application declaration's `revision` (`media-app-r1`) sets the
  verifier snapshot `state_revision`; `tests/adapter_native.rs` asserts the
  embedded identifiers and semantics.
- The media vocabulary and I2-compatibility constraints are checked by the
  adapter preflight. The pinned SDK `verify` signature does not accept the
  vocabulary, so vocabulary conformance is not checked inside `verify`.
- Authored topology uses separate available surfaces per role
  (`media-owner:<id>:g<n>`, `media-encoder:<id>:g<n>`,
  `media-destination:<id>:g<n>`) and a catalog surface when catalog bindings
  are supplied. Owner feedback witnesses are emitted only when the adapter's
  media state has a current full feedback binding and a confirmed owner
  receipt for the current encoder/destination triple.

**Snapshot shape caveat:** the verifier evaluates rule conditions from
top-level snapshot fields such as `playback.bound` and `playback.playing`.
The pinned `interface-host-snapshot-v1` schema is `additionalProperties:
false` and has no `playback` field. The snapshot constructed here is a
verifier-input projection, not a schema-validated host snapshot.

## Adapter enforcement

`adapter::MediaAdapter` couples I5 owner-state transitions to a separate
`binding_generation` used for snapshot/candidate generation checks:

1. **Binding generation changes:** owner replacement, encoder removal/fallback,
   destination change, feedback bind/withdraw, and a confirmed owner receipt
   increment binding generation only when accepted. Refused transitions leave
   owner state, pending/cancelled deltas, effect count and binding generation
   unchanged. Candidate bindings whose generation differs from the snapshot
   are refused as stale.
2. **Single writer:** transport bindings must have exactly one `writer: true`.
   The pinned SDK group check rejects more than one writer (Conflict) but
   admits zero writers; the adapter refuses zero (`no-single-writer`) and more
   than one (`multiple-writers`). Read-only mirrored views use `writer: false`
   bindings; SDK `same-surface` conflict catches split surfaces.
3. **Zero-step Stop:** while playing and feedback-bound, the adapter requires
   an active Stop rule outcome of `Satisfied` with witness
   `{"actions": 0}`. Missing evidence stays Unknown; a nonzero bound or
   violated witness/outcome is refused.
4. **Explicit loss:** loss of feedback binding is refused
   (`feedback-unavailable`) even when the SDK admits because
   `playback.bound` became false and the playback rule is inactive. Missing
   encoder is refused (`encoder-unavailable`). Unavailable/unknown binding
   surfaces are marked (`unavailable-or-unknown-surface`). Current feedback
   binding without a confirmed receipt for the current encoder/destination is
   held Unknown (`owner-feedback-unconfirmed`) and does not supply satisfied
   playback feedback witnesses.
5. **Unsupported mandatory predicates and declaration limits:** the adapter
   preflight scans the declaration for unknown/unimplemented predicates,
   mandatory argument keys/types mismatching the vocabulary, SDK-incompatible
   rule subjects, unimplemented group relations, dangling mandatory
   expression subjects or malformed expressions. Any finding prevents
   `Admitted` (Unknown, or Refused when the SDK refuses/conflicts). The
   authored declaration now has no preflight findings; diagnostic mutation
   modes test each limit.
6. **Caller rule:** `resolve_plans` returns both the SDK-selected candidate
   index and the adapter verdict. Callers must gate on the adapter verdict:
   the SDK can select and admit a zero-writer plan that the adapter refuses.

## Negative and positive traces

`fixtures/adapter-trace.json` runs the same JSON through native and WASM. It
covers, with full expected rule outcomes/verdicts/reasons:

- authored declaration admitted by pinned SDK for canonical valid plan and
  rejected for missing catalog evidence, two writers, split surface, stale
  generation, unknown surface, nonzero Stop, missing/violated feedback and
  budget exhaustion;
- `resolve_candidates` deterministic ordering, conflict/refusal, and the
  zero-writer plan admitted by SDK but refused by the adapter;
- zero-step Stop actions=1, missing Stop witness, violated reachable,
  missing/violated perceptibility witness;
- ordered owner/encoder/destination/feedback sequence: enqueue, encoder
  removal with fallback, old-encoder receipt refusal, feedback rebind
  unconfirmed, mutated receipt refusal, valid receipt one effect, feedback
  withdrawal preserving confirmed state, late receipt refusal, rebind,
  owner replacement and fence of old owner feedback;
- destination change with stale old-destination and new-destination/old-delta
  receipts, then fresh route;
- feedback withdrawal preserving playing state while refusing controls;
- track-selection feedback, missing track feedback, and guard-sequence
  alternative;
- diagnostic mutation modes: unsupported mandatory predicate, unsupported
  predicate inside `any` with a known satisfied alternative (SDK admits,
  adapter holds Unknown), unsupported group relation, vocabulary argument type
  mismatch (SDK admits, adapter holds Unknown), rule subject group ID (SDK
  refuses);
- encoder removal without fallback;
- JSON boolean generations refused for feedback binds and receipts.

The authoritative `docs/media-migration/i5-readiness-vectors.json` runs all 13
cases through `owner::MediaOwnerTrace` natively and in WASM, comparing
accepted/cancelled deltas, bindings/generations, confirmed state, playing,
feedback availability, pending queue, cancellation ledger, effect count and
byte-for-byte state preservation on every refusal.

## Commands and observed results

Environment: Linux x86_64, `rustc 1.100.1 (20ddd017e 2026-11-25)`,
`cargo 1.100.1`, `wasm32-unknown-unknown` installed, `node v20.5.1`,
`Python 3.12.3`, offline local registry cache.

```sh
cd ozma-media-intent/qualification
cargo test --locked --offline
```

Observed: 23 integration tests passed (plus doc tests): `adapter_native` 12,
`owner_vectors` 5, `provenance` 5, `wasm_exec` 1. The provenance tests cover
the local checkout/auto-detected sibling, offline operation with no SDK
checkout, fail-closed missing/empty/non-git explicit paths, and a detached
checkout with no `main` branch. `wasm_exec` rebuilds the
release `wasm32-unknown-unknown` module into `target/wasm-test-build` and
Node runs the embedded authoritative 13-case owner corpus and adapter trace
with no WASM imports; WASM output asserts the pinned SDK commit/blob/digests
and invalid-input refusal. Release WASM at verification: 331,725 bytes,
SHA-256 `7b95631cb46ef979f5c7d0e6e3ecd7d698a444caeeb2c30d2dc0261be2819e7c`.

## How far I2/I5 evidence reaches

What is demonstrated:

- The real, unmodified authored media intent is admitted by the pinned SDK I2
  `verify` and `resolve_candidates` for a valid plan with full catalog, owner
  feedback, accessible Stop and single-writer evidence, and bad plans are
  rejected (by SDK conflict/refusal/budget exhaustion, or by the adapter where
  SDK lacks a check such as zero writers).
- The exact pinned SDK I2 verifier functions execute unchanged in a Rust
  native binary and a real WASM module (no imports, callable raw exports)
  against the real media intent/application declarations and predicate
  vocabulary, with authored owner/encoder/destination topology and owner
  feedback witnesses.
- All 13 authoritative I5 readiness-vector cases execute identically natively
  and under WASM with full-state transition checks, including late receipts
  after feedback withdrawal and destination change.

What is **not** established:

- **No full predicate semantics from SDK witnesses.** The SDK trusts caller
  witnesses whose arguments equal the declaration. It does not observe real
  reachability, perceptibility, physical surfaces, mirrored views, actual
  writer exclusivity, continuous feedback, held input, authority, or whether
  a receipt confirms the exact pending request. The adapter's
  `feedback-confirmed` witness covers a current binding with a prior confirmed
  state; it is not a live per-request confirmation proof.
- **SDK limitations remain in the verifier:** it accepts zero-writer plans
  (adapter refuses), ignores the vocabulary as a parameter (adapter
  preflights), trusts `should`/`must` witness outcomes without physical
  observation, and accepts inactive playback rules after feedback loss or
  owner/encoder replacement (adapter refuses). The authored `affinity`
  relation is documented in an extension rather than evaluated by SDK I2; the
  mandatory `same-surface` relation remains enforced.
- **No live I5 owner trace.** The I5 corpus is a synthetic reference model
  with declarative owner/encoder/destination identities (`owner-A`,
  `encoder-A`, `sink-A`, etc.). No real decoder/encoder/destination asserted
  identity or independent loss observation was captured, no physical audio or
  video output or encoding occurred, and no media-owner runtime trace was
  added. I2 remains a candidate verifier in SDK evidence; I5's independent
  media-owner trace requirement remains open.
- **No authority, renderer, host or deployment claim.** This crate performs
  no I/O, opens no devices or sockets, grants no authority, and does not
  change parent playback reducer/UI/native player runtime behavior or any
  cutover state.
