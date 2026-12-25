# Device IR artifact signing

Status: implemented 2026-12-03. Implements P1 item 15 of
the earlier internal `api-ir-assessment.md` (separate design record)
("sign Device IR artifacts ... digest-only artifacts become development-only").

## Format

A compiled artifact keeps the existing envelope and adds an optional
`signature` object outside `spec`:

```json
{
  "artifact_version": 2,
  "runtime_abi": 7,
  "device_id": "si7021",
  "spec_digest": "…64 lowercase hex…",
  "spec": { "…": "…" },
  "signature": {
    "profile": "ml-dsa-65-v1",
    "signer_key_id": "ozma-release-2026",
    "signature_hex": "…6618 lowercase hex…",
    "signed_at": 1766000000
  }
}
```

- `artifact_version` 2 is the ML-DSA format. Version 1 marked the incompatible
  Ed25519 envelope; it is rejected with a typed
  `legacy Ed25519 signature format unsupported` error and is never loaded as an
  unsigned artifact. Recompile version 1 artifacts with `ozma-device-compile`.
- `signature` is optional at the format level so development tooling can build
  unsigned artifacts, but the daemon's external and assigned artifact loaders
  require a signature by default. Unsigned loading needs the explicit
  `--device-ir-allow-unsigned` / `OZMA_DEVICE_IR_ALLOW_UNSIGNED=1` development
  override. The embedded build-time catalog is trusted through its own signed
  manifest instead.
- The signature never covers or alters `spec`, so `spec_digest` remains
  mandatory, is checked first, and keeps its existing meaning (BLAKE3 of the
  canonical `spec` JSON).
- Signing uses FIPS 204 ML-DSA-65. The signed payload binds both the domain and
  the signature-profile suite byte; missing, unknown or mismatched profiles and
  legacy Ed25519 envelopes are rejected. Generate a fresh seed and distribute
  its public key before signing releases. Key ids are 1–128 characters from
  `[A-Za-z0-9._-]`.

## Canonical signed payload

The signature is over an unambiguous length-prefixed binary encoding, not JSON
field order:

```
domain                     b"ozma.device-ir.artifact-signature.v2.ml-dsa-65"
separator                  0x00
signature_suite            0x01 (ML-DSA-65 profile "ml-dsa-65-v1")
artifact_version           u32 big-endian
runtime_abi                u32 big-endian
device_id length           u32 big-endian
device_id                  UTF-8 bytes
spec_digest                32 raw bytes (decoded from lowercase/uppercase hex)
signer_key_id length       u32 big-endian
signer_key_id              UTF-8 bytes
signed_at present          0x00 or 0x01
signed_at                  u64 big-endian, only when present
```

The domain prefix prevents a device-artifact signature from being replayed as a
catalog or another signed message.
Binding the suite byte means the envelope profile is authenticated: verification
dispatches on the profile, rejects unknown values before cryptographic
verification, and cannot be confused with a different suite. Binding the key id
means a signature cannot be re-labelled to another trusted key id. Binding
`artifact_version` and `runtime_abi` means an old signed artifact cannot be
presented under different compatibility metadata.

## Signing tool

```
ozma-device-sign <artifact.json|-> \
  --key-id <ID> \
  (--signing-key <64-hex-seed> |
   --signing-key-file <0600-file>) \
  [-o <artifact.json|->] [--signed-at <unix-seconds>]
```

- The output defaults to the input path and is replaced atomically (same
  directory, `create_new` temporary file, `sync_all`, rename). `-` writes to
  stdout; input `-` reads stdin.
- `--signing-key` accepts a 32-byte ML-DSA key-generation seed as 64 hex
  characters. Generate a new seed with `(umask 077; openssl rand -hex 32 > seed.key)`.
  `ozma-device-sign --public-key seed.key` prints the corresponding raw public key in hex.
- `--signing-key-file` must not be group/world readable (mode `0600`).
- The private key is never printed, logged, or serialized; error messages only
  describe the expected shape.

Example:

```sh
ozma-device-compile examples/device/si7021.device.json -o /tmp/si7021.artifact.json
ozma-device-sign /tmp/si7021.artifact.json \
  --key-id ozma-release-2026 \
  --signing-key-file ~/.config/ozma/device-ir.key
```

## Trust configuration and revocation

Trusted key entries are `KEY_ID=hex-public-key` (3,904 hex characters) with an optional validity
window: `KEY_ID=hex-public-key[@not-before[@not-after]]`. Bounds are
inclusive decimal Unix seconds. Omitting the window (the original form) means
the key never expires; `@not-before` alone leaves the upper bound open, and
`@not-before@not-after` requires `not-before <= not-after`.

The node daemon accepts repeatable `--device-ir-trusted-key`,
`--device-ir-revoked-key` and `--device-ir-revoked-signature`, plus
`--device-ir-require-signature` (default true), `--device-ir-allow-unsigned`
(explicit development override) and `--device-ir-require-catalog-signature`.
`ozma-device-run` keeps its explicit `--device-ir-require-signature` opt-in for
standalone development runs. Both commands read:

| Setting | Meaning |
|---|---|
| `OZMA_DEVICE_IR_TRUSTED_KEYS` | Comma/semicolon-separated `KEY_ID=public-key-hex[@not-before[@not-after]]` entries |
| `OZMA_DEVICE_IR_REVOKED_KEYS` | Comma/semicolon-separated revoked key ids |
| `OZMA_DEVICE_IR_REVOKED_SIGNATURES` | Comma/semicolon-separated revoked ML-DSA-65 signatures (6,618 hex characters) |
| `OZMA_DEVICE_IR_REQUIRE_SIGNATURE` | `true/false`, `1/0`, `yes/no`, `on/off`; daemon default true |
| `OZMA_DEVICE_IR_ALLOW_UNSIGNED` | Explicit development override; mutually exclusive with an explicit require=true |
| `OZMA_DEVICE_IR_REQUIRE_CATALOG_SIGNATURE` | Same values; require a signed embedded catalog manifest |

Revocation is checked before the trust store: a revoked key is rejected even if
it remains in `OZMA_DEVICE_IR_TRUSTED_KEYS`, and a revoked signature is rejected
before key validity or cryptographic verification. This makes revocation safe to
roll out before the key is removed from nodes. Expired (`now > not-after`) and
not-yet-valid (`now < not-before`) keys produce typed errors rather than a
generic signature failure.

### Rotation

1. **Publish the new key.** Add it to every node's trust configuration with a
   `not-before` at or before the first artifact it signs. The old key stays
   trusted.
2. **Overlap.** Sign release artifacts with the new key while both keys are
   valid. The overlap window is bounded by the old key's `not-after`; artifacts
   signed by either key verify during it.
3. **Revoke the old key.** Add its key id to `OZMA_DEVICE_IR_REVOKED_KEYS` (and
   the CLI policy), then remove it from the trusted list in the next change.
   Revocation alone is sufficient to stop acceptance; keeping it in both lists
   is explicitly rejected as revoked.

The daemon reads these settings once at startup, so changing the rotation window
or revocation list takes effect on the next node restart.

## Verification order and policy

1. Decode, bound the input, and reject `artifact_version` 1 with the typed
   legacy Ed25519 error. Then check `artifact_version` 2, `runtime_abi`, device
   id, spec validity and `spec_digest`.
2. If a signature envelope exists, reject an unknown profile, a revoked key id,
   a revoked signature, an unknown key id, or a key outside its validity
   window, then dispatch verification by profile and verify the ML-DSA-65
   signature. A signed artifact is never accepted merely because signatures are
   optional.
3. With `require_signature` (the default for daemon external and assigned
   artifacts), an unsigned artifact is rejected. It is accepted only with the
   explicit `--device-ir-allow-unsigned`/`OZMA_DEVICE_IR_ALLOW_UNSIGNED`
   development override, and then logged at `warn`.
4. Signed update/assignment envelopes are verified first in the distribution
   path, but they authenticate transport metadata only. After decoding,
   `verify_device_ir_bundle` and `load_verified_device_ir` additionally verify
   the artifact's ML-DSA envelope against the same trust policy before any
   runtime is constructed. An unsigned assigned bundle therefore fails closed
   unless the daemon was explicitly started with the development override.
5. Embedded artifacts compiled into the node binary by `ozma-node/build.rs` are
   checked against the build-time catalog manifest (below), then the manifest
   signature is verified when present and required when
   `require_catalog_signature` is set.

The loader logs the outcome (verified signer key id, unsigned-development
warning, or unsigned catalog development mode), and
`DeviceTrustPolicy`/`ArtifactTrust`/`CatalogTrust` expose the same decisions to
callers. Typed errors distinguish a missing signature, unknown signer, revoked
key/signature, not-yet-valid/expired key, malformed signature encoding, failed
signature, malformed trusted key, and the existing digest/ABI/version failures.

## CI release signing

`scripts/sign-device-artifacts.sh` compiles every
`examples/device/*.device.json` into `dist/device-ir/` and signs it with
`ozma-device-sign`:

```sh
DEVICE_IR_SIGNING_KEY=<64-hex-ml-dsa-seed> \
DEVICE_IR_SIGNING_KEY_ID=ozma-release-2026 \
  scripts/sign-device-artifacts.sh [--dry-run] [--output DIR]
```

The script refuses to run without both variables, validates the key length, and
stages the key in a `0600` file inside a `0700` temporary directory removed by
an `EXIT` trap. It never prints the key. `--dry-run` validates configuration and
lists the artifacts without building, writing or signing anything.

`.github/workflows/device-ir-sign.yml` runs on manual dispatch and `v*` tags. A
preflight job checks whether `DEVICE_IR_SIGNING_KEY` and
`DEVICE_IR_SIGNING_KEY_ID` are configured and skips the signing job with a clear
message when they are absent. The signing job builds the tools, runs the script,
masks the key, derives the public trust anchor inside a `0600` temporary
directory, verifies every output artifact, and only then uploads
`dist/device-ir/` as an artifact. The seed is never printed.

## Post-sign verification

`scripts/verify-device-artifacts.sh` runs the distribution-side verifier
`ozma-device-verify` over every `*.device-artifact.json`:

```sh
OZMA_DEVICE_IR_TRUSTED_KEYS='ozma-release-2026=<hex-public-key>@<not-before>' \
  scripts/verify-device-artifacts.sh [--dir dist/device-ir] [--now UNIX_SECONDS]
```

It accepts `--trusted-keys`, `--trusted-key-file`, `--revoked-keys` and
`--revoked-signatures`; the corresponding `OZMA_DEVICE_IR_*` environment
variables are passed through to the verifier. Any unsigned, malformed, revoked,
expired, not-yet-valid, unknown-key or tampered artifact fails the command; it
does not stop at the first failure and reports the final count. Private key
material is never read.

If `dist/device-ir` does not exist, the script verifies the committed
`tests/fixtures/crypto/device-ir` fixture against its pinned public key and says
so explicitly. `--fixtures` selects that mode directly. A release job that has
just signed artifacts always targets `dist/device-ir`, so a missing output
directory is an error there.

The pinned fixture (`si7021.signed.device-artifact.json` plus
`ozma-vector-key-1.pub.hex`) is signed with a fixed test seed. The Rust test
asserts that the pinned public key matches that seed, then verifies the artifact
and rejects tampered `signed_at`, tampered signature bytes, a re-labelled key id,
a wrong key and an unknown signer.

## Embedded catalog manifest

`ozma-node/build.rs` writes `device-catalog.manifest.json` next to the compiled
artifacts:

```json
{
  "manifest_version": 2,
  "artifacts": [
    { "device_id": "si7021", "spec_digest": "…64 lowercase hex…" }
  ],
  "signature": {
    "profile": "ml-dsa-65-v1",
    "signer_key_id": "ozma-release-2026",
    "signature_hex": "…6618 lowercase hex…",
    "signed_at": 1766000000
  }
}
```

The signature is optional and covers `manifest_version`, the signature-profile
suite byte, the ordered `(device_id, spec_digest)` entries, the signer key id and
optional `signed_at` under a separate domain
(`ozma.device-ir.catalog-signature.v2.ml-dsa-65`). Unknown catalog profiles are
rejected with the same typed error as artifact envelopes. At startup the
node checks that the manifest lists exactly the compiled artifacts by device id
and digest, then applies the same trust policy (revocation, bounds) to the
manifest signature. A signed manifest is always verified; an unsigned manifest
is accepted only in development and logs an explicit warning. Setting
`OZMA_DEVICE_IR_REQUIRE_CATALOG_SIGNATURE=1` turns the warning into a startup
error.

At build time, set both `OZMA_DEVICE_IR_CATALOG_SIGNING_KEY` (64-hex ML-DSA seed)
and `OZMA_DEVICE_IR_CATALOG_SIGNING_KEY_ID` to sign the
manifest. With no key, the build emits an unsigned manifest and normal builds are
unaffected. The private key is never written into `OUT_DIR`; only the signature
is emitted.

## Tests

- `ozma-device-ir` has sign/verify round-trip coverage plus tampered digest,
  tampered spec, tampered signature, tampered `signed_at`, re-labelled key id,
  unknown signer, malformed signature encoding, malformed trusted-key config,
  unsigned decode, payload domain/suite/field binding, version 1 legacy
  rejection and unknown-profile rejection.
- A pinned ML-DSA-65 fixture under `tests/fixtures/crypto/device-ir/` is signed
  with the documented test seed. The test verifies the pinned public key,
  accepts the fixture and rejects signature, `signed_at`, key-id and
  wrong/unknown-key tampering. `scripts/verify-device-artifacts.sh` exercises
  the same policy over a directory and fails on any invalid artifact.
- Revocation tests cover a revoked key that is still trusted and a revoked
  signature. Rotation tests cover two valid keys in an overlap window, expired
  and not-yet-valid typed rejections, inclusive bounds and the unchanged legacy
  `KEY_ID=hex` form.
- Catalog tests cover signed manifest verification, digest tampering, missing
  signatures, revoked signers, and missing/extra/digest-mismatched embedded
  artifacts.
- `ozma-node` loader tests cover a signed file with a trusted key, an unknown
  signer, revoked key/signature files, rotation bounds, an unsigned file
  rejected by default, an unsigned file accepted only with an explicit
  development policy, environment/config parsing, and the release script's
  missing-key and dry-run behavior.
- Distribution tests cover a signed bundle accepted, unsigned bundles failing
  closed, the explicit development override, wrong/unknown/revoked keys,
  revoked signatures, post-envelope tampering, version 1 rejection and profile
  confusion.

## Shared release/update signature profiles

Device IR artifacts keep their own v2 ML-DSA-65 envelope above; this format did
not change in the component/OTA cutover. Other signed software envelopes now
share `ozma-component::signing`:

- component release/catalog schema 2 and device-update contract 2 sign
  `domain || 0x00 || suite_byte || u32be(key_id length) || key_id || canonical_json`;
- payloads carry a signed `signature_algorithm` and trust is an injected
  `SigningTrustStore` keyed by `key_id` with an expected algorithm;
- legacy schema/contract 1 is Ed25519-only and accepted only with explicit
  `allow_legacy_v1`, so a v1 signature cannot be re-labelled as v2;
- the controller `node_component_distribution` module preserves the Rust
  `serde_json` field order and uses the shared
  `asset_trust.domain_separated_v2_message` framing;
- `ozma-firmware-core` verifies a detached `FirmwareManifestSignature` over
  canonical `firmware-manifest-v1` bytes with the same algorithms.

Key ids are namespaced by algorithm in the trust store: a key id trusted for
Ed25519 is rejected if an ML-DSA-65 envelope names it, and vice versa. The
Device IR key namespace remains separate because its signed payload is
binary/length-prefixed and includes the artifact's runtime ABI.

## Remaining trust and distribution work

- No transparency log, timestamp authority, or online revocation distribution;
  revocation is static configuration deployed with the node.
- `artifact_version` 2 is the compatibility boundary: version 1 artifacts are
  rejected with the typed legacy Ed25519 error instead of being loaded as
  unsigned. There is intentionally no Ed25519 verification fallback.
- The controller distribution path and the `ozma-sdk` schema publication do not
  yet carry the signed envelope, catalog manifest, or trust policy; this
  document is the runtime contract they should consume.
- The release workflow uploads signed artifacts but does not yet attach them to
  a GitHub release or publish them to the controller.
- The daemon flags are wired for local external/assigned artifacts. Controller
  API uploads still need to pass through the same `DeviceTrustPolicy`.
