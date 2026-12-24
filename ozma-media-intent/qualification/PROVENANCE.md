# Qualification provenance

This nested crate is standalone (`[workspace]` with its own `Cargo.lock`). It
does not link the parent controller workspace or parent native player crate,
and it does not edit the SDK checkout. It embeds the updated parent media
declarations and the authoritative I5 corpus from `docs/` directly; no local
copy of the I5 vectors is kept.

## Pinned SDK I2 verifier (MIT)

Source: local git checkout `ozma-sdk-coherence`. The capture branch was
`main`; verification requires the pinned commit object and accepts detached
HEAD without requiring a `main` branch.

| Field | Value |
|---|---|
| Upstream repository | `ozma-sdk-coherence` (Ozma SDK) |
| Branch at capture | `main` |
| Commit | `ac4f7cd7e59e2b2618de3bbd8f42f87f1bab5144` |
| Path | `rust/ozma-interaction/src/interface_intent.rs` |
| Git blob ID | `72226f07e7bf1b7bdb32393dd481de8127b452bc` |
| SHA-256 | `93009c1484eaaac9c541c220691d8c0738b0e4e9c193038c0e0c3acfc74f7b63` |
| Local copy | `qualification/sdk/interface_intent.rs` (byte-for-byte) |
| License | MIT, Copyright (c) 2026 Ozma Labs Pty Ltd |
| License copy | `qualification/sdk/LICENSE-MIT` (SHA-256 `ced3c8d4e041ca3920abb09d692d804f4ed7cd3cb6dd3bf8f21e5409c093f7b8`) |

Capture command:

```sh
git -C ../../ozma-sdk-coherence show \
  ac4f7cd7e59e2b2618de3bbd8f42f87f1bab5144:rust/ozma-interaction/src/interface_intent.rs \
  > qualification/sdk/interface_intent.rs
```

No SDK file is edited. `tests/verify_provenance.py` always verifies every
pinned SHA-256 digest (SDK copy, license, parent media declarations/schemas and
the authoritative I5 vectors) and the SDK copy's Git blob ID with
`git hash-object --no-filters`, even offline with no SDK checkout available. It
also verifies that no duplicate local I5 vector fixture exists and that
`src/lib.rs` embeds the authoritative `docs/` file directly.

When `OZMA_SDK_COHERENCE` is explicitly set, that path must be a valid Git
checkout containing the pinned commit; the pinned blob ID is checked and
`git show <commit>:rust/ozma-interaction/src/interface_intent.rs` must be
byte-identical to the local copy. Missing, empty, invalid or mismatched
explicit checkouts fail closed. When the environment variable is absent, an
existing sibling checkout `../ozma-sdk-coherence` next to the parent repository
is auto-detected and verified the same way; when no sibling exists, the
offline checks still pass. Detached HEAD checkouts are supported and no `main`
branch is required.

## Pinned media declarations and schemas (parent crate)

These files live in the parent `ozma-media-intent/spec/` directory and are
embedded read-only through `include_str!`. The interface intent was corrected
for pinned SDK I2 compatibility (vocabulary argument type, rule subjects,
group relations with retained affinity extension); no rule was stripped.

| File | SHA-256 |
|---|---|
| `spec/media-interface-intent.json` | `e2f91805e6a8a4f4365376fd8b4dcb2f023af954387ea4eb4f4c431af62cc9e8` |
| `spec/media-predicate-vocabulary.json` | `984665ec4b705307eda8029bfc21f7287bc8bb262dcc3dc6a509e7040eae0974` |
| `spec/media-application-ir.json` | `2ba9064dad00feeddcd1ba91ae5bfeef12ca5ec07063f19085a939f041b80cc2` |
| `spec/schemas/interface-intent-draft-1.schema.json` | `fe002dbf9c4422eed9541f9123bcf3738dca47e2364264107853f1e40b78342f` |
| `spec/schemas/interface-predicate-v1.schema.json` | `c9f7ae931c40d8f8cb412bc6715c21028239e3ab3e53701ecc7ef3ee829060d4` |
| `spec/schemas/application-draft-1.schema.json` | `9ba9863732e9dbac3eb610251425da44763473249d80417992fae6a47cda33a4` |

## Authoritative I5 readiness vectors (embedded directly)

Source: `docs/media-migration/i5-readiness-vectors.json` in the parent
`ozma-integration-20261218` repository. `src/lib.rs` and native/WASM tests
consume this authoritative file via `include_str!` / repository-relative path;
`fixtures/i5-readiness-vectors.json` does not exist.

| Field | Value |
|---|---|
| SHA-256 | `741fafa02588be6f79161df77ce0923e4d8ae8a27426756ba6db60fc1afe014a` |
| Embedded in WASM export | `qual_run_owner_authoritative` |

The vectors are the Python-reference readiness corpus. Executing the
authoritative file here produces Rust native/WASM parity evidence against
those vectors; it does not capture a new independent live media-owner trace.
