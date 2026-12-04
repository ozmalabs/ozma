# Cryptography inventory and cutover plan

Source baseline: `7876a7915`, with the first cutovers described below. This is a source-level inventory of known Ozma crypto boundaries. Build-feature, private-service, and device-runtime coverage still need verification.

## Replaceable Ozma formats

| Boundary | Implementation and trust | Cutover |
|---|---|---|
| Controller password records | `controller/auth.py`, `users.py`: PyNaCl Argon2id, with an earlier PBKDF2 fallback. Stored PHC record contains its own salt and parameters. | **Implemented:** Argon2id v19, 64 MiB, three passes, one lane. Reject old and out-of-policy records; regenerate configured hashes and reset accounts as needed. Measure concurrent authentication memory separately. |
| Controller master key store | `controller/key_store.py`: Argon2id-wrapped master key, HKDF-SHA-256 subkeys, ChaCha20-Poly1305; blob HMAC-SHA-256 keyed by controller-local `blob_auth.key`. | **Implemented:** blob version/method pinned; required field lengths and 64 KiB cap checked before KDF/AEAD; Argon2 policy `t` 2–10, `m` 64 MiB–1 GiB, `p` 1–16; canonical `blob_mac` binds version/method/controller id/HKDF salt/Argon2 params/nonces/ciphertexts; unauthenticated files and Connect restores are rejected. Legacy opt-in (`allow_legacy` / `allow_unauthenticated`) only permits one operator-confirmed re-sign and never relaxes policy. Lockout state persists in `unlock_state.json` (0600) and is bounded on reload. Remaining: master-key rotation, and an auth-key recovery design so fresh-hardware DR does not need the confirmation flag. |
| Node session tokens | `ozma-auth/src/token.rs`: OS-generated nonce and HMAC-SHA-256 with issuer/verifier shared secret; node/session/client bindings are application checks. | **Implemented:** `st2-hs256` prefix included in the authenticated bytes; reject the old envelope. Future profiles require an explicit verifier policy and key-rotation design. |
| Controller login and delegated credentials | `controller/auth.py`, `idp.py`, `mobile_enrollment.py`, `sharing.py`: controller Ed25519 JWT signing, enrollment/guest tokens and external OIDC. | Separate signing keys by purpose; pin algorithms and issuer/audience in policy. Verify external JOSE algorithms against issuer metadata. Use OS randomness for opaque tokens. |
| Legacy control/HID packets | `ozma-crypto/src/{keys,kdf,packet}.rs`, `controller/{session,transport}.py`: X25519, Ed25519, HKDF/HMAC-SHA-256, XChaCha20-Poly1305 and replay state. | **Implemented fail-closed for the controller legacy UDP path:** PyNaCl is mandatory for key generation and AEAD (missing PyNaCl raises `CryptoConfigError` at `SessionManager` startup), the unencrypted HMAC-only mode and `OZMA_ALLOW_INSECURE_TRANSPORT` opt-in are removed, and `controller/hid.py` drops/counts HID events when no authenticated session exists instead of sending plaintext. Retire the remaining custom packet protection on paths already served by authenticated QUIC; inventory the rollback-only callers before removal. |
| Connect DataChannel | `ozma-client/src/{service_channel_crypto,connect_key_store}.rs`, `ozma-controller-service/src/adapter_handshake.rs`: ephemeral X25519, Ed25519 proofs, transcript-bound HKDF/HMAC and AEAD. | Coordinate client, adapter and private Connect contracts. Prefer a standard authenticated channel; qualify relay end-to-end trust before deleting the current protection. |
| Connect native QUIC tunnel | `ozma-client/src/connect_tunnel.rs` dials through the mesh QUIC connector. | The client now requires the hybrid group. A private relay that only offers classical exchange cannot connect; update and test the relay in lockstep. |
| Mesh discovery and private PKI | `ozma-mesh/src/{discovery_auth,mesh_ca,quic_tunnel,revocations}.rs`, `controller/{mesh_ca,mesh_enrollment,mesh_revocations}.py`: cluster Ed25519 advertisements; ECDSA P-256 X.509 and revocation signatures; SHA-256 certificate identifiers. | **Implemented:** every CSR signature requires a one-time token bound to the node id and CSR SPKI SHA-256 (`mesh-enrollment-tokens.json`, digest-only `0600`, expiry, single use); nodes take it from `--mesh-enrollment-token`/`0600` file and never use the persistent bearer token for issuance, skipping CSR/certificate requests entirely when absent; node ids are lowercase DNS labels; CA rotation stages/fsyncs the new pair before archive and install; the overlap deadline is enforced at handshake time; mesh TLS 1.3 session tickets/resumption are disabled so revocation is rechecked on every connection; feeds are verified against every trusted CA, merged additively with fingerprints global and serials issuer-scoped, and anti-rollback state (`mesh-revocation-state.json`, `0600`) rejects replayed/future/stale feeds; applying a feed closes revoked active links; revocation feeds are dual-signed with current + previous CA during overlap and either valid signature is accepted; malformed revocation stores fail closed. Test rotation crash recovery, dual-signed feeds, stale feed handling and revocation end to end. Environment-backed revocation out of scope. |
| Artifacts and software trust | `ozma-device-ir/src/artifact.rs`, `ozma-component/src/{distribution,update_contract}.rs`, `controller/{asset_trust,update_manager}.py`, `scripts/display_keys.py`: signing and verification paths, canonical content digests and publisher keys. | Device IR artifact/catalog format 2 uses ML-DSA-65 with distinct authenticated domains and a signed profile suite byte; version 1 Ed25519 artifacts are rejected with a typed error, and daemon external/assigned activation fails closed unless the explicit unsigned development override is set. **Controller A/B OTA is fail-closed:** a missing or malformed `ota_signing.pub` disables the update manager, every update requires a strict-base64 64-byte Ed25519 signature, and `dd` runs only after SHA-256 and signature verification. Remaining: replace the unversioned raw-artifact-bytes payload with a versioned, domain-separated envelope (coordinate `sign_release.py`, the CI `sign-ota` job and `UpdateManager`), and migrate the controller OTA signature algorithm from Ed25519. Component and display release signatures, and firmware verifier qualification remain open. |
| Display asset signing | `scripts/display_keys.py`, `controller/asset_trust.py`: ML-DSA-65 signatures over a versioned display-asset domain, keyed by `key_id`/algorithm; index and pack-manifest signatures are required when the trust store contains only ML-DSA keys. Legacy explicitly trusted Connect keys remain verifiable until their cutover. |

| Local secrets and recordings | `controller/{key_store,camera_recording,cloud_backup,connect,pairing}.py`: Argon2id, HKDF, ChaCha20-Poly1305, AES-GCM and NaCl SecretBox across different stores. | **Implemented for cloud backup:** authenticated v2 AES-256-GCM/HKDF-SHA-256 OAuth credentials and encrypted rclone configuration use separate persistent mode-0600 keys, independent of mesh identity. Restore each key with its corresponding ciphertext. Reprovision legacy credentials and rclone remotes at cutover; there is no fallback reader. Key rotation and the other stores remain open. |
| Content and audit integrity | `ozma-sync`, `ozma-display-definition`, `ozma-display-ir`, `ozma-firmware-core`, `controller/audit_log.py`: BLAKE3/SHA-256 content IDs, artifact digests and audit chaining. | **Implemented for controller audit:** v2 entries hash every persisted field (including severity, `prev_hash` and version) with full SHA-256 or HMAC-SHA-256; a `0600` per-file head sidecar records head/size/count/key boundary so restarts continue the chain and full-chain verification from genesis detects prefix/tail truncation and head changes. Logs/state are `0600` in a `0700` directory with `O_APPEND` + `fsync`; keyed mode uses `OZMA_AUDIT_HMAC_KEY_FILE` (owner-only, 32+ bytes) and fails closed if the key is missing, wrong or downgraded. Legacy v1 files verify and are reported as unauthenticated for severity/`prev_hash`. Remaining: external head anchoring or remote shipping for whole-file plus state replacement, key rotation, and end-to-end evidence collection. A content digest or unkeyed log chain does not authenticate a publisher. |

## External protocol and platform boundaries

| Boundary | Current policy and migration gate |
|---|---|
| Native QUIC/TLS and WebTransport | **Implemented for native userspace sessions and mesh QUIC:** direct and TURN-relayed TLS 1.3 use the shared `ozma-crypto` hybrid-v1 provider and require `X25519MLKEM768`. Automatic session selection uses userspace, and explicit kernel selection is rejected. Existing certificate validation is unchanged. **WebTransport is an explicit classical browser profile:** `wtransport`'s ring defaults and ECDSA P-256 identity, pinned with the W3C `serverCertificateHashes` SHA-256 digest; it does not negotiate `X25519MLKEM768` and must not be described as hybrid. The crate has no certificate-validation bypass feature or API. Android and kernel TLS need separate qualification. Mesh transport selection can still choose WireGuard; a WireGuard link does not inherit the QUIC profile. |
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
