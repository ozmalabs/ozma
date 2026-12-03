# Device IR artifact signing

Status: implemented 2026-12-03. Implements P1 item 15 of
[`api-ir-assessment.md`](../../internal/specs/api-ir-assessment.md)
("sign Device IR artifacts ... digest-only artifacts become development-only").

## Format

A compiled artifact keeps the existing envelope and adds an optional
`signature` object outside `spec`:

```json
{
  "artifact_version": 1,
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

- `signature` is optional, so existing unsigned artifacts still decode and the
  embedded build-time catalog does not need re-signing. `signed_at` is optional
  metadata but is authenticated when present.
- The signature never covers or alters `spec`, so `spec_digest` remains
  mandatory, is checked first, and keeps its existing meaning (BLAKE3 of the
  canonical `spec` JSON).
- Signing uses FIPS 204 ML-DSA-65. The signed domain binds the profile;
  missing or unknown profiles and legacy Ed25519 envelopes are rejected.
  Generate a fresh seed and distribute its public key before signing releases.
  Key ids are 1–128 characters from `[A-Za-z0-9._-]`.

## Canonical signed payload

The signature is over an unambiguous length-prefixed binary encoding, not JSON
field order:

```
domain                     b"ozma.device-ir.artifact-signature.v2.ml-dsa-65"
separator                  0x00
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
Binding the key id means a signature cannot be re-labelled to another trusted
key id. Binding `artifact_version` and `runtime_abi` means an old signed
artifact cannot be presented under different compatibility metadata.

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

`ozma-device-run` accepts repeatable
`--device-ir-trusted-key`, `--device-ir-revoked-key`,
`--device-ir-revoked-signature` and `--device-ir-require-signature`. The node
daemon uses the environment settings below for artifact and embedded catalog
trust. Both commands read:

| Setting | Meaning |
|---|---|
| `OZMA_DEVICE_IR_TRUSTED_KEYS` | Comma/semicolon-separated `KEY_ID=public-key-hex[@not-before[@not-after]]` entries |
| `OZMA_DEVICE_IR_REVOKED_KEYS` | Comma/semicolon-separated revoked key ids |
| `OZMA_DEVICE_IR_REVOKED_SIGNATURES` | Comma/semicolon-separated revoked ML-DSA-65 signatures (6,618 hex characters) |
| `OZMA_DEVICE_IR_REQUIRE_SIGNATURE` | `true/false`, `1/0`, `yes/no`, `on/off` |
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

1. Decode, bound the input, check `artifact_version`, `runtime_abi`, device id,
   spec validity and `spec_digest`.
2. If a signature envelope exists, reject a revoked key id, a revoked signature,
   an unknown key id, or a key outside its validity window, then verify the
    ML-DSA-65 signature. A signed artifact is never accepted merely because
   signatures are optional.
3. With `require_signature`, an unsigned artifact is rejected. Without it, an
   unsigned artifact is accepted for development and logged at `warn`.
4. Embedded artifacts compiled into the node binary by `ozma-node/build.rs` are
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
masks the key, and uploads `dist/device-ir/` as an artifact.

## Embedded catalog manifest

`ozma-node/build.rs` writes `device-catalog.manifest.json` next to the compiled
artifacts:

```json
{
  "manifest_version": 1,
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

The signature is optional and covers `manifest_version`, the ordered
`(device_id, spec_digest)` entries, the signer key id and optional `signed_at`
under a separate domain (`ozma.device-ir.catalog-signature.v2.ml-dsa-65`). At startup the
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
  unsigned decode and payload domain/field binding.
- Revocation tests cover a revoked key that is still trusted and a revoked
  signature. Rotation tests cover two valid keys in an overlap window, expired
  and not-yet-valid typed rejections, inclusive bounds and the unchanged legacy
  `KEY_ID=hex` form.
- Catalog tests cover signed manifest verification, digest tampering, missing
  signatures, revoked signers, and missing/extra/digest-mismatched embedded
  artifacts.
- `ozma-node` loader tests cover a signed file with a trusted key, an unknown
  signer, revoked key/signature files, rotation bounds, an unsigned file
  rejected under `require_signature`, an unsigned file accepted in development
  mode, environment/config parsing, and the release script's missing-key and
  dry-run behavior.

## Remaining trust and distribution work

- No transparency log, timestamp authority, or online revocation distribution;
  revocation is static configuration deployed with the node.
- `artifact_version` is unchanged, so an older node that ignores the unknown
  `signature` field can still load a signed artifact unsigned. A future format
  version should make signatures part of the compatibility decision.
- The controller distribution path and the `ozma-sdk` schema publication do not
  yet carry the signed envelope, catalog manifest, or trust policy; this
  document is the runtime contract they should consume.
- The release workflow uploads signed artifacts but does not yet attach them to
  a GitHub release or publish them to the controller.
