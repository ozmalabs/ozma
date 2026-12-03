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
  "runtime_abi": 6,
  "device_id": "si7021",
  "spec_digest": "…64 lowercase hex…",
  "spec": { "…": "…" },
  "signature": {
    "signer_key_id": "ozma-release-2026",
    "signature_hex": "…128 lowercase hex…",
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
- Signing uses Ed25519 (the same primitive as `ozma-component` release
  signing). Key ids follow that convention: 1–128 characters from
  `[A-Za-z0-9._-]`.

## Canonical signed payload

The signature is over an unambiguous length-prefixed binary encoding, not JSON
field order:

```
domain                     b"ozma.device-ir.artifact-signature.v1"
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
component release, catalog, mesh advertisement, or any other Ed25519 message.
Binding the key id means a signature cannot be re-labelled to another trusted
key id. Binding `artifact_version` and `runtime_abi` means an old signed
artifact cannot be presented under different compatibility metadata.

## Signing tool

```
ozma-device-sign <artifact.json|-> \
  --key-id <ID> \
  (--signing-key <64-hex-seed | 128-hex-secret-key> |
   --signing-key-file <0600-file>) \
  [-o <artifact.json|->] [--signed-at <unix-seconds>]
```

- The output defaults to the input path and is replaced atomically (same
  directory, `create_new` temporary file, `sync_all`, rename). `-` writes to
  stdout; input `-` reads stdin.
- `--signing-key` accepts a 32-byte seed as 64 hex characters or a libsodium
  style 64-byte secret key as 128 hex characters (seed plus public half, which
  is checked against the seed).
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

## Loader verification

`ozma-device-run` accepts repeatable
`--device-ir-trusted-key KEY_ID=64-hex-public-key` and
`--device-ir-require-signature`. The node daemon reads the equivalent
environment configuration:

| Setting | Meaning |
|---|---|
| `OZMA_DEVICE_IR_TRUSTED_KEYS` | Comma/semicolon-separated `KEY_ID=public-key-hex` entries |
| `OZMA_DEVICE_IR_REQUIRE_SIGNATURE` | `true/false`, `1/0`, `yes/no`, `on/off` |

Verification order and policy:

1. Decode, bound the input, check `artifact_version`, `runtime_abi`, device id,
   spec validity and `spec_digest`.
2. If a signature envelope exists, require its key id in the trust store and
   verify the Ed25519 signature. A signed artifact is never accepted merely
   because signatures are optional.
3. With `require_signature`, an unsigned artifact is rejected. Without it, an
   unsigned artifact is accepted for development and logged at `warn`.
4. Embedded artifacts compiled into the node binary by `ozma-node/build.rs`
   remain trusted build inputs and bypass the runtime policy.

The loader logs the outcome (verified signer key id, or the unsigned-development
warning), and `DeviceTrustPolicy`/`ArtifactTrust` expose the same decision to
callers. Typed errors distinguish a missing signature, unknown signer, malformed
signature encoding, failed signature, malformed trusted key, and the existing
digest/ABI/version failures.

## Tests

- `ozma-device-ir` has sign/verify round-trip coverage plus tampered digest,
  tampered spec, tampered signature, tampered `signed_at`, re-labelled key id,
  unknown signer, malformed signature encoding, malformed trusted-key config,
  unsigned decode and payload domain/field binding.
- `ozma-node` loader tests cover a signed file with a trusted key, an unknown
  signer, an unsigned file rejected under `require_signature`, an unsigned file
  accepted in development mode, and environment/config parsing.
- Existing device IR and embedded-catalog tests remain unchanged.

## Remaining trust and distribution work

- No revocation list, key rotation overlap window, expiry, or transparency log.
- The embedded catalog is still unsigned at the artifact level (trusted through
  the build); signing it would need a release key in CI.
- `artifact_version` is unchanged, so an older node that ignores the unknown
  `signature` field can still load a signed artifact unsigned. A future format
  version should make signatures part of the compatibility decision.
- The controller distribution path and the `ozma-sdk` schema publication do not
  yet carry the signed envelope or trust policy; this document is the runtime
  contract they should consume.
