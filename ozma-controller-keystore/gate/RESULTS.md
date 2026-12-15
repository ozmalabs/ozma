# C4 gate results

Recorded 2026-12-15 on branch `controller-migration/c4-keystore` (on C1
`6cb6099f5`), `/usr/bin/python3` 3.12.3 (cryptography 50.0.2, argon2-cffi
25.1.0, PyNaCl 1.5.0), plus a venv of it with `mnemonic` 0.21 for BIP39.
Everything ran in temporary directories; nothing bound 7380 or touched the
running controller or its state.

## Build, lint, tests

| Command | Result |
|---|---|
| `cargo build -p ozma-controller-keystore -p ozma-controller-auth -p ozma-controller -p ozma-capability -p ozma-capability-workload` | ok |
| `cargo clippy` (same crates) `--all-targets -- -D warnings` | ok, no warnings |
| `cargo test -p ozma-controller-keystore` | 28 unit + 3 `tests/rewrap_crash.rs`: all passed |
| `cargo test -p ozma-controller-auth` | 39 passed (C1's 45, minus the 4 `pyjson` tests that moved here, minus `keyfile`'s 4 (their cases now in `jwt_ring` and `at_rest`), plus `revoked_tokens_and_rotated_keys` and `core_tokens_carry_kid_and_jti_and_survive_rotation`) |
| `cargo test -p ozma-capability -p ozma-capability-workload` | all passed |
| `cargo test -p ozma-controller` with C1's SDK (sdk-b2 `da4ed41`, via `OZMA_CAPABILITY_PYTHON_SRC`) | 9 unit, `core_auth.rs` 1, `edge.rs` 4: all passed |
| `cargo test -p ozma-controller` with sdk-b2 HEAD (`c2371da`, A4.4) | `core_auth.rs` fails at line 141 (node token on `/api/v1/turn/credentials` → 403 `denied`). C1 `6cb6099f5` built unchanged fails the same way with that SDK, so this is SDK drift, not C4. |

## Handle tests (`service::tests`)

| Test | Checks |
|---|---|
| `scope_lease_boundary_and_operations` | seal/unseal round trip with AAD; wrong AAD refused; storage lease, another capability's lease, a `core.` name and an unleased capability denied; seal-only handle cannot unseal; `sign` not a lease operation; another secret's handle does not open the ciphertext; unknown fields refused |
| `capability_boundary_and_generations` | another capability's use of a handle is `not_found`, its close does nothing; a later generation cannot use it; a generation that stops serving loses its handles and cannot open; unregister revokes |
| `ttl_close_and_limits` | expiry after 50 ms; TTL capped at 1 h; close; 64 handles per capability; seal size bound |
| `signing_domains_and_allow_list` | identity key closed to grid, mesh CA closed to msp-it, `seal` not on core keys; scoped signature verifies only in the caller's domain; identity handle cannot sign certificates; mesh CA certificate signature verifies over `NodeCertificate.to_bytes()`; NUL in node ID refused; `identity.public_keys` lists jwt, controller-identity, mesh-ca |
| `footage_key_comes_from_key_store_py_when_unlocked` | `cameras.footage#footage` key ID equals `key_store.py`'s footage subkey ID; locked store gives `unavailable` and leaves no handle |
| `no_handle_api_returns_key_material` | every method's results (and error texts) contain no hex/base64/base64url of the root, secret keys, footage key, master key, controller identity and mesh CA seeds or the JWT seed, nor any 8-byte window of them in hex |

## Rotation

* `jwt_ring::tests::rotation_overlaps_and_then_expires`: after a rotation
  JWKS lists `[new, old]`; tokens with the old `kid` and kid-less tokens
  verify until `verify_until`, then neither verifies and JWKS has one key; a
  second ring (another process) sees the same state; a running ring picks up
  a rotation made by another process.
* `crash_between_ring_and_key_write_is_harmless`, `raw_operator_key_is_not_rotated`.
* `authn::tests::revoked_tokens_and_rotated_keys`: revoke by `jti`, revoke a
  subject, tokens keep verifying across a rotation.

## Re-wrap crash test (`tests/rewrap_crash.rs`)

A controller with a generated master, the JWT key, the root and a registry
with both keys (4 files, 10 steps). For each step: `ozma-keystore rewrap
--generate --test-pause-after N`, SIGKILL at the pause, `KeyStore::open`
refuses (`rewrap_pending`), `rewrap --recover`, then every public key and the
root key ID are unchanged, steps 1–5 roll back to the old master, 6–10 roll
forward to the new one, and no `.rewrap` or `.tmp` file is left. Also: a
wrong master aborts before anything is written; generated → passphrase →
generated round trip.

## Compatibility (`gate/compat.py`)

`/usr/bin/python3`: 51 checks, 0 failures. With `mnemonic`: 52 checks, 0
failures. Against the controller's own `key_store.py`, `key_at_rest.py`,
`pairing.py`, `auth.py` (imported read-only, `OZMA_*` removed; only
`key_store._calibrate_argon2` is replaced to pick the 64 MiB policy floor):

* `key_store.py`: a Python password blob unlocks in Rust with the same
  footage subkey, a wrong password is refused; a Rust password blob is
  valid in Python, unlocks there, gives the same footage subkey, is written
  as `json.dumps(indent=2, sort_keys=True)` and carries Python's MAC; a
  downgraded `argon2_t`, an out-of-policy `argon2_m`, a changed
  `controller_id` and a removed MAC are refused by both; Python's lockout
  stops a Rust unlock and Rust's lockout stops a Python unlock; export blobs
  unlock both ways (hex fallback without `mnemonic`, BIP39 words with it,
  and Rust's words equal `bip39_encode`); a `none` blob loads in Rust.
* Identity envelopes: a registry `MeshCA.initialise()` created gives the
  same controller identity and mesh CA public keys in Rust; Rust's mesh CA
  signature verifies as a `NodeCertificate` and equals MeshCA's; a
  registry Rust wrote loads in MeshCA with the same keys.
* Re-wrap: after a Rust re-wrap to a new generated master, MeshCA and
  `load_jwt_keypair` load every key unchanged and the old master raises
  `KeyDecryptError`; after a re-wrap to a passphrase file Python loads every
  key with `OZMA_CONTROLLER_KEY_PASSPHRASE_FILE` (scrypt envelopes); `--generate`
  refuses to overwrite an unused default master; back to a generated master;
  killed at each of the 10 steps and recovered, Python loads every key.
* The key store root is a `key_at_rest` envelope Python decrypts.
* JWT: a core-issued token (`kid`, `jti`) verifies in `auth.verify_jwt`; after
  `ozma-keystore jwt-rotate`, `load_jwt_keypair` loads the new kid; a Python
  token issued before the rotation verifies in Rust; JWKS lists both kids;
  Python, which has no ring, refuses the pre-rotation token (documented).
* A missing master is `master_key_unavailable` in both and neither
  generates one; a wrong master is `key_decrypt_failed` in Rust.
* Node tokens: sealed for `n1` opens for `n1`, not for `n2`.

## C1's gate

| Check | Result |
|---|---|
| `ozma-controller-auth/gate/compat.py controller target/release/ozma-controller-auth` | 56 checks, 0 failures (unchanged: `jwt-issue` keeps Python's layout; `--core` issues the core form) |
| `ozma-controller-auth/gate/run_gate.sh` with `OZMA_GATE_SDK` = sdk-b2 `da4ed41` (C1's recorded SDK) | GATE PASS: direct 0 differences; edge the same 7, all in `expected-differences.json` |
| same with sdk-b2 HEAD `c2371da` | GATE FAIL: 14 disallowed differences in 10-auth-disabled (403 from the SDK). C1 `6cb6099f5` built unchanged gives the identical result with that SDK, so it is SDK drift for the next C1/B-lane update, not C4. |

The core writes no new file at startup (the root is created on first use),
so the C0 state comparison is unchanged.

# C4.1 gate results (X.509 mesh CA)

Recorded 2026-12-15 on `controller-migration/c4-keystore` (on C4
`54fe58d72`), `/usr/bin/python3` 3.12.3 (cryptography 50.0.2), against the
mesh-connect port at R-mesh-connect `4929e3b60`. Temporary directories
only; no port bound, no controller state read.

## Build, lint, tests (`gate/run_gate.sh`)

| Command | Result |
|---|---|
| `cargo build` (keystore, auth, controller, capability, capability-workload) | ok |
| `cargo clippy` (same crates) `--all-targets -- -D warnings` | ok, no warnings |
| `cargo test -p ozma-controller-keystore` | 35 unit, `mesh_pki.rs` 8, `mesh_ca_crash.rs` 5, `rewrap_crash.rs` 3: all passed |
| `cargo test -p ozma-controller-auth -p ozma-capability -p ozma-capability-workload` | auth 39; capability 8 + 1 + 1 + 13 + 33; workload 8 + 1 + 13: all passed (unchanged) |
| `gate/compat.py` (C4) | 51 checks, 0 failures (unchanged) |
| `gate/compat_mesh_ca.py` (C4.1) | 30 checks, 0 failures |
| `ozma-controller-auth/gate/compat.py` (C1) | 56 checks, 0 failures (unchanged) |

`ozma-controller-auth` and `ozma-controller` are not modified by C4.1.

## mesh-connect's PKI tests against the real store (`tests/mesh_pki.rs`)

The port's calls with its exact argument shapes (`core.rs`), its TBS builder
(the verbatim `x509.rs`) and feed body (`canonical_body`), against
`KeystoreService` with the fixture's Python CA imported from a legacy
directory (the CA the port's mock core is seeded with):

| Test | Port test | Checks |
|---|---|---|
| `python_leaf_and_feeds_verify_in_rust` | same name | Python leaf and single/dual feeds verify in Rust and `ozma_mesh::revocations`; Python's leaf TBS passes both policy layers; **the port's TBS for Python's CSR, serial and validity equals Python's TBS byte for byte**; the core's feed rule accepts Python's payloads |
| `the_imported_python_ca_is_served_and_signs` | (mock seeding) | `identity.public_keys` lists the Python CA (DER, SPKI, fingerprint); the handle view; a leaf signs under it; the legacy directory is unchanged |
| `rust_leaf_is_accepted_by_the_node` | same name | `MeshTlsIdentity::prepare_csr` → core-signed leaf → `commit_issued` |
| `rust_feeds_are_accepted_by_the_node_across_rotation` | same name | before, during (dual, either CA verifies, chain of two) and after the overlap (previous refused, single signature); the previous CA cannot issue; a dropped key stays dropped |
| `the_core_policy_refuses_what_is_not_a_node_leaf` | `the_core_policy_refuses_ca_and_long_tbs` | CA TBS, CA:true, non-critical BC, 400 days (366 accepted), backdated and future notBefore, wrong issuer, foreign AKI (same subject), keyCertSign, cRLSign, KU without digitalSignature, no KU, two SANs, SAN ≠ CN, wildcard, no SAN, NameConstraints, duplicate extension, garbage, unknown CA; feeds for another CA, non-canonical, stale, a TBS as a feed and the reverse |
| `handle_rules_for_the_x509_ca` | | msp-it and grid can open or rotate nothing; `seal` refused; the X.509 handle signs no other domain; foreign and closed handles `not_found`; unknown fields; overlap bounds; `conflict` without a previous CA; rotation with 0 keeps the certificate without its key; a store with the CA disabled lists none |
| `turn_credentials_through_secrets_mac` | (TURN vectors) | the 5 Python `credential_for` vectors (SHA-1 and SHA-256) through `secrets.mac`; a MAC key never unseals; wrong AAD, algorithm, lease, operation, capability; `core.` purposes reserved |
| `no_x509_response_carries_the_ca_key` | | no form of the CA scalar in any X.509 response |

Also `service::tests::x509_and_mac_responses_carry_no_key_material` (both
CA scalars after a rotation and the MAC key, in every response).

## Rotation crash test (`tests/mesh_ca_crash.rs`)

* `rotation_killed_at_each_step_recovers`: `ozma-keystore mesh-ca-rotate
  --overlap-secs 3600 --test-pause-after N`, SIGKILL at N = 1 (staged),
  2 (archived), 3 (installed), with and without an earlier rotation: step 1
  rolls back (CA and previous unchanged), steps 2 and 3 roll forward (new CA,
  old CA previous and still signing feeds); no staged or temp file left;
  the CA signs; a second recovery is clean.
* `recovery_never_installs_a_bad_staged_pair`: a torn temp file is dropped;
  a staged pair whose key does not match is refused and left for the operator.
* `rewrap_covers_the_x509_ca_and_survives_a_kill_at_each_step`: with the JWT
  key, root, registry and both CA files (6 files, 14 steps), SIGKILL at each
  step, `rewrap --recover`: the CA and its previous are unchanged and sign;
  steps 1–7 keep the old master, 8–14 the new one.
* `legacy_import_and_reverse_export_round_trip`: export (0600 files), import
  into a fresh store (same fingerprints, overlap string, previous key; the
  directory unchanged), re-export equal byte for byte, overlap 0 drops the
  previous key file, Python's staged-pair and lone-staged-file rules, a
  mismatched key refused, an empty directory `key_file_missing`.
* `first_use_imports_the_configured_legacy_dir_or_creates`.

## Python compatibility (`gate/compat_mesh_ca.py`)

With the controller's `mesh_ca.py`, `mesh_revocations.py`,
`key_at_rest.py`: a `MeshCaIssuer` CA rotated with a one-hour overlap
imports with the same fingerprints and overlap string (directory
unchanged); the store's envelope decrypts in `key_at_rest` to the CA key;
Python's leaf and dual feed verify in Rust; a Rust leaf for Python's CSR
chains to Python's CA and has Python's extensions (OID, critical, DER),
subject, issuer, key, 90 days + 5 min validity, and the same chain; a Rust
feed verifies in Python with canonical payloads and equals
`sign_revocation_feed(..., now=issued_at)` in every member but the
signature bytes (dual signatures: same key IDs, payloads, hashes); the
export loads in `MeshCaIssuer` with the same fingerprints and overlap and
equals the original files; after a Rust rotation the export loads with the
Rust CA current (Python's subject and extensions) and the Python CA
previous, and a Python leaf and dual feed signed with it verify in Rust; a
400-day leaf is refused.
