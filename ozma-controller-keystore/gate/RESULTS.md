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
