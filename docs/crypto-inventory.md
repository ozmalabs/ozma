# Cryptography inventory and cutover plan

Source baseline: `7876a7915`, with the first cutovers described below. This is a source-level inventory of known Ozma crypto boundaries. Build-feature, private-service, and device-runtime coverage still need verification.

## Replaceable Ozma formats

| Boundary | Implementation and trust | Cutover |
|---|---|---|
| Controller password records | `controller/auth.py`, `users.py`: PyNaCl Argon2id, with an earlier PBKDF2 fallback. Stored PHC record contains its own salt and parameters. | **Implemented:** Argon2id v19, 64 MiB, three passes, one lane. Reject old and out-of-policy records; regenerate configured hashes and reset accounts as needed. Measure concurrent authentication memory separately. |
| Controller master key store | `controller/key_store.py`: Argon2id-wrapped master key, HKDF-SHA-256 subkeys, ChaCha20-Poly1305; blob HMAC-SHA-256 keyed by controller-local `blob_auth.key`. | **Implemented:** blob version/method pinned; required field lengths and 64 KiB cap checked before KDF/AEAD; Argon2 policy `t` 2–10, `m` 64 MiB–1 GiB, `p` 1–16; canonical `blob_mac` binds version/method/controller id/HKDF salt/Argon2 params/nonces/ciphertexts; unauthenticated files and Connect restores are rejected. Legacy opt-in (`allow_legacy` / `allow_unauthenticated`) only permits one operator-confirmed re-sign and never relaxes policy. Lockout state persists in `unlock_state.json` (0600) and is bounded on reload. Remaining: master-key rotation, and an auth-key recovery design so fresh-hardware DR does not need the confirmation flag. |
| Node session tokens | `ozma-auth/src/token.rs`: OS-generated nonce and HMAC-SHA-256 with issuer/verifier shared secret; `iss`/`aud`/`kid`/`purpose` policy plus node/session/client bindings are enforced. | **Implemented:** `st3-hs256` prefix included in authenticated bytes; `st2-hs256` and the old envelope are rejected with no dual-read. The verifier requires exact issuer/audience/key-id/purpose, supports `{kid -> secret}` rotation with retired-key rejection, and the node enables a bounded nonce replay cache. Stateless verifiers still rely on short TTLs. |
| Controller login and delegated credentials | `controller/auth.py`, `idp.py`, `mobile_enrollment.py`, `sharing.py`: controller Ed25519 JWT signing, enrollment/guest tokens and external OIDC. | **Implemented for JWT/OIDC key separation:** `auth.load_jwt_keypair()` loads `state/controller-jwt.key` (or `OZMA_JWT_KEY_FILE`), generates it on first use and wraps it AES-256-GCM under the controller master key; JWT creation, HTTP/WS verification and IdP `kid`/JWKS use only this key, never the mesh CA or controller identity. A raw operator-provisioned 32/64-byte Ed25519 file is accepted only at mode `0600`. Existing JWTs signed by the shared mesh key become invalid on first start after the upgrade (logged). Remaining: rotation with overlapping `kid` publication, revocation of outstanding tokens, and the same purpose separation for enrollment/guest token secrets. |
| Legacy control/HID packets | `ozma-crypto/src/{keys,kdf,packet}.rs`, `controller/{session,transport}.py`: X25519, Ed25519, HKDF/HMAC-SHA-256, XChaCha20-Poly1305 and replay state. | **Implemented fail-closed for the controller legacy UDP path:** PyNaCl is mandatory for key generation and AEAD (missing PyNaCl raises `CryptoConfigError` at `SessionManager` startup), the unencrypted HMAC-only mode and `OZMA_ALLOW_INSECURE_TRANSPORT` opt-in are removed, and `controller/hid.py` drops/counts HID events when no authenticated session exists instead of sending plaintext. Retire the remaining custom packet protection on paths already served by authenticated QUIC; inventory the rollback-only callers before removal. |
| Connect DataChannel | `ozma-client/src/{service_channel_crypto,connect_key_store}.rs`, `ozma-controller-service/src/adapter_handshake.rs`: ephemeral X25519, Ed25519 proofs, transcript-bound HKDF/HMAC and AEAD. | Coordinate client, adapter and private Connect contracts. Prefer a standard authenticated channel; qualify relay end-to-end trust before deleting the current protection. |
| Connect native QUIC tunnel | `ozma-client/src/connect_tunnel.rs` dials through the mesh QUIC connector. | The client now requires the hybrid group. A private relay that only offers classical exchange cannot connect; update and test the relay in lockstep. |
| Mesh discovery and private PKI | `ozma-mesh/src/{discovery_auth,mesh_ca,quic_tunnel,revocations}.rs`, `controller/{mesh_ca,mesh_enrollment,mesh_revocations}.py`: cluster Ed25519 advertisements; ECDSA P-256 X.509 and revocation signatures; SHA-256 certificate identifiers. | **Implemented:** every CSR signature requires a one-time token bound to the node id and CSR SPKI SHA-256 (`mesh-enrollment-tokens.json`, digest-only `0600`, expiry, single use); nodes take it from `--mesh-enrollment-token`/`0600` file and never use the persistent bearer token for issuance, skipping CSR/certificate requests entirely when absent; node ids are lowercase DNS labels; CA rotation stages/fsyncs the new pair before archive and install; the overlap deadline is enforced at handshake time; mesh TLS 1.3 session tickets/resumption are disabled so revocation is rechecked on every connection; feeds are verified against every trusted CA, merged additively with fingerprints global and serials issuer-scoped, and anti-rollback state (`mesh-revocation-state.json`, `0600`) rejects replayed/future/stale feeds; applying a feed closes revoked active links; revocation feeds are dual-signed with current + previous CA during overlap and either valid signature is accepted; malformed revocation stores fail closed. Test rotation crash recovery, dual-signed feeds, stale feed handling and revocation end to end. Environment-backed revocation out of scope. |
| Artifacts and software trust | `ozma-device-ir/src/artifact.rs`, `ozma-component/src/{distribution,update_contract,signing}.rs`, `controller/{asset_trust,node_component_distribution,ota_envelope,update_manager}.py`, `scripts/display_keys.py`: signing and verification paths, canonical content digests and publisher keys. | **Implemented:** Device IR artifact/catalog format 2 uses ML-DSA-65 with distinct authenticated domains and a signed profile suite byte; version 1 Ed25519 artifacts are rejected with a typed error, and daemon external/assigned activation fails closed unless the explicit unsigned development override is set. Component release/catalog schema 2 and device-update contract 2 sign `domain \|\| 0 \|\| suite \|\| u32(key-id length) \|\| key-id \|\| canonical_json`; they carry a signed `signature_algorithm` and use an algorithm-tagged `SigningTrustStore` supporting Ed25519 and ML-DSA-65. Schema 1 is accepted only when `allow_legacy_v1` is explicitly enabled, and re-labelling a legacy signature as v2 is rejected. Controller node-component distribution emits the same v2 catalog framing and the same payload field order as Rust `serde_json`. **Controller A/B OTA uses `ozma-ota-v2`:** the versioned envelope binds algorithm, key id, channel, release id, version, SHA-256 and issued/expiry; Ed25519 and ML-DSA-65 are supported, raw Ed25519 `.sig` files require `OZMA_OTA_ALLOW_LEGACY_SIGNATURES=1`, and expired/rollback envelopes are rejected before download. **Firmware manifests** have an algorithm-tagged detached signature verified by `ozma-firmware-core` against an injected trust store; platform loader wiring remains. Remaining: distribute/rotate the new keys per algorithm profile and remove legacy v1/raw paths after the overlap window. |
| Display asset signing | `scripts/display_keys.py`, `controller/asset_trust.py`: ML-DSA-65 signatures over a versioned display-asset domain, keyed by `key_id`/algorithm; index and pack-manifest signatures are required when the trust store contains only ML-DSA keys. Legacy explicitly trusted Connect keys remain verifiable until their cutover. |

| Local secrets and recordings | `controller/{key_store,camera_recording,cloud_backup,connect,pairing,key_at_rest}.py`: Argon2id, HKDF, ChaCha20-Poly1305, AES-GCM and NaCl SecretBox across different stores. | **Implemented for cloud backup:** authenticated v2 AES-256-GCM/HKDF-SHA-256 OAuth credentials and encrypted rclone configuration use separate persistent mode-0600 keys, independent of mesh identity. Restore each key with its corresponding ciphertext. Reprovision legacy credentials and rclone remotes at cutover; there is no fallback reader. **Implemented for controller identity keys:** `pairing.MeshCA` stores the mesh CA and controller identity keys as separate AES-256-GCM envelopes (`purpose` bound as AAD) in `mesh_registry.json`; the master key is a generated `state/controller-master.key` (`0600`) or an operator master-key/passphrase file (`OZMA_CONTROLLER_MASTER_KEY_FILE` / `OZMA_CONTROLLER_KEY_PASSPHRASE_FILE`). Plaintext registries fail closed until the one-time `OZMA_CONTROLLER_ALLOW_PLAINTEXT_KEY_MIGRATION=1` run; the legacy passphrase CA format is migrated with `initialise(passphrase)`. Missing/wrong/tampered masters raise typed errors and never regenerate. Key rotation/re-wrapping of all envelopes remains open. |
| Camera recording segments and backend credentials | `controller/camera_recording.py`, `controller/key_store.py`: ChaCha20-Poly1305 segment envelopes under `HKDF(master, "ozma:v1:footage")`; AES-256-GCM/HKDF-SHA-256 storage credentials under a dedicated `recording_credentials.key`. | **Implemented fail-closed v2:** segment envelopes carry the versioned profile `ozma:camera-segment:v2:chacha20poly1305:aad` and authenticate policy id, segment id, recording timestamp and key id as associated data on encrypt and decrypt; ciphertext swaps between policies/segments are rejected. Encrypted policies abort the job/upload with a typed `CameraRecordingCryptoError` when the footage key is unavailable, so plaintext is never uploaded under an encrypted policy. S3/access keys and other backend secrets are sealed individually in `policies.json`; a plaintext file is migrated once on load, and unavailable or unsafe `0600` key files raise `CredentialMigrationRequiredError`/`CredentialKeyUnavailableError`. Remaining: footage-key rotation/re-encryption tooling, offline restore CLI, and an external audit of the envelope/profile versioning. |
| Content and audit integrity | `ozma-sync`, `ozma-display-definition`, `ozma-display-ir`, `ozma-firmware-core`, `controller/audit_log.py`: BLAKE3/SHA-256 content IDs, artifact digests and audit chaining. | **Implemented for controller audit:** v2 entries hash every persisted field (including severity, `prev_hash` and version) with full SHA-256 or HMAC-SHA-256; a `0600` per-file head sidecar records head/size/count/key boundary so restarts continue the chain and full-chain verification from genesis detects prefix/tail truncation and head changes. Logs/state are `0600` in a `0700` directory with `O_APPEND` + `fsync`; keyed mode uses `OZMA_AUDIT_HMAC_KEY_FILE` (owner-only, 32+ bytes) and fails closed if the key is missing, wrong or downgraded. Legacy v1 files verify and are reported as unauthenticated for severity/`prev_hash`. Remaining: external head anchoring or remote shipping for whole-file plus state replacement, key rotation, and end-to-end evidence collection. A content digest or unkeyed log chain does not authenticate a publisher. |

## External protocol and platform boundaries

| Boundary | Current policy and migration gate |
|---|---|
| Native QUIC/TLS and WebTransport | **Implemented for native userspace sessions, mesh QUIC, and WebTransport HTTP/3:** TLS 1.3 requires `X25519MLKEM768` with no classical-only fallback. Automatic native session selection uses userspace, and explicit kernel selection is rejected. Existing native certificate validation is unchanged. WebTransport retains its ECDSA P-256 TLS identity and SHA-256 certificate pin (`serverCertificateHashes` in browsers); the hybrid requirement applies to key exchange. Android and kernel TLS need separate qualification. Mesh transport selection can still choose WireGuard; a WireGuard link does not inherit the QUIC profile. |
| TURN and STUN | `ozma-turn/src/{crypto,message}.rs`, `controller/turn_credentials.py`: MD5 credential derivation, HMAC-SHA-1 default message integrity, explicit RFC 8489 HMAC-SHA-256 message integrity and separate coturn shared-secret credential issuance. | **Implemented:** authenticated success requires the selected MESSAGE-INTEGRITY profile, only a final FINGERPRINT may follow it, the header length must end at those attributes, and a present FINGERPRINT is verified on TURN responses and STUN Bindings. Missing integrity, appended attributes, a truncated/overlong header and a bad fingerprint are rejected with negative tests. `IntegrityProfile::Sha256` is explicit, covered by the corrected RFC 8489 Appendix B.1 erratum vector and fake-server interop; a SHA-1-only server returns typed `UnsupportedIntegrityProfile` instead of falling back. Controller credentials bind `<expiry>:<subject>:<realm>`, require >=32 random secret bytes from env/`_FILE`, accept current+previous rotation, and verify subject/realm before the constant-time MAC before expiry; `hmac-sha256` credential derivation is explicit only. TURN URL/transport parse errors redact URLs and credentials. Remaining: interop-test the SHA-256 message-integrity profile against actual coturn builds and confirm whether the deployed relay supports SHA-256 shared-secret derivation; stock coturn `use-auth-secret` remains HMAC-SHA1. |
| Session certificate pins | `ozma-client/src/{cert,session}.rs`: SHA-256 of the node DER certificate carried by QUIC descriptors and candidates. | **Implemented fail-closed:** QUIC descriptors and candidates must carry a well-formed 64-hex SHA-256 pin; a missing, empty or malformed pin is a typed `client.certificate-pin` error before any connection is attempted. The HTTP transport-info path keeps its explicit optional-pin check because it carries the DER and pin in one response. |

| WireGuard, SSH and Android | `ozma-mesh`, `ozma-auth/src/ssh.rs`, `android/app/src/main/kotlin/labs/ozma/android/crypto`: WireGuard protocol suite, OpenSSH delegation, Keystore P-256 identities and AES-GCM wrapping, with platform-dependent availability. Select or replace whole protocols/providers without redefining their wire algorithms. |
| Media and integrations | Browser/GStreamer WebRTC and DTLS-SRTP, Moonlight/Sunshine pairing and streaming, external HTTPS/OIDC and cloud-provider OAuth/SigV4. Document actual negotiated algorithms and external mandate by deployment target; keep these out of Ozma application-profile negotiation. |

The main cutover passed direct native QUIC, classical-only and wrong-certificate
rejection, mesh QUIC with pinned and CA-issued identities, and the five live
coturn/TLS matrix rows. The TURN/TLS hop retains coturn's TLS profile; the
end-to-end QUIC inside the relay requires hybrid exchange. Real rclone verified
that encrypted configuration survives a controller agent restart. These
checks do not establish on-device performance.

Headless Chromium **159.0.8154.6** connected to the hybrid-only WebTransport
listener, sent a control payload over a bidirectional stream, and rejected a
flipped SHA-256 certificate pin. Because the listener offers only one TLS
group, the successful handshake requires `X25519MLKEM768`. A classical-only
Rust client with the correct pin was rejected with `NoKxGroupsInCommon`.
Chromium **145.0.7632.6** failed with the same error. Browsers whose QUIC stack
does not offer that group cannot open a session; Firefox and Safari are unverified.

## Verification and remaining work

### Cross-language crypto fixtures

`tests/fixtures/crypto/` holds pinned vectors shared by the Python reference,
the Rust crates and the Android JVM tests. Each consumer reads the same bytes;
changing a domain, field order or MAC input requires updating the fixture and
all consumers in one change.

| Vector | Fixture | Consumers and negative coverage |
|---|---|---|
| XChaCha20-Poly1305 packet | `aead-packet-v1.json`: key, nonce seed, counter, packet type, plaintext, complete packet hex | `ozma-crypto` asserts the full packet and decrypts it; `tests/unit/test_crypto_vectors.py` calls `controller/transport.py` and matches the same packet. Tampered MAC and AAD are rejected in Rust. |
| `st3-hs256` session token | `session-token-st3-hs256-v1.json`: secret, canonical claims JSON, payload, MAC and complete token | `ozma-auth` asserts the issued token, authenticated prefix and MAC against the fixture; Python recomputes the HMAC over the same claims bytes. The profile string is authenticated, so `st2-hs256`, unknown profiles and the legacy envelope remain rejected. |
| Mesh revocation feed | `revocation-feed-v1.json`: current and previous CA DER, dual-signed feed, revoked fingerprint and serial | `ozma-mesh` verifies the current signature, the previous-CA signature and the merged view; Python re-derives the controller canonical body and verifies both ECDSA signatures. Rust negative cases cover payload/hash/signature tampering, wrong CA, stale/future windows and `mesh-revocation-state.json` replay rejection. |
| ML-DSA-65 Device IR artifact | `device-ir/si7021.signed.device-artifact.json` plus `ozma-vector-key-1.pub.hex`, signed with the documented test seed | `ozma-device-ir` pins the public key, verifies the artifact and rejects tampered `signed_at`, signature, key id and wrong/unknown keys. `ozma-device-verify` and `scripts/verify-device-artifacts.sh` apply the same trust policy to `dist/device-ir`. |
| Mobile renewal proof | `mobile-renew-proof-v1.json`: canonical newline-delimited payload, SPKI and ECDSA P-256 proof | `tests/unit/test_crypto_vectors.py` rebuilds the payload with `build_renew_proof_payload` and verifies the signature; the Android `RenewalProofTest` loads the same file from the repository root. A substituted device id fails verification. |

CI runs these in the `crypto-vectors` job in `.github/workflows/ci.yml`:
`cargo test -p ozma-crypto -p ozma-auth -p ozma-mesh -p ozma-device-ir`,
the Python fixture tests, and
`bash scripts/verify-device-artifacts.sh --fixtures`. The Android workflow
triggers on fixture changes and runs `RenewalProofTest` through the Gradle unit
tests. The device IR release workflow verifies every signed artifact against
the derived public anchor before uploading it.

### Display asset signing

`scripts/display_keys.py generate` defaults to `ml-dsa-65-v1` with an
ML-DSA-capable `cryptography` installation (tested with 50.0.2). Provision the
resulting public JSON key in `OZMA_DISPLAY_TRUST_KEYS`; use `sign-index` or
`sign-manifest` with the new private PEM. The signature covers the ASCII
domain `ozma-display-asset-signature-v1`, a zero byte, canonical JSON with
`algorithm`, `key_id` and `kind` (`index` or `manifest`), another zero byte,
and the existing canonical unsigned document. A bare ML-DSA signature is
rejected. Existing Connect assets remain verifiable using their explicitly
trusted legacy keys; to require ML-DSA, configure only the ML-DSA key.

Connect supports the same signed index profile as of `cbb110ed6`. Provision
the controller's public key before selecting the matching private key in
`OZMA_CONNECT_ASSET_SIGNING_KEY` and set `OZMA_CONNECT_ASSET_SIGNING_KEY_ID`
to the same key ID. A local Connect HTTP test passed Ozma's signature-required
index sync and conditional GET. Key rotation changes the HTTP cache validator
even if the index entries are unchanged. Connect's index route does not serve
pack archives. The controller's archive-download regression accepts an
ML-DSA-signed ZIP served through the repository transport and rejects a modified
manifest. Deployment against the actual archive host remains unverified.

### Transport verification

The baseline `Cargo.lock` resolves `rustls` 0.23.38, `ring` 0.17.14,
`rustls-webpki` 0.103.11, `rcgen` 0.13.2/0.14.10, `x509-parser`
0.16.0/0.18.1, `boringtun` 0.7.1, `ed25519-dalek` 2.1.1,
`x25519-dalek` 2.0.1, `chacha20poly1305` 0.10.1, `aes-gcm` 0.10.3,
`hkdf` 0.12.4, `hmac` 0.12.1, `sha2` 0.10.9/0.11.1, and `blake3`
1.8.7. The legacy TURN path resolves `sha1` 0.10.7 and `md-5` 0.10.6.
There is no `aws-lc-rs` entry in this lockfile. These are resolution
facts, not claims about which packages are linked on every target.
This branch updates `rustls-webpki` to 0.103.17 for upstream certificate
verification fixes and adds `aws-lc-rs` 1.19.0 to native session builds.
The native session TLS client and server both advertise exactly one group,
`X25519MLKEM768`. Successful direct and relayed handshakes between them require
that group. The separate host TLS probe also read the negotiated group directly.

1. Complete the bill of materials from resolved Cargo features for each release target, Python and JavaScript package graphs, Android/OS crypto providers, container images and SDK/private service peers. Record actual provider versions, trust source, key ownership, storage, rotation and test evidence. A dependency in a lockfile does not prove a runtime path uses it.
2. Qualify native hybrid TLS on desktop release builds, Android and SBC/RISC-V; measure handshake size, retry/fragmentation and latency. Qualify browser and kernel separately.
3. Version the remaining Ozma envelopes and publish cross-language vectors for authorization and signed artifacts. Bind version and suite inside the authenticated transcript. Reject unsupported formats without retrying under a weaker profile. Replace long-lived signing keys after verifier and size qualification.

Primary references: [NIST IR 8547 (final, October 2026)](https://csrc.nist.gov/pubs/ir/8547/final), [FIPS 203](https://csrc.nist.gov/pubs/fips/203/final), [FIPS 204](https://csrc.nist.gov/pubs/fips/204/final), [FIPS 205](https://csrc.nist.gov/pubs/fips/205/final), [RFC 10024](https://www.rfc-editor.org/info/rfc10024) for the TLS hybrid groups, [RFC 8489](https://www.rfc-editor.org/rfc/rfc8489), and [RFC 9106](https://www.rfc-editor.org/rfc/rfc9106). The configured single-lane PyNaCl password profile is an Ozma policy, not the RFC's four-lane recommended configuration.

## F4 and R3 compatibility exercise

For each supported artifact type keep a signed fixture from the previous
release, a current fixture and a deliberately incompatible test fixture. Record
algorithm, key identity, policy revision and the exact verifier used by
installer, controller and node.

Exercise upgrade and rollback at each supported trust epoch with online and
offline policy inputs. Require explicit rejection or an identified compatibility
path. Verify revoked grants cannot be restored by cached decisions. Compare
verification cost and invalidate cached results on policy or trust changes.
