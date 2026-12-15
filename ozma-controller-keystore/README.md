# ozma-controller-keystore

Controller core key store, plan node C4
(`docs/controller-capability-migration-plan.md`, Lane C: "Key store and
key-at-rest as scoped secret handles; JWT, controller identity, mesh CA and
audit HMAC keys behind it; JWT rotation with overlapping kids and
revocation; re-wrap command; node-token seal API for C2").

Status: development. The Python controller stays the production default and
keeps reading and writing the same files.

## Why a crate

The store is its own crate rather than a module of `ozma-controller-auth`:

* Several core components need it and not each other: auth (C1), the node
  registry (C2, node tokens at rest), state import (C5), the legacy shims
  (C6) and `ozmad` leases (O2). C2 should not have to pull in auth's users,
  sessions and axum routes to seal a token.
* The key-bytes boundary is a crate boundary. Master keys, decrypted
  envelopes and secret keys are `pub(crate)`; nothing outside this crate,
  auth included, can reach them, and the few exposures are named functions
  (below).
* Auth now depends on the store (`ozma-controller-auth` → this crate), not the
  reverse. `pyjson` moved here because the store writes the same Python JSON
  forms (`key.json`, `unlock_state.json`, envelopes, the registry); auth
  re-exports it.

## Formats read and written unchanged

| Module | Python | Files |
|---|---|---|
| `at_rest` | `key_at_rest.py` | Master: `OZMA_CONTROLLER_KEY_PASSPHRASE_FILE` (scrypt N=2^14, r=8, p=1 per envelope, ≥16 bytes), `OZMA_CONTROLLER_MASTER_KEY_FILE` (raw 32 bytes, HKDF-SHA-256 `ozma:controller-master-key:v1` when longer), or `state/controller-master.key` (generated only for a first key). Both variables set: `master_key_config_invalid`. AES-256-GCM envelopes `{version, alg, kdf, purpose, salt, nonce, ct}`, AAD `ozma:controller-key-at-rest:v1\0 purpose \0 kdf \0 salt`. `O_NOFOLLOW` reads refusing group/other bits; 0600 temp file, fsync, rename, directory fsync. |
| `zk_store` | `key_store.py` | `key_data/key.json` v1, methods `password` / `export` / `none`; field lengths (hkdf_salt 32, nonces 12, verify_ct 30, argon2_salt 16, key_ct 48), 64 KiB cap, 4096-char base64 fields, 256-char controller ID; Argon2id `t` 2–10, `m` 65536–1048576 KiB, `p` 1–16, `m ≥ 8p`, all before any KDF; `blob_mac` = HMAC-SHA-256(`blob_auth.key`, `ozma:keyblob:auth:v1\0` ‖ canonical JSON of the 12 fields); legacy unauthenticated blobs only with `allow_legacy` (re-signed once); `unlock_state.json` lockout (5 failures, 300 s, never restored longer); ChaCha20-Poly1305 KEK wrap and verify blob; subkeys `HKDF(master, hkdf_salt, "ozma:v1:<purpose>")`. Export: 24 BIP39 words, or the single hex token `key_store.py` uses without `mnemonic`. |
| `registry` | `pairing.MeshCA` | `mesh_registry.json`: `mesh_ca.private_key_enc` (purpose `mesh-ca`) and `controller.private_key_enc` (purpose `mesh-controller-id`), 64-byte libsodium keys matching the stored public key. Legacy plaintext or passphrase entries: `plaintext_key_migration_required` (the Python migration converts them). |
| `jwt_ring` | `auth.load_jwt_keypair`, `idp.jwks` | `state/controller-jwt.key` (`OZMA_JWT_KEY_FILE`): envelope `jwt-signing`, or a raw 32/64-byte operator key at 0600; generated when missing. `kid` = first 16 hex of SHA-256(public key). |
| `mesh_x509::ca` (import, export) | `mesh_ca.MeshCaIssuer` | `OZMA_MESH_CA_DIR`: `mesh-ca.cert.pem`, `mesh-ca.key.pem` (PKCS#8 PEM), staged `mesh-ca.next.{cert,key}.pem`, `mesh-ca.previous.{cert,key}.pem`, `mesh-ca.rotation.json` (`json.dumps(state, sort_keys=True)`). Read as `initialise` loads it (a complete staged pair is current, a lone staged file is ignored, the previous key only while the overlap is active), never modified. The reverse export writes the same files byte for byte (C4.1 below). |
| `audit_key` | `audit_log._load_hmac_key` | `OZMA_AUDIT_HMAC_KEY_FILE`: regular, 0600, 32 bytes to 64 KiB; `key_id` = SHA-256(`ozma-audit-key-id:` ‖ key)[:16]. |

## New formats

All new formats use the A6 crypto suite (`ozma-crypto-suite`, sdk-a5
`92d81b1`): its default providers, the SDK default policy, the
`algorithm-id-v1` framing.

* **Root** `state/controller-keystore.key`: a `key_at_rest` envelope
  (purpose `controller-keystore-root`) of 32 random bytes, with
  `state/controller-keystore.json` (`root_key_id`). Created on first use, never
  replaced: if the metadata exists and the root is missing or does not
  decrypt, opening fails.
* **Secret keys**: `HKDF-SHA-256(salt "ozma:controller-keystore:v1", root,
  "secret\0" ‖ name ‖ "\0" ‖ purpose)`.
* **Sealed data**: `{"v":1,"alg":…,"kid":…,"nonce":…,"ct":…}`. `alg` is the
  policy's preferred implemented AEAD (XChaCha20-Poly1305 today); opening
  accepts any AEAD the policy allows. AAD binds `secret`, `alg`, `kid` and the
  caller's AAD.
* **JWT ring** `<jwt key>.ring.json`: retired public keys with
  `verify_until`. **Deny-list** `<jwt key>.revoked.json`: `{jti, exp}`,
  `{token_sha256, exp}`, `{sub, not_after_iat, exp}`.
* **Re-wrap journal** `state/controller-keystore-rewrap.json`.
* **X.509 mesh CA** `state/mesh-ca-x509/` (C4.1): `current.json`
  `{version, certificate_pem, private_key_enc}`, `previous.json` (plus
  `overlap_until`, key `null` outside the overlap), `next.json` while a
  rotation is staged. `private_key_enc` is a `key_at_rest` envelope (purpose
  `mesh-ca-x509`) of the PKCS#8 DER key, so `rewrap` covers it and Python's
  `key_at_rest.decrypt_private_key` opens it.

## API

`KeyStore::open(KeyPaths::from_env(controller_dir), KeyStoreOptions)` opens
the JWT key (generating it as `load_jwt_keypair` does), the registry keys
(read-only, re-read when the file changes), `key_store.py`'s store (locked)
and the audit key. Opening writes no new file; the root is created on first
use.

| Rust | What |
|---|---|
| `jwt()` → `JwtKeyRing` | `sign_token(payload_b64, include_kid)` (only JWS with the ring's header), `verification_keys(kid, now)`, `keys`, `jwks`, `rotate(now)`, `refresh` |
| `revocations()` → `RevocationList` | `revoke_token`, `revoke_jti`, `revoke_subject`, `is_revoked` (fails closed on a broken file) |
| `sign(&SignDomain)` | controller identity / mesh CA signatures (below) |
| `public_keys(now)`, `public_key(CoreKey)` | public keys only |
| `zk()` → `ZkStore` | `status`, `unlock_password`, `unlock_export`, `lock`, `init_*`, `subkey_id` |
| `node_tokens()` → `NodeTokenSealer` | `seal(node, token)`, `unseal(node, sealed)`, `lookup_digest(token)` |
| `audit_key()` → `AuditKey` | `key_id`, `expose_to_audit_chain` |
| `rewrap::rewrap`, `rewrap::recover` | master rotation |

`KeystoreService` serves the core contract (`org.ozma.controller.core` 1):

| Method | Arguments → result |
|---|---|
| `secrets.open` | `{lease, operations: [seal, unseal, mac], ttl_ms?}` or `{key: controller-identity \| mesh-ca \| mesh-ca-x509, operations: [sign], ttl_ms?}` → `{handle, secret, operations, expires_at_ms, algorithm, key_id}` |
| `secrets.derive` | `{lease, purpose, operations, ttl_ms?}` → handle |
| `secrets.seal` | `{handle, plaintext_b64 (≤16 KiB), aad_b64?}` → `{sealed, algorithm, key_id}` |
| `secrets.unseal` | `{handle, sealed, aad_b64?}` → `{plaintext_b64}` |
| `secrets.seal`, streamed (C4.2) | `streamed: true`, `{handle, content_length (≤1 GiB), aad_b64?}` and the plaintext as data frames → with `response_stream` `{streamed: true, algorithm, key_id, sealed_format: nonce-ct \| json-v1, sealed_length}` and the sealed bytes as data frames; without, inline `{sealed, …}` up to 16 KiB |
| `secrets.unseal`, streamed (C4.2) | `streamed: true`, `{handle, content_length, aad_b64?}` and the sealed bytes as data frames → `{streamed: true, plaintext_length}` and the plaintext, only after the tag verified; without `response_stream`, inline up to 16 KiB |
| `secrets.mac` | `{handle, key, aad_b64?, data_b64 (≤4 KiB), algorithm: hmac-sha1 \| hmac-sha256}` → `{mac_b64, algorithm, key_id}` (C4.1; `key` from `secrets.seal {usage: "mac-key"}`) |
| `secrets.close` | `{handle}` → `{closed}` (proposed contract addition) |
| `identity.sign` | `{handle, domain: "scoped", label, payload_b64}`, `{handle, domain: "mesh-node-certificate-v1", node_id, public_key_b64, capabilities, not_after}`, `{handle, domain: "mesh-x509-tbs-v1", key_id, tbs_der_b64}` or `{handle, domain: "mesh-revocation-feed-v1", key_id, payload_b64}` → `{signature_b64, key_id, algorithm, domain}` |
| `identity.public_keys` | `{}` → `{keys: [{purpose: jwt \| controller-identity \| mesh-ca \| mesh-ca-x509, algorithm, key_id, public_key_b64, current, verify_until?, certificate_der_b64?, not_after?, can_sign?, overlap_until?}]}` |
| `identity.rotate_mesh_ca` | `{overlap_seconds: 0..=31536000}` → `{key_id, previous_key_id, overlap_until}` (C4.1) |
| `identity.set_mesh_ca_overlap` | same; `conflict` without a previous CA (C4.1) |

Handles: 128-bit random IDs bound to (capability, generation, secret,
operations, expiry). TTL 5 min by default, at most 1 h; 64 per capability.
A foreign or later-generation caller gets `not_found`, as for an unknown
handle. A generation that stops serving loses its handles on the next call
(`LeaseSource` says it is not serving); `capability_unregistered` revokes all.
`lease` must be a `secret` lease in the caller's serving manifest; names
under `core.` are reserved. `sign` is only on core keys, which only
`CoreKey::allowed_callers` may open (identity: msp-it, mesh-connect; mesh CA:
mesh-connect). `cameras.footage` with purpose `footage` is `key_store.py`'s
footage subkey (only while that store is unlocked; `unavailable` otherwise),
sealed as `camera_recording.py` seals (ChaCha20-Poly1305, 12-byte nonce,
caller AAD, `nonce ‖ ct`) with `camera_recording._key_id` as `key_id`.

Streamed seal and unseal (C4.2, `stream`): the single-shot envelope
byte for byte (one AEAD message, one nonce), computed incrementally with
the `chacha20` and `poly1305` crates. `nonce-ct` (camera profile) streams
the raw `nonce ‖ ct ‖ tag` whose base64 is the single-shot `sealed`;
`json-v1` (policy profile) streams the single-shot `sealed` text itself.
The core answers only after the request body's `close` (the ABI ends a
body once its call is answered), so both directions go through a spool:
an unnamed 0600 file in `<state>/keystore-spool` holding only ciphertext.
Unseal verifies the tag over the whole spool before the first plaintext
frame and recomputes it while streaming (a changed spool ends with close
1011). Body length must equal `content_length`; an aborted, lost,
truncated, reordered or tampered body is `invalid_request` with no
plaintext. At most 8 streams at once (`resource_exhausted`). Results:
`ozma-controller/gate/C42-RESULTS.md`.

Signing domains (`signing`):

| Domain | Key | Bytes |
|---|---|---|
| `scoped` | controller identity | `algorithm_id_message("ozma-controller-identity-v1/<caller>/<label>", ed25519, kid, payload)`; the core sets `<caller>` |
| `mesh-node-certificate-v1` | mesh CA | `NodeCertificate.to_bytes()` from typed fields (no NUL or `,`) |
| `SessionInit` (Rust only) | controller identity | `session.py`'s `eph_pub ‖ node_id ‖ f64be(ts) ‖ "controller"` |

The JWT key signs only JWS (the ring builds the header), so it never signs
another domain's bytes.

`ozma-keystore` (operator CLI, `--controller-dir`, environment as the
controller): `status`, `public-keys`, `jwks`, `jwt-rotate [--overlap-secs]`,
`jwt-revoke --token | --sub | --jti`, `rewrap --generate | --master-file |
--passphrase-file | --same | --recover`, `zk-status`, `zk-init-password`,
`zk-init-export`, `zk-unlock`, `audit-key-init`, `sign-node-cert`,
`registry-create` (tests), `node-token-seal`, `node-token-check`.

## Key material that leaves the store

No capability API returns key bytes (`service::tests::no_handle_api_returns_key_material`
checks every method's results for hex, base64 and base64url of every key and
any 8-byte window of one). Inside the core:

| Exposure | To | Why |
|---|---|---|
| `AuditKey::expose_to_audit_chain` | `ozma_controller_auth::audit` | The chain's HMAC over entries and head state; the Python `AuditLogger` shares the raw file, so it cannot be wrapped yet. |
| `NodeTokenSealer::unseal` | C2's node registry | A node bearer token (a credential, not a key) to compare or forward. |
| `ExportWords` from `ZkStore::init_export` | the operator, once | The export method's recovery words are the master key, as in `init_export`. |
| `secrets.unseal` plaintext | the capability that sealed it | Its own data. |
| `KeyStore::mesh_ca_x509_export` (`ozma-keystore mesh-ca-export`) | the operator's directory | Rollback to `mesh_ca.py`: the legacy format is plaintext PKCS#8 PEM (0600 files, 0700 directory). Never on stdout or a capability API. |

The JWT, controller identity, mesh CA and root private keys and both
master keys stay in the crate. Gone: C1's `keyfile` loaded the master key and
the identity key itself.

## C4.1: X.509 mesh CA

`mesh_ca.MeshCaIssuer`'s CA (ECDSA P-256) in the store, for the
mesh-connect port (R-mesh-connect), which builds the to-be-signed bytes and
proposed the API (its README, *Needs from the core*, and its mock core in
`tests/support`). Code: `src/mesh_x509/`.

**Shared code, not a second implementation.** `src/mesh_x509/x509.rs` is
the port's `src/x509.rs` (`4929e3b60`) copied byte for byte (its SHA-256 is
pinned in `mesh_x509::X509_RS_SHA256` and checked by a unit test; change it
in the port and copy it). It builds the CA certificate (`mesh_ca_tbs`, the
`_generate_ca_pair` subject and extensions), parses certificates and CSRs,
and holds the port's `leaf_tbs_policy`. `feed.rs` (canonical body, signature
entry, wire feed) and `csr.rs` (node ID and CSR checks) are the port's
functions copied unchanged; `src/util.rs` holds the port's helpers they use.

**Configuration.** `KeyStoreOptions::mesh_ca_x509`
(`MeshCaX509Options::from_env(controller_dir)` resolves
`OZMA_MESH_CA_ENABLED` / `OZMA_MESH_CA_DIR` as `config.py` does); disabled
by default, so the C0 state comparison and C4's behaviour are unchanged.
When enabled and the store has no CA, first use imports the legacy
directory if it holds a pair, otherwise creates a CA (`initialise`). Opening
the store writes nothing.

**Methods** (mesh-connect only, C4's `CoreKey::allowed_callers` rule):

* `identity.public_keys`: purpose `mesh-ca-x509`, `algorithm
  ecdsa-p256-sha256`, `key_id` = SHA-256 of the certificate DER (the
  legacy `mesh_ca_fingerprint`), `public_key_b64` = SPKI DER,
  `certificate_der_b64`, `not_after`, `current`. The previous CA is listed
  while it exists, with `overlap_until` (`_format_timestamp`'s string) and
  `can_sign` (key kept and overlap active), as the mock core lists it.
* `secrets.open {key: "mesh-ca-x509", operations: ["sign"]}`: a handle under
  C4's rules (caller, generation, TTL, 64 per capability, close).
* `identity.sign` `mesh-x509-tbs-v1` `{key_id, tbs_der_b64}`: current CA
  only (the previous CA: `denied`; unknown `key_id`: `not_found`). Policy
  (`mesh_x509::policy`, `denied` with the reason):
  1. the port's `leaf_tbs_policy`, unchanged: DER TBS, v3,
     ecdsa-with-SHA256, issuer = this CA's subject, validity at most 366 days
     (+600 s), BasicConstraints CA:false and critical, no keyCertSign or
     cRLSign, AKI = this CA's key identifier, no extension x509-parser does
     not know;
  2. the core's rules: notBefore ≥ now − 300 s (`mesh_ca.CLOCK_SKEW`)
     − 120 s grace and ≤ now + 300 s; serial positive, ≤ 20 octets; only
     BasicConstraints, KeyUsage, EKU, SKI, AKI, SAN (each once); KeyUsage
     present with digitalSignature; EKU only serverAuth/clientAuth; SAN
     exactly one DNS name that is a node ID (`validate_node_id`) and equals
     the subject's only CN (the port's `verify_csr_node` rule).
  Python's own `sign_csr` TBS and the port's `mesh_leaf_tbs` pass both
  (tests); the port's TBS for Python's CSR is Python's TBS byte for byte.
* `identity.sign` `mesh-revocation-feed-v1` `{key_id, payload_b64}`: the
  payload must be exactly `canonical_revocation_body` of its own fields
  (version 1, five members, entries `{fingerprint, serial, reason}`,
  normalised, sorted, compact UTF-8; any other bytes are refused), name
  `key_id`, be issued within 300 s of now and expire 1..=3600 s later. The
  previous CA signs only while `can_sign`. Feeds are dual-signed by calling
  it once per CA, as Python's `sign_revocation_feed`
  (`KeyStore::mesh_ca_x509_revocation_feed` does the same for operators).
* `identity.rotate_mesh_ca {overlap_seconds}` and
  `identity.set_mesh_ca_overlap {overlap_seconds}` (0..=365 days): Python's
  semantics (0 ends the overlap now and drops the previous key; the
  previous key is also dropped on load once the deadline has passed).
* `secrets.mac` (optional in the port's needs; implemented): `secrets.seal
  {usage: "mac-key"}` seals a MAC key (the TURN shared secret, ≤1 KiB) under
  a separate subkey of the lease (purpose `core.mac:<purpose>`, reserved:
  `secrets.derive` refuses purposes under `core.`). `secrets.unseal` never
  opens it; `secrets.mac` HMACs `data_b64` with it (HMAC-SHA-1 or -SHA-256,
  `turn_credentials.credential_for`; `mac_b64` is the TURN credential).
  Handle operation `mac`; AAD and lease binding as for seal.

**Rotation, crash-safe** (crypto-inventory: stage and fsync the new pair
before archive and install): 1 write `next.json`; 2 write `previous.json`
naming the current certificate (the commit point); 3 rename `next.json`
over `current.json`; each write is temp file, fsync, rename, directory
fsync. Recovery runs before every load: a staged pair with no current, or
with `previous.json` naming the current certificate, is installed;
otherwise it is deleted (the old CA stays). A staged pair that does not
validate is never installed. `rewrap` recovers first, then re-wraps
`current.json` and `previous.json`.

**Legacy import and reverse export.** `ozma-keystore mesh-ca-import --dir
D [--replace]` (or first use) reads `OZMA_MESH_CA_DIR` as `initialise`
would and leaves it unchanged for rollback. `ozma-keystore mesh-ca-export
--dir D [--overwrite]` writes the legacy files back (cert, PKCS#8 key,
previous pair, `mesh-ca.rotation.json`); an imported CA exports byte for
byte, and `MeshCaIssuer` loads a Rust-rotated export with the Rust CA
current and the old one previous. Other operator commands: `mesh-ca-status`,
`mesh-ca-create`, `mesh-ca-rotate [--overlap-secs]`, `mesh-ca-overlap`,
`mesh-ca-recover`, `mesh-ca-sign-csr --node-id` (CSR on stdin, the port's
CSR checks and TBS, then the policy), `mesh-ca-sign-feed --ttl` (entries
on stdin), `mesh-ca-verify --leaf --feed`.

**Not in the core:** `mesh-revocations.json` and
`mesh-enrollment-tokens.json` in the CA directory are mesh-connect state
(its state import).

## JWT rotation and revocation

`ozma-keystore jwt-rotate` (or `JwtKeyRing::rotate`) moves the current public
key to the ring with `verify_until = now + overlap` (default 24 h + 5 min, the
token lifetime plus skew), then writes a new wrapped key into the key file.
JWKS lists the current and every unexpired retired key; a running core picks
up the change within a second. Core tokens name their `kid`; kid-less
(Python) tokens are tried against each published key. A crash between the
two writes leaves the current key listed as retired too, which is ignored.
An operator raw key is not rotated (replace the file).

The Python controller reads only the key file, so after a rotation it
verifies new tokens only; tokens issued before it still verify in the core
during the overlap (compat check). Until C6 makes the Python auth a core
client, rotate with both restarted, or accept that Python-side requests
need a new token.

Revocation: `CoreAuth::revoke_token` (by `jti`, or SHA-256 for kid-less
tokens) and `revoke_subject` (every token of a user issued until now);
entries expire with the tokens they cover. A deny-list file that does not
parse refuses every JWT until fixed.

## Re-wrap

`ozma-keystore rewrap --generate | --master-file F | --passphrase-file F |
--same`, with the controller stopped. Every envelope (JWT key, root, both
registry keys) is decrypted first; then a journal (`prepare`), staged
`<target>.rewrap` files (fsync'd and decrypted under the new master), the
journal set to `commit`, renames (master last), journal removed.
`KeyStore::open` refuses to start while a journal exists; `rewrap --recover`
rolls a `prepare` journal back and a `commit` journal forward (staged files
checked against their journal SHA-256). `--generate` refuses to overwrite a
default master file that an operator master makes unused; after a re-wrap to
an operator file the command prints which variable to set. `key_store.py`'s
blob is under its own password/words master (`change_method` there) and is
not re-wrapped.

## C2 integration (node tokens at rest)

C2 keeps node tokens in plain text in a 0600 file. With the store:

```rust
let sealer = keystore.node_tokens()?;               // Arc<KeyStore> from the core
let entry = (sealer.seal(node_id, &token)?, sealer.lookup_digest(&token)?);
// store {"sealed": entry.0, "lookup": entry.1} instead of {"token": token}
// lookup by bearer: digest = sealer.lookup_digest(bearer)?; constant-time compare
// to entry.lookup, then sealer.unseal(node_id, &entry.sealed)? when forwarding
```

The sealed form is bound to the node ID (AAD), so an entry cannot be moved to
another node. `lookup_digest` is HMAC-SHA-256 under a separate store key, so
the file does not reveal tokens and lookups need no unseal. Migrate on load:
an entry with `token` and no `sealed` is sealed and rewritten once. The
Python `node_auth`/`node_tokens.py` still read plain `token` until C6, so
C2 should write sealed entries only once the core is the token store's only
reader (C6), or write both forms behind a flag during the transition.
`ozma-keystore node-token-seal`/`node-token-check` exercise the same API.

## C6 integration

* `auth.load_jwt_keypair`, `create_jwt`, `verify_jwt` → core RPC (or the
  core edge already authenticates): Python then shares rotation and the
  deny-list. Until then the Python controller only knows the current key.
* `pairing.MeshCA`: keys come from the store (`identity.sign` with
  `mesh-node-certificate-v1`, `identity.public_keys`); MeshCA keeps the
  certificate registry. It must stop rewriting the envelopes (`_save`), or
  rewrite them only through the store; today it re-encrypts both keys on
  every approval, which is compatible but must not race a re-wrap (run
  re-wrap with the controller stopped).
* `session.py` (stays in the core): sign the session init with
  `SignDomain::SessionInit`.
* `key_store.KeyStore` routes (`/api/v1/keys/*`: status, unlock, lock,
  init, change method, export words, Connect backup/restore, BYOK inject):
  move to the core on `KeyStore::zk()`; BYOK injection, Connect
  backup/restore and `change_method` are not ported yet. Until then the
  core's copy of that store stays locked unless unlocked through
  `ozma-keystore` or a Rust caller, and `cameras.footage` handles answer
  `unavailable`.
* `camera_recording`, `workflow_host`: `secrets.derive`/`secrets.seal`
  instead of `derive_subkey`. A recording segment is larger than one
  16 KiB seal; segments use the streamed seal (C4.2).
* `cloud_backup`, `camera_recording` credential keys
  (`recording_credentials.key`, cloud backup keys): capability-owned files
  today; they move to `secrets.open` on the capabilities' secret leases.
* `audit_log`: when the core is the only writer, wrap the HMAC key under the
  store and add key rotation.

## Tests and gate

* `cargo test -p ozma-controller-keystore`: format, lockout, tamper,
  BIP39 vector, JWT ring overlap and crash, deny-list, sealing, signing
  domains, handle scope/TTL/revoke/capability boundary/no key material, and
  `tests/rewrap_crash.rs` (SIGKILL at each of the 10 re-wrap steps, recover,
  every key unchanged).
* `gate/compat.py CONTROLLER_DIR target/release/ozma-keystore
  target/release/ozma-controller-auth`: both directions against the
  controller's own modules in a sandboxed directory.
* C1's `ozma-controller-auth/gate/run_gate.sh` and `compat.py`.
* C4.1: `tests/mesh_pki.rs` (mesh-connect's `tests/pki.rs` against the
  real store, with the port's calls, TBS builder and feed body; policy
  refusals; `secrets.mac` against Python's TURN vectors),
  `tests/mesh_ca_crash.rs` (SIGKILL after each rotation step and recover;
  re-wrap with the CA killed at each of 14 steps; import and reverse export
  round trip; first-use import), `service::tests::x509_and_mac_responses_carry_no_key_material`,
  and `gate/compat_mesh_ca.py CONTROLLER_DIR target/release/ozma-keystore`
  against `mesh_ca.py`, `mesh_revocations.py` and `key_at_rest.py`.
  Fixtures: `tests/fixtures/mesh_pki.json` (the port's Python-generated
  `crypto.json` sections `turn.vectors`, `mesh_ca`, `interop`, unchanged).
* C4.2: `stream::tests` (incremental equals one-shot for both AEADs, any
  chunking), `service::stream_tests` (envelope identity with single-shot,
  inline answers, fail closed, limits, no key material), `tests/stream_wire.rs`
  (over a host connection; Python v2 segments both ways with
  `gate/segment_v2.py`) and `tests/stream_rss.rs` (peak RSS, 128 MiB with
  `--release`).

Results: `gate/RESULTS.md`.

## Open

* C4.1 contract additions (A-lane): purpose `mesh-ca-x509` and the extra
  `public_keys` members, the two signing domains, `identity.rotate_mesh_ca`,
  `identity.set_mesh_ca_overlap`, `secrets.mac` and `secrets.seal`
  `usage`. The core contract schema still names `secrets.open {resource}`
  and `envelope_b64` where C4 serves `{lease}` and `sealed` (C7 reconciles;
  the port's mock uses the schema names).
* The core's TBS rules (notBefore, extension allow-list, SAN) are proposed
  back to the port's `leaf_tbs_policy`; until then the core applies them as
  a second layer over the copied policy.

* `secrets.close` is not in the core contract yet; propose it (A-lane).
* Streamed seal and unseal (C4.2) are a proposed contract delta
  (C42-STREAMED-SEAL, `ozma-controller/capabilities/core-delta/`) until the
  core contract adopts them.
* Ported but not wired to routes: `key_store.py` unlock and status (C6).
* The default policy ranks XChaCha20-Poly1305 first; a policy change
  changes new seals only (old ones still open while the policy allows them).
