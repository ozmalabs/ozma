# Ozma SDK Rust crates

MIT-licensed Rust crates shared by the Ozma runtime (`ozmalabs/ozma`) and
OzmaOS (`ozmaos`). Both repositories depend on these crates instead of on each
other (controller migration plan, decisions D3 and D4).

**Status: candidates.** The SDK maintainer's rule is that MIT Rust codecs and
verifiers are introduced only after provenance review and validation by two
consumers. None of these crates has passed that review yet, and neither
`ozma` nor `ozmaos` consumes them. Treat every API here as a candidate that
may change before it is accepted.

| Crate | Contents |
|---|---|
| `ozma-broker-contracts` | Local broker wire values: `BrokerRequest` and its validation, `StrictJson` (rejects duplicate object keys at every depth), `Operation`, `BrokerFault`, `PeerCredentials`, the `RequestAuthorizer` and `RequestHandler` traits and `AuthorizedRequestContext`. `PROTOCOL_VERSION` 1, 64 KiB `MAX_FRAME_BYTES`. `#![forbid(unsafe_code)]`. |
| `ozma-peer-credentials` | `peer_credentials(fd)`: kernel-derived pid/uid/gid of a Unix-domain socket peer. Linux uses `SO_PEERCRED`; macOS uses `getpeereid` plus `LOCAL_PEERPID`; other Unix targets return `ErrorKind::Unsupported`. Unix only. |
| `ozma-crypto-suite` | Crypto agility (`spec/prose/core/crypto-suite.md`): the `org.ozma.crypto-suite/1` algorithm registry and signing-domain table as data, `CryptoPolicy` (`org.ozma.crypto-policy/1`), per-purpose traits (`Signer`, `Verifier`, `Kem`, `Aead`, `Hash`, `Kdf`, `Mac`), a provider registry, `ExternalSigner` for HSM/KMS/TPM keys, signature sets, per-domain trust, negotiation and the signed-message framings. Backends: `aws-lc-rs` (default), `rustcrypto` (alternative); `blake3` and `xchacha20poly1305` features (default) add the primitives aws-lc-rs lacks. |
| `ozma-component-signing` | Signature profiles over `ozma-crypto-suite` (wire spellings `ed25519`, `ml-dsa-65-v1`, and registry IDs for new algorithms), the algorithm-tagged, domain-scoped, policy-driven `SigningTrustStore`, the v2 signing message, `ComponentManifest`, and signed component release and catalog envelopes (optionally with `additional_signatures`) with verification and artifact digest checks. Features `aws-lc-rs` (default) or `rustcrypto` select the backend; one is required. |

## Provenance

The crates were copied from these sources. Behaviour and wire formats are
unchanged; the differences are listed below.

| Crate | Source | Commit |
|---|---|---|
| `ozma-broker-contracts` | `ozmaos/contracts/broker` (`ozmaos-broker-contracts`) | `f286171` |
| `ozma-peer-credentials` | `ozmaos/platform/unix-peer-credentials` (`ozmaos-unix-peer-credentials`) | `f286171` |
| `ozma-component-signing` | `ozma/ozma-component/src/{signing,manifest,distribution}.rs` | `d6e7d653728b6174a34d6c07e556f8682bbe3425` |
| `ozma-crypto-suite` | New in the SDK (controller migration plan, item A6) | — |

The authoritative OzmaOS tree is `/applications/data/projects/ozmadev/ozmaos`
at `f286171`. The two OzmaOS crates were first copied from its ancestor
`8fbc3f4d8ac38e9303196067f229752c7b9cfc47`; `git diff 8fbc3f4 f286171` is
empty for both source directories, so the copies match `f286171`.

Changes from the sources:

- Crate names lose the `ozmaos-` prefix. `ozma-peer-credentials` imports
  `ozma_broker_contracts::PeerCredentials`.
- `ozma-component-signing` does not depend on `ozma-crypto`, because the SDK
  never depends on AGPL runtime code. Ed25519 verification calls
  `ed25519-dalek` directly, with the same checks as
  `ozma_crypto::IdentityKeyPair::verify`. The Ed25519 `sign` and
  `sign_legacy_v1` constructors take any `Ed25519Signer`. That trait is
  implemented for `ed25519_dalek::SigningKey`; the runtime can implement it
  for `IdentityKeyPair`.
- `validate_component_id` is public so the runtime registry can keep using it.
- Not included: the component registry, the `libloading` dynamic driver,
  `CORE_ABI_VERSION`/`CORE_VERSION`, `update_contract.rs` and the signing
  binaries. They stay in `ozma-component`.
- `tests/component_signing.rs` reuses the manifest fixtures from
  `ozma-component/tests/component_lifecycle.rs`. The rest of that suite tests
  the registry and C ABI, so it stays in the runtime.

Changes to `ozma-component-signing` made by A6 (crypto agility):

- Verification goes through `ozma-crypto-suite`. `SignatureAlgorithm` is now
  a registry-backed suite code instead of a closed enum. The
  `SignatureAlgorithm::Ed25519` and `SignatureAlgorithm::MlDsa65V1`
  constants, wire spellings and suite bytes are unchanged; `as_str`,
  `public_key_len` and `signature_len` are no longer `const fn`.
- `SigningTrustStore` belongs to one signing domain (default
  `component-distribution`) and carries a `CryptoPolicy` (default: the SDK
  default policy) and optional providers. Component envelopes refuse a store
  for any other domain. A duplicate `insert` no longer replaces the stored
  key before returning `DuplicateKey`.
- Schema 2 envelopes may carry `additional_signatures`; single-signature
  envelopes serialize and verify byte-for-byte as before
  (`tests/fixtures/pre-refactor-envelopes.json`, produced at `e66a1c3`).
- `SignedComponentRelease::verify` evaluates the policy at the system clock;
  `verify_at` takes an explicit time. Under the registry schedule an Ed25519
  envelope needs a legacy opt-in from 2030-01-01 and is rejected from
  2036-01-01, including in tests that call `verify`.

`ozma-crypto-suite` adds `zeroize`, `subtle`, and, behind features, `blake3`,
`chacha20poly1305`, and for `rustcrypto` `ed25519-dalek`, `x25519-dalek`,
`p256`, `ml-dsa` 0.1.3, `ml-kem` 0.3.7 (0.3.8 needs Rust 1.89), `sha3`,
`aes-gcm`, `sha2`, `hkdf`, `hmac` and `getrandom`.

Dependency floors match the source lock files: `serde_json` 1.0.149,
`semver` 1.0.28, `sha2` 0.10.9, `thiserror` 1.0.69, `aws-lc-rs` 1.19
(`aws-lc-sys` feature only), `ed25519-dalek` 2.1.1 and `libc` 0.2.191.

## Build

Requires Rust 1.88 or later.

```bash
cd rust
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
# Backend matrix
cargo test --workspace --no-default-features --features rustcrypto
cargo test --workspace --all-features
cargo test -p ozma-crypto-suite --no-default-features
```

The crypto-suite tests read `../conformance/golden/crypto-*.json` and
`../spec/crypto/`, and check that the crate's embedded copies in
`crates/ozma-crypto-suite/data/` match the spec documents.

## SDK pin

This branch is based on `549db9b`, which is 4 commits ahead of and 79
commits behind SDK `origin/main` (`cb78be1`), where `rust/` is a placeholder
(`rust/.gitkeep`). It has not been rebased. A trial merge (`git merge-tree`)
of this branch into `origin/main` conflicts in files the base already
conflicts on (`spec/README.md`, `spec/registry.json`,
`spec/prose/profiles/home-assistant.md`,
`conformance/suites/core/test_service_dispatch.py`), in `CHANGELOG.md` and
`README.md` (from A5), and in `.github/workflows/core-conformance.yml` and
`conformance/suites/core/README.md` (from A6). `rust/` itself merges cleanly.
