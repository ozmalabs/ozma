# `ozma-media-parity` — isolated offline R-media contract/parity harness

This directory is a **standalone Cargo workspace** (`[workspace] members = ["."]`) for offline acceptance checks of the upcoming R-media capability contract. By default it reads only repository files: the sanitized M0 fixtures, the existing vendored A4.9 revision-9 (ABI 1.6) `credential_context`, minimal verbatim SDK excerpts with hash provenance, and the local `ozma-capability` Rust edge/context validator. It also runs negative mutation and differential playback lifecycle tests against the local Python reference modules, plus an offline read-only shadow qualification of the three media GET routes through the real `ozma-capability` Rust host and test-only workers at negotiated ABI 1.6 (both in-process and over a temporary Unix socket to a real test-only worker process). A full external SDK comparison is optional and runs only when `OZMA_SDK_COHERENCE` is set.

The Unix suite adds a fourth authenticated read, `GET /api/v1/media/catalog/browse`, using the private Python-created SQLite index. The in-process, fixture and fallback suites retain their original three routes.

## What this is — and is not

**Is:**

- A typed Rust reader for the authoritative `docs/media-migration/m0/fixtures/rust-wire-parity.json` file and its 12 ordered direct-stream credential vectors.
- A strict-JSON wire model (`serde_json` with `preserve_order`, `arbitrary_precision`, `float_roundtrip`) proving key-order and integer preservation and NaN/duplicate-key rejection before a handler runs.
- An independent Rust contract model of the ABI 1.6 edge credential walk, context validation, redaction, and the legacy direct-stream 206/401 decisions described by the sanitized M0 vectors.
- **Production integration tests** that import the actual sibling `ozma-capability` crate (`edge_rules::edge_credentials`, `edge_rules::edge_credential`, `protocol::check_context_at`, `context::log_view`) through a path dev-dependency and route all 12 M0 vectors and the SDK revision-9 vectors through it.
- A compatibility check against the existing `ozma-capability/tests/fixtures/sdk-capability-wire-revision9.json` vendored credential context and minimal verbatim schema/prose excerpts stored in this harness with source-commit and file-hash provenance. No full SDK golden/schema/prose blobs are duplicated.
- An explicitly env-gated optional full external SDK parity test (`OZMA_SDK_COHERENCE=...`); without that variable the default run never reads outside the Ozma checkout and has no sibling-directory fallback.
- Typed Rust playback request/response records plus a process-local model of `controller/media_playback.py`, and a Rust port of `controller/media_owner_trace.py` for differential lifecycle traces.
- A place for explicit negative mutation tests: reordered/duplicated/undeclared credentials, wrong kinds, ABI-below-1.6 contexts, forwarding leaks, malformed requests, stale/replayed receipts, and mutated wire expectations.
- An offline read-only shadow qualification (`src/shadow.rs`, `tests/shadow_read_qualification.rs`, `tests/shadow_unix_process.rs`) that projects `GET /api/v1/media/continue-watching`, `GET /api/v1/media/playback` and `GET /api/v1/media/progress` from independent sanitized snapshots, compares them with actual Python controller bodies/statuses captured through a temporary SQLite index, and exercises test-only workers through the real `ozma-capability` host at negotiated ABI 1.6. Mutation routes are rejected before worker dispatch without effects. The Unix process test spawns only the crate's test-only `ozma-shadow-unix-worker` binary against a private temporary-directory socket and signed temporary manifest.

**Is not:**

- A production worker, deployed controller integration, provider/receiver adapter, `R-media.impl`, or media I/O implementation. The test-only `ozma-shadow-unix-worker` binary is attached only to a disposable Host. The Unix tests exercise the production Rust HTTP router as a library with synthetic loopback connection metadata.
- An external SDK worker or production host-worker interoperability claim. The shadow tests exercise a test-only in-process worker and a test-only Rust Unix-process worker through the real `ozma-capability::host::Host` with negotiated contract minor 6 in a temporary directory; they do not exercise the pinned SDK Python worker, a real controller host, provider/receiver I/O, or peer credentials beyond the local test socket path.
- Evidence of live Jellyfin, Seerr, Radarr, Kodi, Home Assistant, controller, or network traffic. No external provider is contacted.
- A contract cutover, the plan's live shadow-read window, rollback, G-core, B1 handoff, or K-media sign-off. The local offline shadow qualification here is not a recorded live-traffic shadow-read gate. The generated media manifest/provenance and the root workspace `Cargo.toml`/`Cargo.lock` are not modified by this harness.
- A replacement for full JSON Schema validation; it models the revision-9 credential fields and playback request boundaries relevant to these vectors.

The repository's generated capability artifacts are **not** refreshed by this harness. In this checkout the authoritative M0 source has `credential_context`, while the copied `capabilities/media/fixtures/m0/rust-wire-parity.json` is still the older 3-vector copy. Tests read the authoritative source and fail closed if a future refreshed copy drifts from it.

## Reproduce

From the repository root (`/applications/data/projects/ozmadev/ozma-integration-20261218`):

```sh
cargo test --locked --manifest-path ozma-media-parity/Cargo.toml
```

No crate-local `.cargo/config.toml` or vendored crate tree is used. `ozma-media-parity/Cargo.lock` uses standard crates.io registry entries, like `ozma-media-native`; `ozma-capability` (and its local SDK candidate path dependencies) are local path packages. Cargo resolves/builds from the existing local cache without fetching network content. The equivalent explicit offline invocation is:

```sh
cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml
```

The harness depends on the sibling production crate via:

```toml
[dependencies]
ozma-capability = { path = "../ozma-capability" }
```

The same locked crate set is used by the library tests and the test-only `ozma-shadow-unix-worker` binary (`src/bin/shadow_unix_worker.rs`). `ozma-capability` resolves its `workspace = true` dependencies from the repository root workspace as usual. This harness does not change root dependency versions or lockfiles. Keep the harness under the repository checkout so its required `../ozma-capability`, `../docs/...`, and `../controller/...` relative paths resolve; no sibling `../ozma-sdk-coherence` checkout is required by the default run.

The full optional external SDK parity check is explicitly selected only by environment:

```sh
OZMA_SDK_COHERENCE=/path/to/ozma-sdk-coherence \
  cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml --test external_sdk_parity
```

When `OZMA_SDK_COHERENCE` is unset, that optional test emits a note and does not read any external path. When it is set, missing/malformed files or content differences fail the test instead of skipping it. Required default cases never skip: missing/drifted vendored credential context or excerpt provenance is a hard failure.

Optional focused runs (from the repository root or inside `ozma-media-parity/`):

```sh
cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml --test production_edge_parity
cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml --test m0_credential_parity
cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml --test abi16_draft
cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml --test negative_mutations
cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml --test wire_json_fidelity
cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml --test playback_lifecycle
cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml --test owner_trace_diff
cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml --test shadow_read_qualification
cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml --test shadow_unix_process
cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml --test shadow_unix_process controller_edge
cargo build --locked --offline --manifest-path ozma-media-parity/Cargo.toml --bin ozma-shadow-unix-worker
cargo test --locked --offline --manifest-path ozma-media-parity/Cargo.toml --test external_sdk_parity
cargo clippy --locked --offline --manifest-path ozma-media-parity/Cargo.toml --all-targets -- -D warnings
cargo fmt --manifest-path ozma-media-parity/Cargo.toml --check
```

The differential tests launch local Python 3 scripts (`PYTHON` overrides `python3`):

```sh
cd ozma-media-parity
python3 scripts/playback_reference_trace.py fixtures/playback-lifecycle-trace.json
python3 scripts/owner_reference_trace.py ../docs/media-migration/i5-readiness-vectors.json
python3 scripts/shadow_controller_capture.py
python3 scripts/shadow_controller_capture.py --output fixtures/shadow-read-observations.json
python3 scripts/shadow_controller_capture.py --reference-read < /path/to/spec.json
```

`scripts/playback_reference_trace.py` imports `controller.media_playback`; `scripts/owner_reference_trace.py` imports `controller.media_owner_trace`; `scripts/shadow_controller_capture.py` imports `controller.api` and the real media index/playback modules. All three use only local, in-memory or temporary-directory state, synthetic fixtures and an injected deterministic playback clock; the shadow capture strips `OZMA_MEDIA_*`/`OZMA_JELLYFIN_*` environment inputs, uses an ephemeral JWT key and a temporary SQLite index, never emits JWT or lease tokens, and never starts a controller or contacts any endpoint. Its output normalizes opaque session IDs to stable aliases. The `--output` form regenerates the checked-in sanitized fixture; `cargo test` separately runs the live capture and compares it to the Rust projection. The `--reference-read` form is a disposable, stdin-driven mode for fallback tests: it builds fresh synthetic state (active playback or provider-progress scenario) in a private temporary directory for one of the three shadow GET routes only, rejects any other method/path, applies explicit synthetic reference-state changes before reading (`save_progress`, `revoke_grant`), asserts no non-GET request occurs during the read, records `temporary_workspace_removed: true` only after the temporary directory is gone, and returns strict JSON without tokens.

Observed on Linux on 2026-12-24 with the Ozma virtual environment first on `PATH`, `CARGO_BUILD_JOBS=2` and `OZMA_SDK_COHERENCE` set: `cargo test --locked --offline` passed **44 tests**, including all eight Unix-process tests and the external SDK check, with 0 doc-tests. The production HTTP router matched all 52 original GET observations across eight snapshots and 35 fresh browse comparisons, refused the original 25 mutations and four browse mutations, and passed the credential, isolation, live SQLite authorization and disconnect checks below. `cargo clippy --locked --offline --all-targets -- -D warnings` passed from this crate.

## Inputs and provenance

The default run reads no file from `../ozma-sdk-coherence`. Required SDK data is the existing sanitized vendored `credential_context` in the production crate plus one small excerpt file in this harness (credential/httpContext schema fragments, the route credential declaration, and the `## Revision 9` prose section), all with source-commit and file-hash provenance. Full external SDK parity is checked only when `OZMA_SDK_COHERENCE` is set.

| Input | Source / provenance | SHA-256 |
|---|---|---|
| Authoritative M0 fixture (`../docs/media-migration/m0/fixtures/rust-wire-parity.json`) | repository sanitized M0 capture | `ea23e6a3d0ee7f5066fe5f6e913487c56ec2833e92bf94e9cccfed43a976c404` |
| Stale generated copy checked for drift only (`../capabilities/media/fixtures/m0/rust-wire-parity.json`) | repository generated/copied fixture | `5771328c04e682f7a024d27b96f734d80368e40d8b28aec977f508afe8a78907` |
| Vendored SDK credential context (`../ozma-capability/tests/fixtures/sdk-capability-wire-revision9.json`) | sanitized `revision_9.credential_context`; attribution records `ozma-sdk-coherence` commit `1a6d8b17a5648444d4183239435e6ebd10055fe8`, golden SHA-256 `bf99aa9e2f8850806089f8a15e8022b8519d1b718bf1469b30082a2163e86d77`, prose SHA-256 `f7870041cf6d5fb09bd0ee3ad62663f35ef10ded4f6b2673741876589f4c3566`, pinned gitlink `549db9beb5949d2d99e502ddca838de88d7c43fd`; constants are asserted by tests | `216e324f7d1aabd1c9d6c24af929e366cbc437bd0588d012c1f39dd0c0bb83af` |
| Local minimal SDK excerpts (`fixtures/sdk-capability-revision9-excerpts.json`) | verbatim excerpts with provenance: wire schema SHA-256 `66f37abe354c8aa2dbfb577bc90024c0b7163d6a20568a1039a4eb10bc14b2b4`, capability schema SHA-256 `4341ca2fd1e6e675183577be884cbe64f77e72f0866c4caa3672f2d0f2559d33`, prose SHA-256 `f7870041cf6d5fb09bd0ee3ad62663f35ef10ded4f6b2673741876589f4c3566`, same source commit; provenance is validated by `src/sdk.rs` and tests | `2ecf05b0f2afc06cb0bcbcb7ea4637d5967c8bc104c5200d2e95103bc198c202` |
| I5 readiness vectors (`../docs/media-migration/i5-readiness-vectors.json`) | repository reference fixture; read directly, not copied | `741fafa02588be6f79161df77ce0923e4d8ae8a27426756ba6db60fc1afe014a` |
| Local playback trace (`fixtures/playback-lifecycle-trace.json`) | new local sanitized trace fixture for `controller/media_playback.py` | `20d0b2d54dd4916543e72b522339b190ed74d7dfea305d35b8ebaf686741cfc3` |
| Shadow paired GET observations (`fixtures/shadow-read-observations.json`) | captured locally from `scripts/shadow_controller_capture.py` using the existing Python controller and a temporary SQLite index; synthetic fixture data only; `provenance.source_sha256` records observed controller source hashes for provenance only and is never compared against current `api.py` lines (behavior is compared separately) | `f645062109803dfa999849fbf0b86c97868dc7b83082d8634f555c3a450265fd` |
| Shadow negative fixtures (`fixtures/shadow-negative-fixtures.json`) | deterministic local negative snapshot mutations, request denials and read-only mutation-route matrix | `0bd74c04d1e62738727af22bd203cae6ceab4f3e72fb33da7ec1af4ba9ac9c30` |

When explicitly selected with `OZMA_SDK_COHERENCE=<root>`, `tests/external_sdk_parity.rs` reads `<root>/conformance/golden/capability-wire-v1.json` (`revision_9.credential_context`), `<root>/spec/schemas/core/capability-wire-v1.schema.json`, `<root>/spec/schemas/core/controller-capability-v1.schema.json`, and `<root>/spec/prose/core/controller-capability.md`, then requires exact equality with the vendored credential context and local verbatim excerpts. The sibling path is never used implicitly.

`ozma-media-parity/Cargo.lock` locks registry packages resolved from the local Cargo cache (standard `registry+https://github.com/rust-lang/crates.io-index` entries) plus the local path packages `ozma-capability` and its SDK-candidate dependencies under `../vendor/ozma-sdk-candidate/`. No external provider or network artifact is used.

## What the tests cover

### `tests/production_edge_parity.rs`

Imports the real production crate (`ozma_capability::edge_rules::edge_credentials`, `edge_credential`, `protocol::check_context_at`, `manifest::Route`, `context::{Credential, HttpContext, log_view}`) and does not reimplement the edge under test.

- Routes **all 12 M0 ordered credential vectors** through the production edge and compares production credential JSON, field order/values, forwarded headers, forwarded query, and ABI 1.2 compatibility `edge_credential` result with the sanitized M0 expectations and the independent model.
- Calls production `check_context_at` on every resulting M0 context: accepts at negotiated minor 6, rejects with `invalid_request` at minor 5; production `HttpContext::for_minor(5)` strips `credentials` and passes at 5, while re-checking that stripped context at 6 rejects multi-source singular-only input.
- Compares production and independent redaction (`context::log_view` vs `log_view_value`) for every M0 vector and checks no sanitized secret value appears in the log view.
- Maps production credentials into the modeled legacy direct-stream decision and requires the exact expected 206/401 M0 outcome for all 12 cases.
- Routes all five SDK revision-9 edge cases through production `edge_credentials`; validates production `check_context_at` on `valid_context` at ABI 1.6/1.5 and rejects all six SDK invalid contexts at ABI 1.6 with the expected `invalid_request` fault.
- Checks the no-source SDK case explicitly: with both credential fields omitted, the empty context is valid at both minor 5 and minor 6. This corrected an initial over-broad test assumption without loosening the contract.
- Exercises raw transport repetition through the production edge: duplicate raw headers/query parameters preserve non-credential repetition, first matching header / first non-empty query value per source populates context, all declared occurrences are stripped, empty first header blocks fallback, empty first query value allows the next non-empty duplicate, and malformed bearer schemes count as absent.
- Builds duplicate-source `HttpContext`s from production edge output and requires production `check_context_at` to reject them with `invalid_request`, including identical values.
- Compares production `log_view` with the SDK revision-9 log fixture and independent redaction.

Both the production validator and the independent contract model agree on accept/reject and `invalid_request` fault outcomes for these vectors. Diagnostic message wording may differ between the two implementations; tests assert contract outcomes rather than forcing one implementation's prose onto the other.

### `tests/wire_json_fidelity.rs`

- Reads every P1 vector in the authoritative M0 `vectors` array in exact order:
  - `json-object-key-order`: nested `z` then `a` survives strict parse and re-encode.
  - `integer-beyond-u64`: `1180591620717411303424` stays exact with no decimal/exponent coercion (and the adjacent integer `...425` stays distinct).
  - `nan-rejected-on-wire`: `NaN` (and `Infinity`/`-Infinity`) is rejected before any handler.
- Strict parser rejects duplicate keys, trailing bytes, extra JSON documents, empty input, and oversized number tokens.
- Typed credential records hold `{kind, in, name, value}`, validate shapes, keep the value only for wire evidence, and redact it in `Debug`, `HttpContextRecord::redacted`, and `log_view_value` for both singular and plural fields. Unknown fields and invalid `in` values are rejected.

### `tests/m0_credential_parity.rs`

- Loads the real authoritative M0 fixture with typed records; asserts schema/status/source, exact declared source order, exact 12-vector order and uniqueness, aliases, expected 206/401 statuses, expected legacy decisions, normalized `Range`/`PlaySessionId` forwarding, and non-empty requirements.
- Replays all 12 vectors through the independent ABI 1.6 edge model:
  - every present credential source appears in declared order;
  - `context.credential` equals the first entry and `context.credentials` keeps the full ordered list;
  - all declared credential headers/query parameters are stripped while non-credential data (`Range`, `PlaySessionId`) remains intact;
  - ABI 1.5 contexts omit the additive `credentials` field and keep only the singular compatibility entry;
  - ABI 1.6 validation succeeds and ABI 1.5 validation rejects the field;
  - the modeled legacy direct-stream decision matches each expected 206/401 outcome;
  - log views redact every singular/plural value while retaining kind/in/name/order and forwarded non-secret data.
- Exercises duplicate **raw transport inputs** separately from `context.credentials`:
  - repeated raw `X-Emby-Token`, `Authorization`, `api_key`, and non-credential headers/query parameters are preserved in arrival order through the raw request;
  - the edge contributes only the first matching header value or first non-empty query value per declared source, strips every occurrence of declared sources, and preserves duplicates of unrelated headers/query parameters;
  - the resulting `context.credentials` has no duplicate source. Duplicate sources in `context.credentials` are rejected by `validate_context`, even when the duplicate values are identical. This matches SDK draft revision 9: *"The array ... contains no duplicate source"*.
  - A malformed bearer scheme counts as absent and is stripped; an empty first header counts as absent and does not fall through to a later duplicate; an empty first query value is skipped in favor of the first non-empty duplicate (matching the Python SDK edge).
- Checks the failure vectors are not weakened or dropped: denied cases remain non-fallback/non-precedence decisions, fallback/ticket-priority cases remain 206, and header-source-order remains 401.

### `tests/abi16_draft.rs`

- Validates the existing vendored `ozma-capability` revision-9 credential context (source-commit/vector/prose attribution asserted) has `with_credentials = 6`, `without_credentials = 5`, and `abi16_features` returns `["http context credentials"]` only when `credentials` is present.
- Replays all five SDK revision-9 edge cases (including absent middle source, single source, no source) through the independent edge model, checking credential order, sanitized headers/query, and context shape.
- Validates `valid_context` at minor 6 and rejects it at minor 5; ABI 1.5 stripping removes `credentials`.
- Rejects all six SDK revision-9 invalid contexts before a handler: reordered sources, duplicate source, undeclared source, wrong kind, singular compatibility field not equal to first array entry, and a multi-source route with only singular credential at ABI 1.6.
- Verifies the revision-9 log fixture redacts all three sanitized secret values in both singular and plural fields while preserving order and metadata.
- Checks the local minimal verbatim excerpts (`credential` required fields/pattern bounds, `credentials` 1..4 items with ABI 1.6 description, capability credential declaration 1..4 sources and bearer-only scheme, and the `## Revision 9` prose section) and asserts their recorded commit/file-hash provenance constants.
- Confirms all 12 M0 ordered credential vectors fit the SDK revision-9 direct-stream route declaration at ABI 1.6 and fail at ABI 1.5.

### `tests/external_sdk_parity.rs`

- Explicitly gated on `OZMA_SDK_COHERENCE`: when unset, the test prints that the optional external check was not selected and returns; when set, missing/invalid files fail closed.
- Compares the external SDK golden `revision_9.credential_context`, wire schema excerpts, capability credential declaration, and `## Revision 9` prose directly against the vendored credential context and local verbatim excerpts. No default required case depends on this path.

### `tests/negative_mutations.rs`

Explicit mutation tests verify fail-closed behavior for:

- swapped credential order, duplicate same-value source, duplicate different-value source, undeclared source, wrong kind, singular-first mismatch, missing singular, empty list, over-limit list, malformed value/kind;
- ABI 1.5 context carrying `credentials`, multi-source ABI 1.6 context with only singular credential, and correct ABI 1.5 stripping;
- mutated M0 vectors: reordered credentials, duplicate source, wrong kind, undeclared source, wrong log marker, credential header/query left in forwarded expectation, and mutated expected status;
- mutated route declarations (bad kind, empty/duplicate/over-limit/bearer-in-query source lists) rejected before extraction and at context validation;
- mutated P1 expectations: key order sorted differently, float/exponent spelling of the big integer, NaN replaced with valid JSON, and redaction mutation checks that secret values disappear while non-secret fields/order remain.

### `tests/playback_lifecycle.rs`

- Runs `fixtures/playback-lifecycle-trace.json` through both the Rust `PlaybackOwnerRegistry` model and `scripts/playback_reference_trace.py` (which imports the real `controller/media_playback.py` with an injected clock).
- Compares normalized outputs for six cases:
  1. sequence/seek/heartbeat/terminal/reopen lifecycle, including stale/duplicate sequence 409s, closed/lost release, stale old-session events, stale generation, new session generation;
  2. all four terminal releases (`ended`, `failed`, `closed`, `lost`);
  3. non-heartbeat expiry at 60s, heartbeat renewal, and eventual expiry across reads/events;
  4. wrong token/generation/viewer/missing session plus strict field validation failures (booleans, strings, negatives, fractions, floats for integer fields, invalid event, wrong types, missing fields, invalid identifiers);
  5. capacity exhaustion and owner conflict;
  6. conditional invalidation fencing (wrong token/generation does not invalidate; valid invalidation releases the slot; old session stays fenced).
- Typed playback request/response records (`parse_playback_open_request`, `parse_playback_event_request`) enforce exact keys, duplicate-key rejection, strict integer/type rejection, and field-name error messages matching `controller/api.py`'s strict JSON boundary; `Debug` redacts lease tokens; observed/event responses never include the lease token.
- Secret-boundary checks: wrong token errors do not echo the token, and observed state JSON contains no token.

### `tests/shadow_read_qualification.rs`

Offline, read-only shadow qualification for the three media GET routes. It is not `R-media.impl` and installs no production route, listener, registration or signal handler.

- Defines a **test-only worker** implementing `ozma_capability::Capability`, declared with only three authenticated read routes: `GET /api/v1/media/continue-watching`, `GET /api/v1/media/playback` and `GET /api/v1/media/progress`. It is attached with `Host::attach_in_process` to a real `ozma_capability::host::Host` using a locally signed test manifest for contract ABI **1.6** (`HostConfig` core minor 6, manifest minor 6, worker negotiating minor 6). Tests assert the negotiated minor is `Some(6)` and that a 1.5 core refuses the 1.6 manifest as `not served by core 1.5`.
- Projects all three read responses from an **independent sanitized snapshot** (`src/shadow.rs`): viewer binding, synthetic fresh catalog identity plus sanitized provider observation/UserData/RunTimeTicks, delivery offers/evidence, offer grants, persisted progress and sanitized playback session state. `project_continue_watching` applies the Python filtering/order/limit and grant/catalog checks; `project_playback` applies authenticated named-JWT viewer binding, query validation, session lookup, offer/grant/evidence/offer-binding revalidation, expiry and invalidation; `project_progress` applies the progress-specific binding failure, last-repeated query value plus whitespace trim/1..256 bounds, scoped native progress lookup and fresh Jellyfin provider progress projection (10,000-tick millisecond conversion, position clamp to duration, played/empty-tick semantics, zero/negative/stale/wrong-work hiding). Like the Python progress GET, its successful 200 response has no `Cache-Control` header. It never reads an expected response body and does not echo observations.
- The Python capture (`scripts/shadow_controller_capture.py`) exercises the existing FastAPI controller with a fresh temporary SQLite media index per scenario and an ephemeral JWT keypair. It captures **eight paired scenarios** with **52 observations**:
  1. active continue-watching (filters expired, revoked, stale-revision, no-grant, watched and zero-position entries; orders newest first) and an active paused playback session; allowed read/admin, unauthenticated 401, write-only scope 403, wrong bound user 403, missing/empty/duplicate/control-character query 422 and unknown session 404;
  2. provider progress and viewer scope: native progress plus fresh Jellyfin UserData projection, played/empty-tick/min-clamped/negative/zero/stale/missing-UserData/wrong-work cases, another viewer's native progress and provider item visible only in that other scope (current viewer gets null), whitespace-trimmed and duplicate last-value query semantics, allowed read/admin, unauthenticated 401, write-only scope 403, progress-specific wrong-user 403, missing/empty/whitespace/overlong query 422 and unknown work 200 nulls;
  3. revoked grant (continue-watching empty, playback 404);
  4. expired grant (continue-watching empty, playback 404);
  5. stale grant replacement (continue-watching still authorized while the session grant id is stale 409);
  6. stale offer revision (continue-watching refreshes to the new offer while the session offer binding is stale 409);
  7. expired 60-second owner lease via the deterministic registry clock (playback 409, persisted grant/catalog stay active);
  8. process restart with fresh `AppState`/registry on the same temporary SQLite index (old session 404, persisted continue-watching progress still 200).
- Compares the Rust host/worker projected status, cache-control (`no-store` on successful continue-watching/playback responses, absent on progress 200 and Python HTTP errors) and exact body value plus serialized key order against both the checked-in captured observations and a **live** Python capture run at test time. Fixture capture/observation files contain no JWT, lease token, token digest, real data or provider credentials; opaque generated session IDs are normalized to aliases in both snapshot and observations.
- The live Python run and checked-in fixture validate strict JSON and provenance shape. Source hashes in `provenance.source_sha256` are provenance only: checked-in behavioral comparison never compares them to current `controller/api.py` lines, so unrelated controller line edits cannot fail it; the live capture test compares current controller behavior separately. A dedicated test mutates the recorded `api.py` hash and confirms host projection still matches captured observations. No external SDK checkout is read by these tests.
- Negative cross-viewer and failure-state test injects another viewer's native progress, same-id provider item and provider-only item into a valid snapshot; the current bound viewer sees only its own values, the other viewer's work/provider item returns null through direct projection and the real in-process host, a wrong bound viewer gets progress-specific 403 without leaking data, and malformed provider observation state fails closed to 503.
- Deterministic negatives (`fixtures/shadow-negative-fixtures.json`): 22 valid-snapshot projection cases (revoked/expired/stale grants, stale offer binding, expired/invalidated/missing/other-viewer sessions, stale catalog/freshness, stale evidence, missing playback permission, revision mismatch, watched/zero progress, request denials) and 14 malformed-snapshot rejections (duplicate session/offer/catalog keys, invalid state/generation/fingerprints/grant window/permissions/progress/evidence/readiness/freshness). Malformed snapshots fail closed with 503 rather than a fabricated 200.
- Rejects **25 mutation routes** (POST/PUT/PATCH/DELETE on the three GET paths, playback open/event, legacy play/control/watchlist/HLS/offer content-ticket/play/HLS and receiver play/control) at `Host::route_owner` and `Host::http` with `NotFound`/`MethodNotAllowed`; the worker handler is never invoked and its snapshot/effect counters stay unchanged. The serving manifest inspection confirms only GET/read/authenticated routes exist.

Exact limits of the shadow harness:

- Test-only in-process and temporary-directory Unix-process workers; no production worker implementation, production registration, provider I/O, or `R-media.impl`. HTTP/Axum coverage is confined to the Unix suite below.
- Only the three GET read paths are modeled. The snapshot projection is a point-in-time read model, not a simulation of Python write/invalidation side effects across requests; the mutation route matrix only proves read-only rejection here. Worker failure after disconnect/fencing falls back to fresh disposable Python reference reads with their own temporary SQLite state; it never clones a checked-in answer, replays dispatch to the dead/fenced worker, restarts the worker, contacts a mutation route, or executes any mutation on failure. Changed reference state (watched progress, revoked playback grant, changed native playback progress) is reflected by those live reads, and each read's private temporary directory is strictly removed.
- Snapshot state includes work/edition identity already projected from the temporary media index. Placement-job authorization is not modeled (placement-prefixed offers fail closed), and this is not full JSON-Schema validation of every media/controller contract.
- Python capture is local `TestClient` against temporary SQLite with synthetic values and an ephemeral test key; no live controller, provider, receiver, network, real user data or real credentials are used. It does not qualify a live shadow-read window, rollback, G-core, B1, K-media or cutover.

### Disposable progress POST (`src/shadow/sqlite/progress_write_test.rs`)

Run `cargo test --locked --offline --lib native_progress_writes` from this crate with the controller Python environment on `PATH`. This Unix library test compiles its writer under `#[cfg(test)]`. The shadow worker stays read-only, and its mutation refusals still apply. No route or capability is registered.

`scripts/progress_write_fixture.py` creates a private `MediaIndex`, backs it up **before** requests, then calls the actual FastAPI `POST /api/v1/media/progress` with fixture JWTs. Rust receives the pristine SQLite image over stdout and creates its own exclusive file in a new private directory. Neither side accepts a database path or request corpus from the caller. After every request the test compares status, JSON and all progress rows after reopening the Rust database, including another viewer and another edition. The shared per-request clock makes `updated_at` comparable exactly.

The corpus covers write/admin scope and viewer binding, malformed identities and timing fields, direct grant selection, stale catalog revisions, ready HLS sessions pinned to a grant and offer, insert/update, the 90% watched threshold, and reset. The direct comparison consumes auth descriptors and uses the existing SQLite authorization adapter for synthetic Jellyfin movies. The test uses canonical offer payloads and one Rust transaction per write. Arbitrary JSON numbers, production HTTP dispatch and placement grants remain outside this corpus.

Related isolated tests run with the normal crate suite:

- [Authenticated dispatch](../docs/media-migration/progress-dispatch.md) repeats the corpus through Axum, JWT verification and an in-process Host. Selected progress and playback operations also cross loopback HTTP and a Unix socket with four durable storage leases.
- [Transaction recovery](../docs/media-migration/progress-recovery.md) exercises grant races, deferred commit failure and process death with rollback journals and WAL.
- [Playback writes](../docs/media-migration/playback-writes.md) race acquisitions, mutate existing leases and compare the reopened database after each event.
- [HLS jobs](../docs/media-migration/hls-jobs.md) exercise bounded preparation and recovery after publisher death. The tests admit two simultaneous FFmpeg fixtures to bound CPU demand independently of each queue's own limits.
- [Receiver controls](../docs/media-migration/receiver-execution.md) use the synthetic registry and a loopback Kodi peer.
- [Jellyfin delivery](../docs/media-migration/jellyfin-reads.md) checks SQLite credentials, current catalog grants and byte ranges.
- [Provider sync](../docs/media-migration/provider-sync.md) compares full and incremental inbound catalog scans against Python on loopback. Native progress remains local.
- [HLS delivery](../docs/media-migration/hls-delivery.md) reads a synthetic FFmpeg package and stops on revocation between blocks.

### `tests/shadow_unix_process.rs`

Real Unix process-boundary variant of the shadow qualification. The disposable Unix host uses `ozma_controller::legacy::media_abi16_descriptor()` for ABI 1.6. The in-process compatibility tests retain their separate minimal descriptors. No worker is registered on a production host.

- Writes a signed test manifest and synthetic read-only snapshot **only under a private temporary directory** and spawns the crate-local test-only `ozma-shadow-unix-worker` binary. The worker loads the temporary manifest/snapshot, uses `ozma_capability::client::CapabilityRuntime::connect_unix` to connect to the temporary host socket, and exits when the host closes the connection. No production route, registration, controller, provider or real service is touched.
- Verifies negotiated ABI 1.6 (`negotiated_minor == Some(6)`), a four-route GET/read/authenticated serving manifest, and all 52 original Python-reference observations across the eight scenarios through the real Unix host-worker boundary. Browse comparisons run separately against the mixed library.
- Verifies all 25 mutation routes are refused at route lookup/HTTP dispatch with no worker dispatch or file/snapshot changes.
- Abruptly kills the worker process, observes the host `connection_closed` signal, verifies subsequent GETs return unavailable and fall back to actual disposable Python reference reads (`scripts/shadow_controller_capture.py --reference-read` over stdin, fresh private temporary SQLite state, GET-only) without replay, restart, or effects. The baseline reads (including progress) match the captured fixtures semantically; changed fresh reference state (marking `fx-b` watched changes continue-watching ordering/filtering, revoking `grant:fixture:fx-a` turns the playback read into 404, and saving 6,000 ms native progress changes the progress read from 4,200 ms) is respected rather than cloning the checked-in observation. Mutation routes remain refused and every reference read reports exactly one GET and zero mutation requests. Separately fences an in-flight delayed read, verifies `fence_generation` returns the outstanding request id and the read resolves `uncertain`, the worker exits on connection close, and retries fall back to disposable Python reference reads (including a changed-progress retry) without replay or a second dispatch.
- Strict teardown waits for the test-only worker process, aborts the temporary socket listener, removes the temporary socket/manifest/snapshot/log directory, and asserts the temporary path and socket are gone. Every disposable Python reference read also waits for its child process and exits only after its private temporary SQLite/app-state workspace is removed (`temporary_workspace_removed: true`). Temporary worker files are unchanged across read/failure checks.

#### Native SQLite progress (`tests/shadow_unix/index.rs`)

`cargo test --locked --offline --test shadow_unix_process native_progress_index` runs `scripts/shadow_controller_capture.py --progress-index`. Python creates a private temporary directory and an actual `MediaIndex`, seeds two synthetic viewers, and keeps a writer connection open. Only the test parent receives FastAPI observations. The worker gets the sanitized snapshot with **empty native progress**, the private working directory and the fixture file's device/inode at launch. No request supplies a path, scope or database configuration to the reader.

`src/shadow/sqlite.rs` opens only `progress.sqlite` read-only with no symlink following, requires existing WAL/SHM files and uses a fresh query-only transaction for the table layout check and exact bound scope/work/edition lookup. The test compares full current GET responses (including timestamps) before and after a Python save and on both sides of a pending writer commit. It checks unchanged database and WAL bytes across reads, missing and symlinked files, malformed schema, wrong viewers and missing editions. Storage errors return a generic 503 without snapshot fallback. This failure policy is local to qualification.

#### SQLite continue-watching (`tests/shadow_unix/edge.rs`)

`cargo test --locked --offline --test shadow_unix_process sqlite_continue_watching` runs `scripts/shadow_controller_capture.py --continue-index`. Authenticated Axum GETs reach the Unix worker with an empty snapshot progress list. The same pinned `progress.sqlite` adapter checks the schema and streams the bound viewer's unfinished rows in a fresh read-only transaction. It orders by `updated_at` descending, then work and edition ascending. Each eligible edition contributes one entry even when multiple offers qualify. The fixed 20-item limit applies after catalog and grant checks.

The test compares status, cache policy and ordered JSON including exact timestamps with fresh FastAPI GETs against the same private Python `MediaIndex`. Cases cover tied editions, watched and zero positions, stale revisions, missing, expired and revoked grants, another viewer's same edition, wrong-user denial and ignored scope/path/limit parameters. A Python save reorders the list. A pending two-edition update remains invisible to both readers until commit, then both editions disappear together. Missing storage and a broken schema return 503. The test checks database and WAL bytes across reads.

#### Live MediaIndex authorization (`src/shadow/sqlite/authorization.rs`)

Run `cargo test --locked --offline --test shadow_unix_process sqlite_` for the Axum/Unix comparisons. In `--continue-index`, `--playback-registry` and `--local-index`, Python passes the viewer binding, zero snapshot time and **empty catalog, offers, grants, progress and sessions**. Rust reads the private Python-created `progress.sqlite` afresh, checks SQLite integrity and table keys, binds the exact viewer scope and decodes `provider_media_items`, `media_delivery_offers` and `media_offer_grants`. It checks payload identity against row keys, hashes the stored offer, reads the current catalog revision and freshness, and uses the system wall clock for permissions, validity and revocation. Missing or replaced files and malformed storage fail closed. There is no fallback to launch grants.

Continue Watching reads native progress and authorization in the same transaction and checks `data_version` for concurrent commits. Python and Rust see the prior grant during a pending revocation, hide the edition after commit, restore it with a replacement grant, and hide a stale catalog revision. Within the supported ready-offer formats, this listing uses catalog identity, revision and active grants; Jellyfin playback additionally checks the five-minute offer/readback evidence window. The tests compare malformed permissions and broken progress schema separately.

The reader supports synthetic Jellyfin movies with numeric TMDB IDs, URL-safe item IDs and destination readback evidence, plus the local scan records described below. It loads the viewer's fixture rows in memory. Unsupported data may fail the whole read. Clock comparisons use millisecond precision. The separate native `/progress` test still uses launch observations for provider progress. Snapshot-only modes remain independent. All SQLite tests assume a trusted launcher and private synthetic workspace; they do not support arbitrary files, hostile concurrent filesystem changes, migrations or production databases. SQLite may coordinate readers through shared-memory locks. The tests check database and WAL contents, not an absence of shared-memory activity or production concurrency performance.

#### Provider-free local library in a mixed catalog

`cargo test --locked --offline --test shadow_unix_process sqlite_local_library` requires `ffmpeg` and `ffprobe` on PATH. Python generates a temporary video with audio and subtitles, runs `controller.media_library.register_local_library` for two scopes, and adds a Jellyfin fixture to the same `MediaIndex`. The worker reads unreviewed `ozma-local` movies without metadata overrides or external IDs. It reproduces the scanner's SHA-256 item key from the decimal root index, NUL and UTF-8 relative path, derives `asset:ozma-local:<key>` and `ozma-local:<key>`, and checks the source rendition, readback reference, content digest, stream indices and matching video facts. Local observations can outlive the Jellyfin five-minute window; grant expiry, revocation, freshness and revision checks still apply. Rust checks the stored destination digest format only. It has no configured roots and never opens media files. Source changes become visible on index publication.

The test compares all three authenticated GETs through one Axum/Unix worker with FastAPI before and after changes. A spoofed scope cannot select another viewer's progress or grants. Revocation removes only the local entry from continue-watching and returns playback 404. Native progress remains readable by its viewer across revocation and same-path replacement. A rescan with changed bytes preserves asset identity; the old revision with the current grant returns 409 and the replacement session returns 200. Separate Rust-only checks require 503 for mismatched root, content or evidence item, missing path digest and unsupported evidence kind on both authorization-dependent reads. These conservative failures are outside the FastAPI equivalence claim.

#### SQLite catalog browse (`src/shadow/sqlite/browse.rs`)

Run `cargo test --locked --offline --test shadow_unix_process sqlite_local_library` with the same Python and FFmpeg prerequisites. The fourth Unix route reads the bound viewer's `media_scope_revisions` and `provider_media_items` together in the pinned read-only transaction. Like FastAPI, browse requires a bound user with read or admin scope and lists catalog records independently of playback grants. No JSON grant, offer or catalog item supplies authorization or results. A forged `principal_scope` is ignored. Missing index, unsupported selected rows and malformed storage return a generic 503.

The test compares FastAPI responses including ordered metadata, identities, revision, timestamps, cache policy and errors. It exchanges actual cursors in both directions through Axum and checks byte equality, equal titles across and within providers, a same-ID collision and private item in a second scope, wrong-user denial, filter changes, repeated parameters, invalid limits and stale flags, local grant revocation, rescan, an empty page and a stale Jellyfin record. Separate checks cover credential and mutation denials, unsupported queries, a bad local path binding, metadata overrides and snapshot-only refusal. Database and WAL bytes are checked across worker reads.

SQL seeks after the last returned `(title_key COLLATE NOCASE, provider, provider_item_id)` and fetches one extra row to detect continuation. `limit` defaults to 50 (signed decimal i64 input, range 1–100). `include_stale` accepts case-insensitive true/false. Recognized filters use the last value. The worker reads the private fixture's 32-byte hex `media_index_meta.cursor_secret` in the same transaction. Version 1 cursors use Python's sorted compact ASCII JSON and HMAC-SHA256, with unpadded URL-safe base64. They expose the position and filters to the reader. Malformed, incorrectly signed, foreign-scope or mismatched filter/limit cursors return 400. A changed scope revision returns 409; restart from the first page. Input is limited to 8192 bytes; parity covers controller-issued tokens, excluding Python's permissive decoding of noncanonical base64 and unusual JSON types.

Axum rejects the entire encoded query above 8192 characters with 414 before dispatch, so a cursor must fit alongside the other parameters. Unknown parameters, other providers and non-movie filters return harness-specific 422 responses. Selected rows must be fresh or stale unreviewed movies with empty overrides, RFC3339 observation times and the local scan shape above or a URL-safe Jellyfin ID with a single numeric `tmdb` string. Jellyfin references require a matching `Id` and may contain positive `RunTimeTicks` and `UserData` with boolean `Played` and optional nonnegative `PlaybackPositionTicks`. Both tick values must fit signed 64-bit integers. Other reference fields are rejected. These restrictions and the shared adapter's progress-schema requirement limit parity to the private fixtures. Browse has no Python fallback on disconnect.

#### SQLite playback owner (`tests/shadow_unix/edge.rs`)

`cargo test --locked --offline --test shadow_unix_process sqlite_playback_registry` launches `scripts/shadow_controller_capture.py --playback-registry`. Python creates a disposable `SqlitePlaybackOwnerRegistry` alongside the MediaIndex. Authenticated Axum GETs reach the Unix worker, which requires both pinned databases and opens `playback.sqlite` using the progress adapter's read-only protections. Each owner transaction checks the version, table layouts, boot identity and generation before looking up the exact session, viewer scope and user. Rust compares all eight serialized offer fields (including source revision) and requires the selected active grant ID. Lease expiry uses the fixture's fixed monotonic time of 1100 seconds and synthetic boot UUID. Only the digest type and length are checked in SQL.

Before returning a successful playback read, Rust repeats the lookup with fresh transactions and checks the original MediaIndex connection's `data_version`. Any intervening index commit can conservatively deny the read, including an unrelated update. A private Unix socket synchronizes a Python revocation between selection and recheck. FastAPI repeats the race by committing immediately before its real `offer_grant_is_active` call; both return 403. Tests also cover missing permission, expired and revoked grants despite another viewer's same-ID grant, replacement grant and offer, stale catalog and evidence, malformed grant and offer JSON, and a substituted index inode. These are point-in-time checks across separate WAL databases; they provide no atomic cross-database snapshot or guarantee after the final check.

Rust reads before the FastAPI GET so Python's expiry and invalidation writes cannot supply the result. The test compares status, cache control and JSON for heartbeat renewal, exact deadline expiry, wrong viewer and cross-viewer rows, stale grant and revision, closed and replaced sessions, opening and updated state, and malformed state and binding. While a Python writer holds `BEGIN IMMEDIATE`, Rust must still return the preceding committed GET; Python's own GET requires a writer lock, so the next reference GET runs after commit. Checks cover unchanged database and WAL bytes per Rust read, missing storage, credential echoes and marker-only worker logs. The worker never writes expiry or invalidation and has no fallback to snapshot sessions in this mode. The original snapshot-only tests still run separately.

#### Production HTTP router (`tests/shadow_unix/edge.rs`)

Unix-only dev dependencies include `../ozma-controller`, `../ozma-controller-auth`, `../ozma-controller-keystore`, Axum and Tower. Their transitive dependencies are locked in this standalone workspace. The test sends HTTP requests through `ControllerEdge::router()` with Tower `oneshot`, loopback `ConnectInfo`, production split route classification, an open Rust-process gate, the default legacy error profile and `CoreAuthenticator`. It creates two synthetic users, a fresh JWT key ring and revocation list inside each worker's private directory. The child inherits only the test launch inputs. No TCP listener, TLS, HTTP framing, login endpoint, controller startup, real controller registration or external service is involved.

- The router receives bearer JWTs issued by `CoreAuth` or no token. Compare status, cache control and ordered JSON against the Python observations, including wrong-user denial and isolation of another viewer's native/provider progress. Fixed worker stderr markers distinguish requests that reached the handler from missing-token and write-only denials. Malformed and revoked bearer tokens must also fail before dispatch on every route.
- Send all 25 mutation cases as admin. Only the shadow manifest is admitted. The legacy manifest supplies classification and auth policy; no legacy tail worker is running. These refusals apply to this isolated configuration only: an installed legacy worker could own other methods.
- After killing the active worker and observing connection closure, authenticated requests on all four paths must fail with 503 and missing credentials still yield 401. The Python fallback above is a separate harness exercise; the production router does not run it here.
- Check response header values and bodies for the submitted bearer token, cookie and forged legacy carrier. The worker rejects credential fields, session IDs and forwarded authorization, cookie or legacy carrier headers. Its stderr must contain only the expected dispatch markers during checks. This covers the tested inputs and boundaries; it does not audit production tracing sinks or unrelated credentials.

### `tests/owner_trace_diff.rs`

- Reads the authoritative `../docs/media-migration/i5-readiness-vectors.json` directly; no duplicated I5 fixture is stored in this harness.
- Runs all 13 I5 vectors through the Rust `MediaOwnerTrace` port and `scripts/owner_reference_trace.py` (real `controller/media_owner_trace.py`) and requires identical normalized step results.
- Independently asserts expected `accepted`, `cancelled`, `refused`, `confirmed`, `owner_receipt`, `feedback_bound`, state fields, pending delta consumption, single-use receipts, unchanged state on every refusal, and effect count increments only on valid receipts.
- Adds mutation tests for altered delta payload, wrong owner/generation, invalid confirmed states, replay of a consumed receipt, and boolean/invalid generations.

## ABI 1.6 / duplicate rule reference

The authoritative rule used for this harness is the `## Revision 9` section of `ozma-sdk-coherence` `spec/prose/core/controller-capability.md` (source commit `1a6d8b17a5648444d4183239435e6ebd10055fe8`, lines 2342–2373), stored verbatim as a minimal excerpt with hash provenance and optionally compared against the external checkout when `OZMA_SDK_COHERENCE` is set. It includes:

- `context.credentials` has one to four entries, contains no duplicate source, follows the manifest's source order, and all entries use the declared kind.
- `context.credential` remains equal to the first array entry.
- If no source is present, both fields are omitted.
- ABI 1.0–1.5 connections never carry `credentials`.
- Every declared source is stripped from forwarded headers/query, including absent, malformed-scheme, and unused sources; values are never logged.

Repetition in raw transport inputs is preserved where HTTP permits it (duplicate header lines or query parameters), and the edge's source walk selects the first matching header / first non-empty query value while removing all declared occurrences. A duplicate **source in `context.credentials`** is not valid and is rejected as `invalid_request`; that negative case is covered by both SDK draft vectors, production `check_context_at` tests, and local mutation tests.
