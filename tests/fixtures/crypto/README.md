# Cross-language crypto fixtures

These files are shared by the Python reference (`controller/`), the Rust
crates, and the Android JVM unit tests. Each consumer reads the same bytes; do
not copy values into code without keeping the fixture authoritative.

| File | Producer | Consumers |
|---|---|---|
| `aead-packet-v1.json` | `controller/transport.py` `encrypt_packet` (PyNaCl) | `ozma-crypto/src/tests.rs`, `tests/unit/test_crypto_vectors.py` |
| `session-token-st3-hs256-v1.json` | `ozma-auth/src/token.rs` (`st3-hs256`) | `ozma-auth/src/token.rs`, `tests/unit/test_crypto_vectors.py` |
| `revocation-feed-v1.json` | `controller/mesh_revocations.py` canonical body + ECDSA P-256 | `ozma-mesh/src/revocations.rs`, `tests/unit/test_crypto_vectors.py` |
| `mobile-renew-proof-v1.json` | `controller/mobile_enrollment.py` `build_renew_proof_payload` | `tests/unit/test_crypto_vectors.py`, Android `RenewalProofTest` |
| `device-ir/si7021.signed.device-artifact.json` | `ozma-device-compile` + `ozma-device-sign` with seed `07` × 32 | `ozma-device-ir/src/artifact.rs`, `scripts/verify-device-artifacts.sh` |

The Device IR fixture's public key is `ozma-vector-key-1.pub.hex`; the test seed
is the repeated byte `0x07` and exists only for reproducibility. Never use it
for a release. Regenerate the signed fixture with:

```sh
cargo run -p ozma-device-ir --bin ozma-device-compile -- \
  examples/device/si7021.device.json -o /tmp/si7021.json
cargo run -p ozma-device-ir --bin ozma-device-sign -- /tmp/si7021.json \
  --key-id ozma-vector-key-1 \
  --signing-key 0707070707070707070707070707070707070707070707070707070707070707 \
  --signed-at 1766000000 \
  -o tests/fixtures/crypto/device-ir/si7021.signed.device-artifact.json
```

`bash scripts/verify-device-artifacts.sh --fixtures` verifies the artifact
against the pinned public key and fails on tampering or revocation.
