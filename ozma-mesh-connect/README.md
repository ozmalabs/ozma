# ozma-mesh-connect

Rust implementation of `org.ozma.controller.mesh-connect` 1.0 (plan node
`R-mesh-connect.impl`): the 52 routes (53 route/method pairs) A3 assigns to
mesh-connect, the 20 provided rpc methods (19 `connect.*` and
`pairing.node_trust`), the core's `node.registration.response` callback, the
six published topics and discovery's two peer topics, as an
`ozma_capability::Capability`. It runs in process (`Host::attach_in_process`)
or as the process capability
`ozma-mesh-connect-capability --manifest <signed manifest> [--state-dir <dir>] [--no-dataplane]`.

Contract inputs: `capabilities/mesh-connect/` (GEN-5 revision, ABI 1.2;
copied to `fixtures/contract-manifest.json` and `fixtures/contract.schema.json`),
`capabilities/core/` and the consumers' manifests (`fixtures/consumers.json`:
audio, cameras, screens, storage-backup, network-services, and discovery as
the publisher of the peer topics).

## Product-candidate integration boundary

This copy is build-tested from its own workspace and remains deliberately
outside the product root workspace and runtime catalog. Its process manifest
now uses ABI 1.1 and declares `principals: ["node"]` on the node-only TURN
credential and mesh revocation routes. The edge rejects a user principal before
capability dispatch; node requests reach the handlers. ABI 1.2 route credentials
and client certificates remain unavailable in this manifest. The isolated host
fixture advertises ABI 1.1 to exercise that supported path. The full standalone
suite passes (53 tests across eight suites). The integrated `ozma-capability`
host regression also passes: under ABI 1.1, a user is refused before capability
dispatch on a node-only route, a node request dispatches exactly once, and the
default-user route admits a user but refuses a node (`cargo test --offline -p
 ozma-capability --test host_r5`, 6 tests). This verifies host enforcement,
not product-catalog or cutover behavior.

The isolated suite now verifies the ABI 1.1 route-principal contract: user
principals are rejected at the host edge before capability dispatch, node
principals are admitted, and denied requests cause no recorded effects. This
resolves the earlier ABI 1.0 fixture mismatch, but does not qualify product
integration. Still open: run under the product feature graph, select and wire
the capability in the integrated catalog/runtime, migrate CA consumers and
settings/state, and exercise its ABI 1.2 routes after the host supports client
certificates, route credentials and streaming. Keep this crate isolated until
those checks pass; no core catalog or product workspace membership changed.

## What it does

| Legacy module | Here | Notes |
|---|---|---|
| `connect.py` `OzmaConnect` | `src/connect.rs`, `src/nacl.rs` | Login, invitation, one refresh after a 401 (refresh tokens never replayed), logout with a background remote revoke, billing, subdomains, storage (PyNaCl Argon2id MODERATE + SecretBox for passphrases), app catalog, failover and sync, mic curves (24 h cache). urllib semantics: HTTP errors are `None` and not offline, other failures are `None` and offline; bodies are `json.dumps` with its default separators. |
| `mesh_ca.py` `MeshCaIssuer` | `src/mesh_ca.rs`, `src/x509.rs` | CSR validation (signature, CN and the single DNS SAN equal the node ID), leaf TBS with the legacy extension set and order, status and chain rendering, dual-signed revocation feeds. **The CA key, its creation, rotation and overlap are the core's** (below). |
| `mesh_enrollment.py` | `src/enrollment.rs` | One-time tokens bound to node ID and CSR SPKI SHA-256, stored as SHA-256 digests (`mesh-enrollment-tokens.json`, same format). Redeemed before signing under a lock, so a replay or a concurrent request mints at most once. |
| `mesh_revocations.py` | `src/revocations.rs` | Revocation list and issuance ledger (`mesh-revocations.json`, same format, fail closed on corruption), canonical feed body (byte-identical to Python's). |
| `pairing.py` `MeshCA` | `src/pairing.rs` | Node certificate registry (`mesh_registry.json` v3 without the `private_key_enc` members), `NodeCertificate.to_bytes`, trust, revocation, status. Signing through the core (C4 `mesh-node-certificate-v1`); the controller certificate is signed at serve when missing. |
| `turn_credentials.py` | `src/turn.rs` | coturn `use-auth-secret` credentials, HMAC-SHA-1 or -SHA-256, current secret issues, current then previous verifies, the legacy secret, realm, subject and server validation with Python's messages. |
| `wg_peering.py` | `src/wg.rs` | Keys (X25519), overlay `10.201.0.0/24`, peer exchange with peer controllers (`/api/v1/wg/info`, `/api/v1/wg/peer`, `https` origins as the main checkout), `wg`/`ip` through a `Dataplane` (host commands by default, recording in tests), handshake monitor every 30 s. |
| `mobile_enrollment.py` (mesh-connect part) | `src/mobile.rs` | QR tokens, enrollment (WireGuard address, 30-day client certificate), renewal with proof of possession and replay protection, device list/get/revoke with the per-object admin rule, node onboarding, phone-node registration and status. |
| `mesh_network.py` | `src/local.rs` `Tunnels` | Port forwards (`mesh_network.json`); the rest of the module has no route. |
| `api.py` push registrations | `src/local.rs` `Push` | In memory, as legacy. |
| `sharing.py` peers, `main.py` `_on_peer_found` | `src/local.rs` `Peers`, `src/events.rs` | Peer controllers (`peers.json`, with `api_origin`); discovery's `peer.discovered` links an unknown peer (auto-discovered) and starts WireGuard peering, `peer.online` marks a known one online (MC-PEERS below). |
| `api.py` handlers | `src/handlers.rs`, `src/pydantic.rs` | One arm per route ID; the pydantic request models as FastAPI validates them. |
| callbacks | `src/rpc.rs` | `pairing.node_trust` (`session.node_trust`) and `pairing.registration_response` (`node.registration.response`), both registered with `extensions.register` at serve and accepted only from the core. |

### Keys and secrets

No private key of a core key is in this process.

| Key or secret | Where | How it is used |
|---|---|---|
| Pairing mesh CA (Ed25519), controller identity | core (C4) | `identity.public_keys`; `secrets.open {key: "mesh-ca", operations: ["sign"]}` + `identity.sign {domain: "mesh-node-certificate-v1", node_id, public_key_b64, capabilities, not_after}` (C4 shape, `ozma-controller-keystore/src/service.rs`). |
| X.509 mesh CA (ECDSA P-256), current and previous | core (**proposed**, mocked) | `identity.public_keys` purpose `mesh-ca-x509` with `certificate_der_b64`, `current`, `overlap_until`, `can_sign`; `identity.sign {domain: "mesh-x509-tbs-v1", key_id, tbs_der_b64}` (the core checks `x509::leaf_tbs_policy`: v3 end entity under this CA, ecdsa-with-SHA256, CA:false critical, no keyCertSign/cRLSign, at most 366 days, AKI of this CA) and `{domain: "mesh-revocation-feed-v1", key_id, payload_b64}` (the core checks the body names that CA; the previous CA signs only during the overlap); `identity.rotate_mesh_ca {overlap_seconds}`, `identity.set_mesh_ca_overlap {overlap_seconds}` (`conflict` without a previous CA). |
| Connect access, refresh and machine tokens | `connect_cache.json`, `sealed` under `connect-token` | Opened at serve; the non-secret members stay in the legacy format. |
| WireGuard private key | `wg_keys.json` `private_key_sealed` under `wg-keys` | Opened only to write it to `wg set ... private-key /dev/stdin`. |
| TURN secrets | settings `mesh-connect.turn` `secret_sealed`, `previous_secret_sealed` under `turn-secret` | Opened for each issuance. |
| Mobile Client CA key | `mobile/mobile-ca.key.sealed` under `mobile-ca` | Opened for each client certificate. |

Legacy plaintext files (`wg_keys.json` with `private_key`, `mobile-ca.key.pem`,
a `connect_cache.json` with tokens) are sealed and rewritten on first load; the
plaintext copy is removed. Sealed values use AAD
`org.ozma.controller.mesh-connect/<what>`.

### Settings (`mesh-connect` setting lease)

- `mesh-connect.connect`: `{api_base}` (default `https://connect.ozma.dev`).
- `mesh-connect.turn`: `{servers (string or list), ttl_seconds, realm, profile, secret_sealed, previous_secret_sealed}`; unset or invalid means not configured (legacy `turn_issuer = None`).
- `mesh-connect.mesh_ca`: `{validity_days}` (90). The X.509 CA is configured when the core lists a `mesh-ca-x509` key.
- `mesh-connect.wg`: `{enabled, api_port, endpoint}`.
- `mesh-connect.mobile`: the `MobileEnrollmentManager` arguments (`controller_endpoint`, `wg_endpoint`, `wg_controller_public_key`, `wg_allowed_ips`, `token_ttl_seconds`, `cert_lifetime_days`, `max_devices_per_user`, `require_device_integrity`).

### Outbound connections

| Connection | Lease |
|---|---|
| Ozma Connect | `connect-api` (`https://connect.ozma.dev`; tests use a fake on 127.0.0.1) |
| Peer controllers (WireGuard key exchange) | `peer-controllers` (egress profile `mesh-peer-controllers`, deployment-defined) |

HTTP/1.1, one request per connection, no redirects, no proxy from the
environment, rustls with aws-lc-rs and the Mozilla roots (`src/net.rs`, adapted
from observability).

## Layout and shared code

- `src/pyjson.rs`, `src/pyhttp.rs`, `src/out.rs`, `src/request.rs`: copied
  verbatim from `ozma-nodes-proxy` at `e5af47c06` (provenance comment and
  sha256 prefix at the top of each); `src/pyextra.rs`: copied from
  `ozma-observability` at `aec270d8d`, with mesh-connect additions at the end
  (`dumps_compact`, `sort_keys`).
- `src/net.rs`: adapted from `ozma-observability` (TCP probe removed).
- Own workspace (excluded in the root `Cargo.toml`) with its own `Cargo.lock`:
  serde_json `preserve_order` and `arbitrary_precision` would unify into every
  member otherwise. `pyextra::unmagic` is applied at every entry point (core
  answers, rpc arguments, events) as in observability. Finding: with the
  `sdk-a5` checkout this worktree builds against, `StrictJson` no longer
  produces the magic map (B1.1 appears fixed); the pinned test now accepts
  both, and `unmagic` is a no-op there.

```bash
cd ozma-mesh-connect
cargo build --offline
cargo clippy --offline --all-targets -- -D warnings
cargo test --offline
python3 fixtures/capture.py [--ozma-repo PATH] [--check]   # about a minute
```

## Fixtures

`fixtures/capture.py` builds the legacy FastAPI app in process (auth on, a
per-run JWT key) against a copy of the controller sources of the main checkout
(controller inventory `2932c913…`, the A3 inventory), wired like `main.py`
(`pairing.MeshCA`, `OzmaConnect(api_base=<fake>)`, `MeshCaIssuer`,
`TurnCredentialIssuer`, `WGPeeringManager`, `SharingManager`,
`MobileEnrollmentManager(state_dir)`), with a fake Ozma Connect and a fake peer
controller on ephemeral 127.0.0.1 ports. It never contacts a running controller
or Ozma Connect and never binds 7380. Capture changes, recorded in the file:
`WGPeeringManager._run` records instead of running `ip`/`wg`, keys come from the
pure-Python generator, `wg_endpoint` is fixed, the Connect caches point into the
scratch directory.

- `http.json`: 220 steps: 180 HTTP requests (all 53 route/method pairs), 34
  calls of the 20 provided methods on the legacy objects (consumer semantics;
  `pairing.node_trust` as `is_node_trusted` plus the certificates), and 6
  mobile renewals with a client certificate (the edge cannot present one to
  TestClient). Each records the answer, the legacy events, what the fakes
  received and the WireGuard commands.
- `denied.json`: 80 cases: every write route with a read principal (403), the
  two node-credential routes with a user principal (401), every authenticated
  route without credentials (401).
- `crypto.json`: this run's test-only key material (initial X.509 CA, pairing
  seeds, mobile CA, WireGuard key, device keys), TURN vectors and validation
  messages, a Python-issued leaf and single/dual-signed feeds from a separate
  CA, a PyNaCl vector.
- `verify_rust.py`: verifies Rust artefacts with the controller modules (used
  by `tests/pki.rs`).

`tests/fixtures.rs` replays every step through the B1 host, the mock core
(`tests/support`: the C4 signing shape, the proposed X.509 domains, sealing),
the consumer probes and the same fakes, seeded with the capture's keys and its
legacy plaintext files (exercising the migration). Normalisations: N1 random
values (tokens, registration IDs, fresh fingerprints and serials, the rotated
CA) are bound to placeholders in order of first appearance per side, and
certificates are compared by summary (CN, CA flag, issuer, fingerprint binding,
validity days); N2 ports masked; N3 `volatile` values (clocks, signatures,
signed payloads) compared by type, signatures verified in `tests/pki.rs`; N4
legacy events `{type, ...}` against `org.ozma.controller.mesh-connect.<type>`;
N5 the `mesh.ca.enroll` bearer is the route credential (dispatched in process,
see *Manifest*).

Result: **219 steps exact, 1 classified** (`rpc-list-objects`, below). Every
denied case: legacy status, no event, nothing sent, no state change.

Other suites: `tests/pki.rs` (Python leaves and feeds verify in Rust and in
`ozma_mesh::revocations`; Rust leaves accepted by the node's
`MeshTlsIdentity::prepare_csr`/`commit_issued`; Rust feeds verified by the node
before, during and after a rotation overlap; Rust leaf, dual-signed feed and
mobile client certificate verified by the Python controller code; the core
policy refuses CA and 400-day TBSs; tokens single-use under 8 concurrent
redemptions and bound to node, key and SAN), `tests/vectors.rs` (TURN and NaCl
against Python, accepted TURN URLs parse in `ozma_turn`), `tests/denied.rs`,
`tests/behaviour.rs` (no secret or private key in any state file, all files
0600, legacy plaintext migrated, Connect session restored from the sealed
cache, consumer rules, schema-valid rpc results and events, both extension
callbacks, discovery-driven peering, the WireGuard key only on stdin, manifest
deltas, the process capability).

## Differences from the Python controller

| Class | Difference | Where |
|---|---|---|
| contract | `connect.list_storage_objects` with `limit` outside 1..1000 answers `invalid_request` (the schema bound); legacy clamped. | `rpc-list-objects` |
| contract | `connect.api_post`/`api_delete` only for cameras and only under `/cameras/` (no `.`, `..` or `%` segments); others `denied`. The Connect token never leaves the capability. | `tests/behaviour.rs` |
| deliberate | Cameras' `connect.upload_storage_object` only under `footage/` (the contract maps CAM-FOOTAGE-UPLOAD there); storage-backup unrestricted. | `tests/behaviour.rs` |
| contract | `tunnel.created`/`tunnel.destroyed` are published as declared topics; legacy sent them to WebSocket clients only. `push.*` WebSocket broadcasts are not topics and are dropped. | `tests/behaviour.rs` |
| contract gap (MC-PEERS) | The peer list is mesh-connect's (`peers.json`) and discovery's `peer.discovered`/`peer.online` drive it; legacy kept it in the core's `SharingManager`, which also proxies shares to peers. The core needs a way to read peers (a provided method, or the routes move to the core). | `src/local.rs` |
| contract gap (MC-KEY-BACKUP) | `POST /api/v1/keys/backup` and `/keys/restore` answer 503 `Key store not enabled` (after the query validation): the key blob is the core key store's and no core operation exports or imports it. | fixtures `keys-*` (legacy ran without a key store in the capture, same answer) |
| contract gap (MC-REG-METHOD) | The `node.registration.response` callback is `pairing.registration_response`, not in the provided contract; its answer carries `mesh_ca_expires_at` and `previous_ca_not_after`, which the point's allowed keys omit (the core would drop them). | `src/rpc.rs` |
| contract gap (MC-PHONE-STATUS) | `GET /nodes/{id}/phone-status` reports the uplink/downlink counters and doorbell state at their initial values: the phone media routes that update them are another capability's. | fixtures `phone-*` (same values in the capture) |
| core-owned | `/security/status` has no `sessions` (the core's `SessionManager`). | fixtures `security-status-*` (capture had no session manager) |
| ABI (B1 serves 1.0) | Node principals are checked by the capability (401 `mesh_node_token_required`, as legacy); `context.client_cert` and `context.credential` are not forwarded by B1, so over the host `mobile.renew` answers 401 `mtls_required` and `mesh.ca.enroll` 401 `mesh_enrollment_token_required`. Both work when the extras arrive (`handlers::Extras`; tests dispatch in process). Streamed rpc is refused (`unsupported`); objects over 32 KiB answer `resource_exhausted`. | `tests/pki.rs`, `tests/behaviour.rs` |
| deliberate | Secrets are sealed under the manifest leases; the WireGuard key is written to `wg` on stdin (legacy passed `/dev/stdin` without writing to it, so the interface never got its key). | `tests/behaviour.rs` |
| deliberate | Mesh CA issuance is serialised (one redemption at a time); legacy relied on the GIL. | `tests/pki.rs` |
| legacy kept | `POST /subdomain/external` sends the upstream URL as `username` and answers 500 on success (a `-> dict` handler returning a string); `/subdomain/claim` and `/external` answer 500 for a bad JSON body; `push/register` with a non-string token 500; the mobile token is consumed before key-backing-tier validation; a node may request TURN credentials for any `node_id`/`session_id`; `security/approve` issues a certificate for SHA-256(node ID) as the node key; the revoked node's certificate is deleted from the registry. | fixtures |
| approximation | Python exception texts the fixtures do not exercise are paraphrased (`cryptography` PEM errors in mobile enrollment, `json` errors in onboarding beyond the captured one). | |
| not ported | `mesh_intelligence.py` (not wired in `main.py`), the attestation verifier plug-in (none configured in production; every enrollment is `unverified`), `sharing.py` grants and share proxying (core), the `mesh_network.py` firewall and USB-Ethernet helpers (no route). | |

## Manifest

`manifest.json` is the contract manifest with these deltas
(`tests/behaviour.rs::manifest_is_the_contract_plus_listed_deltas`):
`implementation: rust-process`, `entrypoint: ozma-mesh-connect-capability`, no
`worker_group`; contract ABI 1.0 without the route fields `principals`,
`client_cert` and `credential` (the B1 host parses ABI 1.0 only; restore them
with a 1.2 host); core methods `secrets.seal`, `secrets.unseal`,
`identity.rotate_mesh_ca` and `identity.set_mesh_ca_overlap` added.

## Needs

From the core (C4 and the core contract):

1. The X.509 mesh CA in the key store: creation on first use (10-year ECDSA
   P-256, legacy subject and extensions), `identity.public_keys` purpose
   `mesh-ca-x509` (fields above), `identity.sign` domains `mesh-x509-tbs-v1`
   (with `x509::leaf_tbs_policy`) and `mesh-revocation-feed-v1`,
   `identity.rotate_mesh_ca` and `identity.set_mesh_ca_overlap` (previous key
   kept only during the overlap), and an import of the legacy
   `OZMA_MESH_CA_DIR` (`mesh-ca.cert.pem`, `mesh-ca.key.pem`, `previous`,
   `mesh-ca.rotation.json`).
2. `secrets.open {key, operations: ["sign"]}` (C4 shape) for `mesh-ca` and
   `mesh-ca-x509`, allowed for mesh-connect only; `secrets.seal`/`unseal` on
   the four secret leases.
3. Contract additions: `pairing.registration_response` (or the point names a
   method), the allowed keys `mesh_ca_expires_at` and `previous_ca_not_after`,
   a peers interface (MC-PEERS), key-blob export/import (MC-KEY-BACKUP).
   Optional: `secrets.mac` so TURN secrets never leave the core.
4. A host serving ABI 1.2: route `principals`, `client_cert` and `credential`
   forwarded as context, streamed rpc.

## R-mesh-connect.cut

- Host on ABI 1.2 (above); until then `mobile.renew.public` and
  `mesh.ca.enroll.public` must stay on the legacy worker.
- Core X.509 CA and its legacy import (needs 1); C4 pairing keys are ready.
- State import into the `mesh-connect/state` lease: `mesh-revocations.json`
  and `mesh-enrollment-tokens.json` from the CA directory, `mesh_registry.json`
  (private key members ignored), `mobile_state/` (sealed on first load),
  `wg_keys.json` (sealed on first load), `wg_state.json`, `mesh_network.json`,
  `connect_cache.json` (sealed on first load), `mic_curves_cache.json`, and the
  `peers` of `sharing.json` as `peers.json`.
- Settings: `OZMA_TURN_*` into `mesh-connect.turn` (secrets sealed under
  `turn-secret`), `OZMA_MESH_CA_VALIDITY_DAYS`, the mobile manager arguments,
  the Connect API base.
- Consumers switched to the rpc methods (below); discovery publishes
  `peer.discovered` with `host`, `port` and `api_origin` and stops calling
  `SharingManager`/`wg_mgr`; the core calls both callbacks.
- Shadow reads only for the read routes; issuance, token redemption and
  renewal are single-effect and cannot be replayed against both
  implementations.

## Consumer-facing changes

- cameras: `connect.api_post`/`connect.api_delete` with paths under
  `/cameras/` instead of `_api_base`/`_token`; footage through
  `connect.upload_storage_object` under `footage/`; inline up to 32 KiB until
  streamed rpc.
- storage-backup: inline objects up to 32 KiB until streamed rpc;
  `list_storage_objects` `limit` within 1..1000.
- network-services, screens, audio: unchanged semantics.
- core: `session.node_trust` → `pairing.node_trust` (`{trusted,
  node_certificate, controller_certificate}`), `node.registration.response` →
  `pairing.registration_response`; the controller identity fingerprint is read
  from `identity.public_keys`.
- discovery: no longer links peers or starts WireGuard peering itself.
