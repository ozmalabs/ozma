# Protocols

All protocol specifications live in the MIT-licensed
[`ozma-sdk`](https://github.com/ozmalabs/ozma-sdk) repository, mounted as the
`sdk/` submodule: prose under `sdk/spec/prose/protocol/`, protobuf under
`sdk/spec/proto/`. This document summarises each protocol, its packet format,
and current status.

All protocol versions are currently `0.1` — **unstable, breaking changes expected**.

## Core substrate direction

The core protocol is the stable, language-neutral contract for connecting
participants and negotiating what they can do. The canonical schema and
encoding for connection negotiation, feature exchange, capability and display
method advertisement, session lifecycle, scene state, input, actions, consent,
aperture policy, diagnostics, and audit metadata is protobuf. This does not
require every feature to be a built-in protobuf enum or every payload to use
one transport.

Protobuf is the source of truth for protocol types. Rust, Python, TypeScript,
C/C++, Kotlin, and device SDK bindings are generated from the same `.proto`
files. The hand-written JSON control model is transitional and exists only for
the compatibility window described in the
[protobuf-core plan](protobuf-core-plan.md).

JSON remains canonical in exactly two places:

- **Display definitions.** A schema, widget/layout tree, action catalog, and
  extension field table are carried as a JSON document inside a protobuf
  `DisplayDefinition` envelope. It is sent on first use, on a cache miss, or
  when the definition changes. Steady-state data, scene operations, and action
  invocations are protobuf.
- **REST/GraphQL and browser management APIs.** These are JSON mappings of the
  protobuf messages, generated with `pbjson` or an equivalent binding. They are
  not a second hand-written protocol model.

Definition fields have explicit stable numeric IDs. Data updates reference
those IDs and send only changed values, so repeated JSON keys never appear on
the hot path. Unknown protobuf fields are skipped by ordinary endpoints;
relays that must forward extensions retain the raw frame or use a dynamic
protobuf decoder.

Display traffic uses a reliable `Display` channel. Each frame is a one-byte
message tag followed by a protobuf payload; the existing transport frame
already carries the length. The current tags are definition, definition-ref,
definition-patch, scene-commit, data-update, action-invoke,
interaction-event, and scene-snapshot. Tag values are part of the wire
contract and are never reused.

`Hello` advertises the wire formats a client accepts and `HelloAck` selects
one for the connection. Protobuf is preferred; JSON remains the legacy
compatibility path. The node sends protobuf scene snapshots on the Display
channel when protobuf is selected and keeps JSON control messages otherwise.

Feature and intent identifiers are open, namespaced values. Participants
advertise the features they currently provide; features may be introduced,
withdrawn, or implemented by plugins and external services without changing a
closed core catalogue. The substrate defines how peers negotiate, identify,
and safely carry extensions. Generic participants MAY forward unknown
extensions when policy allows, without claiming to understand them.

An intent describes a desired outcome, optionally with requirements or
preferences. It does not prescribe a route. The graph routes requests to
eligible interpreter or arbitrator services when needed, including remote
services, then resolves the intent against current graph state. Structured
intents can be handled directly by a capable participant; free-text intents
require an interpreter feature. Resolution is a proposal derived from the
intent and graph; execution is separate. Graph changes may trigger a new
resolution while preserving the user's intent.

REST/JSON, WebSocket, and browser APIs are bindings for management,
compatibility, and browser use; they do not define a separate intent model.
Media and other high-rate data continue to use transports selected for their
requirements. This is the target architecture: existing protocol versions and
bindings remain subject to their migration and compatibility rules, and this
section does not claim current implementations already use protobuf.

## Transport candidates

A session offer may carry host, server-reflexive (STUN) and relay (TURN)
candidates alongside the transport descriptor. Each candidate has a kind, a
transport mode, an endpoint, a priority, an absolute expiry, and an optional
certificate fingerprint; relay candidates embed the TURN server, realm, nonce,
username, transport, TTL and a short-lived credential. Clients try candidates
in priority order, then measure and select a path; the director reports the
selected path and why. The schema is additive: peers that predate candidates
keep using `TransportDescriptor.endpoint` and parse the existing JSON/offer
fields unchanged.

### TURN client and gathering (Q1)

`ozma-turn` is the native STUN/TURN client. It implements the RFC 5766/8656
subset used by sessions:

- Allocate, Refresh, CreatePermission, ChannelBind, Send/Data indications and
  ChannelData framing.
- XOR-MAPPED-ADDRESS, XOR-PEER-ADDRESS, XOR-RELAYED-ADDRESS, LIFETIME,
  REQUESTED-TRANSPORT and ERROR-CODE.
- Long-term credentials (`MD5(username:realm:password)`) with HMAC-SHA1
  MESSAGE-INTEGRITY by default (the coturn profile), plus an explicit RFC 8489
  `MESSAGE-INTEGRITY-SHA256` profile selected with
  `TurnConfig::with_integrity_profile(IntegrityProfile::Sha256)`. A server that
  only implements SHA-1 produces a typed `UnsupportedIntegrityProfile` error;
  there is no silent downgrade. Both profiles share the same 401/438 challenge
  retry with nonce refresh and the background allocation refresh task.
- Once a request is authenticated, a success response must carry a valid
  MESSAGE-INTEGRITY: missing integrity, an attribute after MESSAGE-INTEGRITY
  (other than a final FINGERPRINT), a header length that does not end at the
  integrity attribute, or a bad FINGERPRINT is a protocol error, never an
  accepted response. A present FINGERPRINT is also verified on STUN Binding
  and unauthenticated TURN responses. Responses before the challenge
  (`401`/`438`) and requests are validated by the same strict codec.
- UDP is complete; TCP and TLS use the RFC 5766 two-byte length framing and
  are available behind the `tcp`/`tls` crate features.
- Typed errors distinguish timeouts, authentication failures, stale nonces,
  unsupported integrity profiles, 4xx/5xx server responses, protocol errors and
  I/O failures. Credentials are redacted from `Debug` and never logged. TURN
  URL/transport parse errors redact the operator-supplied URL and any embedded
  credentials.

`ozma-transport` gathers candidates for a local QUIC port:

| Kind | Source | Priority |
|---|---|---|
| Host | Local interface addresses | 1000 |
| Server-reflexive | STUN Binding response | 500 |
| Relay | Successful TURN allocation only | 100 |

Candidates carry an absolute expiry (Unix milliseconds; `0` means no expiry)
and the node's certificate fingerprint. A QUIC descriptor or candidate without
a certificate fingerprint is a typed `client.certificate-pin` failure; the
client never falls back to trusting the DER certificate supplied by the peer.
`CandidateGatherer` attaches them to a `TransportDescriptor`/`SessionOffer`
through the existing builders; a relay candidate is never synthesised from
configuration. `CandidateDirector` tries candidates in priority order, keeps a
winner for a stability window, and demotes failed paths; the existing
`TransportDirector` still enforces the transport tier order (QUIC before relay).

### Native session relay (QUIC over TURN)

A native session can run over TURN with no direct path:

- `TurnRelaySocket` lives in `ozma-turn` behind the `relay-socket` feature and
  implements quinn's `AsyncUdpSocket` over one `TurnAllocation`: ChannelData for
  bound peers, Send/Data indications when the server refuses ChannelBind, the
  relayed address as the QUIC local address, a bounded writer queue, and a
  typed `TurnError::Expired` through the socket when the allocation lapses.
  Mesh and sessions share it through `RelaySocketConfig`.
- With `OZMA_TURN_SERVERS` and credentials (or an injected
  `TurnRelayConfig`), the node allocates one relay at startup and binds an
  additional QUIC listener over it. The direct and relayed listeners share the
  same certificate, ALPN `ozma/1` and channel map, so clients pin one identity
  on either path. A failed allocation logs a typed error and leaves the node
  direct-only; a `TransportCandidate { kind: relay, mode: quic }` with the
  embedded `TurnRelay` appears in offers only while the allocation is live.
- The node creates a TURN permission for its TURN server's own addresses. A
  client that also relays through that server presents the server as its source
  address; cross-server relay permission signalling is not implemented.
- The client tries direct host/server-reflexive candidates first. For a relay
  candidate it allocates its own TURN relay, channel-binds the node's relayed
  endpoint, and runs the same QUIC handshake (ALPN, channels, certificate pin)
  through the relayed socket. A relay candidate without a `TurnRelay`, or a
  failed allocation, is a typed `transport.unavailable` attempt and is never
  silently dialled as a direct host.
- Relayed session QUIC uses a 1200-byte initial MTU so the four-byte ChannelData
  header stays inside the 1280-byte IPv6 minimum path MTU.

Configuration (node/environment):

| Variable | Meaning |
|---|---|
| `OZMA_TURN_SERVERS` | Comma-separated `turn:host:port?transport=udp,tcp,tls` URLs |
| `OZMA_STUN_SERVERS` | Comma-separated `stun:host:port` URLs |
| `OZMA_TURN_USERNAME` / `OZMA_TURN_PASSWORD` | Development long-term credentials; must be set together |
| `OZMA_TURN_ALLOCATE` | `auto` (default), `always` or `never` |

Controller-issued TURN credentials (environment):

| Variable | Meaning |
|---|---|
| `OZMA_TURN_SECRET` / `OZMA_TURN_SECRET_FILE` | Shared secret, at least 32 random bytes; set only one. Never logged or returned. |
| `OZMA_TURN_PREVIOUS_SECRET` / `OZMA_TURN_PREVIOUS_SECRET_FILE` | Previous rotation secret; verifiers accept it, issuance always uses the current secret. |
| `OZMA_TURN_REALM` | Realm bound into the username and required by verification (default `ozma`). |
| `OZMA_TURN_CREDENTIAL_PROFILE` | `hmac-sha1` (default, coturn `use-auth-secret`) or the explicit `hmac-sha256` profile for relays that verify it. |

`auto` and `always` bind one session relay listener at startup when TURN and
credentials are configured; `never` suppresses relay candidates and the session
relay listener. Configured STUN servers are queried for server-reflexive
candidates. The node offer always includes host candidates and, when
configured, STUN candidates; the bound session relay listener supplies the
relay candidate. Credentials issued by the controller/Connect are Q2; the
explicit injection points are `CandidateConfig::turn_credentials` and
`TurnRelayConfig`/`SessionBackend::relay_config`.

TURN credentials are scoped to one session and one allocation. They are
delivered only in the offer, redacted from debug output, and never written to
logs or session events. The controller issues usernames of the form
`<expiry_epoch>:<subject>:<realm>` with `base64(HMAC(secret, username))`; the
realm and subject are authenticated by the MAC and checked before the MAC,
which is checked before the embedded expiry. Secrets must be at least 32 random
bytes. Stock coturn `use-auth-secret` verifies HMAC-SHA1, so keep the default
credential profile unless the relay deployment is known to verify the explicit
SHA-256 profile. See
[`sdk/spec/prose/transport.quic-turn.md`](../sdk/spec/prose/transport.quic-turn.md)
for the full model and phases.

### QUIC backends and kernel probe (Q3)

Native sessions run over a pluggable `QuicBackend` in `ozma-transport`. The
trait covers listener bind/accept, client connect, bidirectional and
unidirectional streams, RFC 9221 datagrams, close codes, local/remote
addresses, ALPN and certificate handling:

- `UserspaceQuicBackend` uses Quinn and rustls/AWS-LC. Native session TLS 1.3
  requires `X25519MLKEM768` on direct and TURN-relayed paths. ALPN,
  certificate pinning, channel ids and the
  `[channel: u8][length: u32 BE][payload]` framing are unchanged.
- `KernelQuicBackend` is compiled behind the `kernel-quic` feature. It is an
  honest stub: construction requires a successful probe, and every
  bind/connect returns a typed `NotImplemented` until the mainline-next kernel
  API is pinned. It never falls back to userspace internally.

Native session backend selection:

| `OZMA_QUIC_BACKEND` | Behaviour |
|---|---|
| `auto` (default) | Userspace, including on kernel-QUIC-capable hosts |
| `userspace` | Always `quinn` |
| `kernel` | Typed `BackendUnavailable` for native sessions; the backend cannot enforce the required TLS profile |

The probe (`KernelQuicProbe`) is Linux-only and cached for the life of the
process. It attempts
`socket(AF_INET, SOCK_DGRAM, IPPROTO_QUIC=261)` through `socket2` (constant 261
is used because `libc` 0.2 does not define it yet) and reports
`Supported` or `Unavailable { message }` with the OS error. No socket is kept
open. Non-Linux hosts report unavailable. Because the socket can exist before
the datapath adapter is wired, the feature is off by default and userspace
remains the shipping default.

`ozma_transport::quic::backend_status()` returns the requested selection, the
resolved backend (`None` on a typed selection failure), the cached probe result
and a one-line explanation. The node's `quic-backend` check uses
`session_backend_status()` to reflect the native session policy. Listeners can also be bound with
an explicit backend (`QuicServer::bind_with_backend` /
`QuicClient::connect_with_backend`) for tests and CI matrices.

Kernel datapath work is deferred until the exact mainline-next
`IPPROTO_QUIC` API (socket options, stream/datagram syscalls, ALPN and
certificate plumbing) is pinned. At that point `KernelQuicBackend` implements
the same trait; no wire or channel change is needed.

### WebTransport TLS

The HTTP/3 WebTransport listener and native WebTransport client also require
`X25519MLKEM768`. Browsers must offer it in QUIC. SHA-256 certificate hash
verification still applies; a correct hash alone cannot authorize a classical
handshake. See [browser verification](crypto-inventory.md).

There is no certificate-validation bypass feature or API in release builds; the native proof client always pins a SHA-256 hash.

## Mesh transports (QUIC alternative to WireGuard)

Mesh QUIC requires the same `X25519MLKEM768` group and retains its separate
mutual certificate trust and revocation rules.

The mesh overlay (`10.200.0.0/16`, routes, DNS and policy) can be carried by
either WireGuard or a QUIC tunnel. Addressing and routing are identical; only
the encrypted link changes. A peer has exactly one active transport at a time
and never runs both simultaneously.

The SDK schema is additive:

- `ozma.v1.MeshTransport` — `MESH_TRANSPORT_WIREGUARD` or
  `MESH_TRANSPORT_QUIC`.
- `ozma.v1.TunnelDescriptor` — transport, endpoint, optional certificate
  fingerprint and ALPN, and the inner MTU.

`ozma-mesh` exposes the runtime model:

- `MeshTransport` (serde `wireguard`/`quic`) and `TunnelDescriptor` mirror the
  proto. QUIC descriptors require a certificate fingerprint.
- `MeshLink` is the common link contract: establish/close, send/receive
  complete inner IP packets, peer identity, MTU and stats. `WgMeshLink` wraps
  the existing boringtun tunnel without changing the manager/dataplane path;
  `QuicMeshLink` implements the QUIC tunnel.
- `MeshTransportGuard` rejects a second transport for a peer; switching
  requires draining and deactivating the old link first.

Selection uses `OZMA_MESH_TRANSPORT`:

| Value | Behaviour |
|---|---|
| `auto` (default) | WireGuard when both peers advertise it, otherwise QUIC |
| `wg` / `wireguard` | Require WireGuard; typed error if either side lacks it |
| `quic` | Require the QUIC tunnel; typed error if either side lacks it |

Explicit values never silently fall back.

### Advertisement and node wiring

The transport list is advertised end-to-end:

- `_ozma._udp` and `_ozma-mesh._udp` TXT records carry
  `mesh_transports=wg,quic`, derived from the transports compiled into the
  node (QUIC is present with the default `quic` feature).
- Direct registration (`POST /api/v1/nodes/register`) carries the same data as
  the JSON array `"mesh_transports": ["wg", "quic"]`; the node derives it
  from the TXT map.
- `_ozma-ctrl._tcp` advertises `mesh_transports=wg,quic` so clients can see
  that the controller accepts either transport.
- The controller stores the parsed list on `NodeInfo.mesh_transports` and
  exposes it in `to_dict()`. Legacy mDNS records, direct registrations, and
  stored nodes default to `["wg"]`.
- Rust `MeshNode` carries the peer's list with a serde default of `["wg"]`, so
  old `--mesh-peer` JSON and peer tables stay WireGuard-only.

The node CLI is `--mesh-transport auto|wg|quic` (env
`OZMA_MESH_TRANSPORT`, default `auto`). The manager selects per peer from the
local compiled transports, the local preference, and the peer's advertised
`mesh_transports`; `MeshTransportGuard` permits at most one active transport
per peer. A QUIC-only peer is dialled with its advertised certificate pin and
becomes a `QuicMeshLink`; an explicit transport the local build/peer lacks is a
typed error, never a silent WireGuard fallback. Switching transports still
requires draining and deactivating the old link first.

### QUIC mesh identity, listener and trust

The QUIC listener is provisioned whenever mesh is enabled for `auto`/`quic`
(not kernel WireGuard, not an explicit `--mesh-transport wg`):

- A persistent self-signed TLS 1.3 certificate and PKCS#8 key are generated on
  first use with `rcgen`; the certificate CN/SAN is the Ozma node id. Files live
  in the node state directory (`$XDG_STATE_HOME/ozma/mesh`, or
  `OZMA_MESH_STATE_DIR`) as `quic-identity.cert.der` and
  `quic-identity.key.der`, both `0600`. A half-present pair is a typed error:
  regenerating one half would silently break every existing pin.
- `OZMA_MESH_QUIC_PORT` selects the UDP port (default `51821`; WireGuard keeps
  `51820`). `OZMA_MESH_BIND` selects the interface address, either `IP` or
  `IP:PORT`; without it the listener binds `0.0.0.0`.
- The SHA-256 of the DER certificate is advertised as `mesh_quic_fingerprint`
  alongside `mesh_quic_port` in `_ozma._udp`/`_ozma-mesh._udp` TXT and in direct
  registration. `MeshNode` carries both with serde defaults (`0`/absent) so
  legacy peers remain WireGuard-only.
- **Two trust modes.** With no CA configured the certificate fingerprint is the
  pinned root of trust (`MeshQuicTrustMode::SelfSignedPin`). This is the
  fallback and is reported explicitly, never selected implicitly when a CA is
  configured.
- **Mesh CA mode.** `MeshCa` loads or creates `mesh-ca.cert.der` /
  `mesh-ca.key.der` in the mesh state directory (`0600`; the key never leaves
  the node). `MeshTlsIdentity::load_or_create_issued` issues a 90-day node
  certificate (configurable validity) with CN/SAN = node id, signed by the CA;
  the certificate, key and `quic-identity.issuer.json` sidecar are persisted
  `0600`. `MeshQuicConfig` carries `ca_certificate` (DER),
  `additional_ca_certificates` (the previous CA during a rotation overlap),
  `ca_path`, `trusted_ca_fingerprint`, `revoked_fingerprints`,
  `revoked_serials` and `allow_self_signed`.
  `MeshQuicConfig::provision_with_ca(..., Some(Arc<MeshCa>))` remains the local
  signing injection point; controller-issued identities use
  `provision_with_issued` / `from_issued` / `from_issued_chain` instead.
- **Handshake checks.** In CA mode the client verifies the chain to any trusted
  CA in the configured chain, the validity window, server-auth EKU and the
  expected node id as a DNS SAN; the listener verifies the chain/client-auth EKU
  and that the leaf's SAN is a trusted node id. A CA-signed certificate for the
  wrong node id is rejected. Self-signed peers are rejected unless
  `allow_self_signed` is explicitly set (migration only). Revocations are
  checked by leaf SHA-256 fingerprint **and** by X.509 serial in both modes.
  Revoked and expired certificates surface as typed
  `TunnelCertificateRevoked`/`TunnelCertificateExpired` errors where the TLS
  alert reaches this side; other failures are `TunnelUnauthenticated` or
  `TunnelUntrustedCa`.
- **Rotation.** `MeshTlsIdentity::rotate(&ca)` issues a fresh key/certificate
  signed by the same CA and persists it atomically (`0600`).
  `QuicTunnelListener::reload_identity` swaps the TLS server configuration for
  new handshakes, `QuicTunnelConnector::set_identity` affects the next dial,
  and `MeshManager::rotate_identity` performs both, updates the advertised
  `mesh_quic_fingerprint`, and emits a secret-free `mesh.identity.rotated`
  event. Existing QUIC links keep their established session; peers that trust
  the CA need no re-pinning. Rotation is not attempted for a self-signed
  identity (typed `RotationInvalid`). Controller CA rotation additionally keeps
  the previous CA certificate as a second trust anchor for an overlap window;
  `reload_identity_with_ca_chain` installs both, and
  `QuicTunnelListener::set_revocations` / `QuicTunnelConnector::set_revocations`
  apply a verified revocation feed without dropping live links.
- An inbound certificate is accepted only if it is in the listener's trusted
  set (registered peers, or configured peers pre-trusted at startup). A trusted
  inbound link that arrives before the peer record is parked and adopted by
  `add_peer`, never silently dropped.

### Mobile enrollment, renewal, and attestation

The mobile API (`/api/v1/mobile/*`) uses a separate P-256 Mobile Client CA.
Its certificate/key pair and the device/revocation ledger live under
`OZMA_MOBILE_STATE_DIR` (default `<controller>/mobile_state`):
`mobile-ca.cert.pem`, `mobile-ca.key.pem`, and
`mobile-enrollment-state.json`, all `0600` in a `0700` directory. They are
loaded on startup; a partial, malformed, or mismatched pair/state raises a
typed `mobile_ca_*`/`mobile_state_*` error instead of regenerating the CA.

| Endpoint | Authentication |
|---|---|
| `POST /api/v1/mobile/enroll` | Single-use 10-minute enrollment token plus optional server-verified attestation token |
| `POST /api/v1/mobile/renew` | Current mTLS client certificate plus a signature from its private key |

**Client certificate source.** The controller reads the client certificate from
the ASGI TLS extension (`scope["extensions"]["tls"]["client_cert"]`), a raw
`ssl_object` or `transport.get_extra_info("peercert")`, or middleware-set
`request.state.mtls_cert_pem`. Proxy headers (`X-Client-Cert`,
`X-SSL-Client-Cert`) are ignored unless the TCP peer IP matches a CIDR in
`OZMA_TRUST_CLIENT_CERT_PROXY`; otherwise a supplied header is rejected with
`untrusted_client_cert_source`.

**Renewal proof of possession.** A renewal request carries `csr_pem` and
`renew_proof: {signature, timestamp, expires_at}`. The signature is ECDSA
P-256/SHA-256 made by the current certificate key over the canonical payload:

```
ozma-mobile-renew-proof-v1
old_cert_sha256=<hex SHA-256 of the current certificate DER>
new_spki_sha256=<hex SHA-256 of the CSR SubjectPublicKeyInfo DER>
user_id=<certificate user id>
device_id=<certificate device id>
timestamp=<unix seconds>
expires_at=<unix seconds>
```

The controller rejects missing/malformed proofs, signatures from another key,
reused proofs, proofs older than 300 seconds, proofs expiring in the past, and
proof lifetimes over 600 seconds. A CSR reusing the current key is
`renew_key_unchanged`. The replacement is issued first; the old serial is then
revoked and the ledger persisted. The optional `device_id` body field, when
present, must match the certificate.

**Attestation.** Enrollment accepts `attestation_token` and never trusts
client-supplied `key_attestation`, `play_integrity_verdict`, or `verified`
claims. A configured `AttestationVerifier` validates the token server-side and
can return `verified`; without one the device is recorded `unverified`
(`attestation_verifier_not_configured`). When `require_device_integrity` is
enabled, any verdict other than `verified` is rejected with
`403 integrity_required`, including when no verifier is configured. The
Play Integrity / Android Key Attestation / App Attest adapter is the remaining
external integration.

### Controller-issued mesh CA (QUIC identity enrollment)

The controller is the mesh CA for controller-managed fleets. It holds the
signing key; nodes only receive a leaf and the public CA chain, so peers trust
the CA instead of pinning every leaf fingerprint.

| Setting | Meaning |
|---|---|
| `OZMA_MESH_CA_ENABLED` | `1`/`true` enables the CA; unset means "enabled when `OZMA_MESH_CA_DIR` is set" |
| `OZMA_MESH_CA_DIR` | CA state directory (default `<controller>/mesh_ca`), created `0700` |
| `OZMA_MESH_CA_VALIDITY_DAYS` | Node leaf lifetime (default 90, max 365) |

The CA is an ECDSA P-256 X.509 CA valid for ten years. `mesh-ca.cert.pem` and
`mesh-ca.key.pem` are written `0600`; the private key is never serialized in an
API response or log. Only the public certificate, its lowercase hex SHA-256
fingerprint and the leaf expiry leave the controller.

Enrollment endpoints:

| Endpoint | Behaviour |
|---|---|
| `GET /api/v1/mesh/ca` | Public CA status: certificate PEM, fingerprint, CA expiry, chain and `previous_ca_not_after` during an overlap; `404 mesh_ca_not_configured` when disabled |
| `POST /api/v1/mesh/ca/enroll` | One-time enrollment token required (always, even with controller auth disabled); `{csr}` returns `mesh_ca_certificate`, `mesh_ca_chain`, `mesh_ca_expires_at`, `mesh_ca_not_after`, `mesh_ca_fingerprint` and, during overlap, `previous_ca_not_after`. The signing identity and key binding come from the token; a supplied `node_id` is only checked for mismatch |
| `GET /api/v1/mesh/ca/revocations` | Node bearer token required when auth is enabled; returns the CA-signed revocation feed |
| `POST /api/v1/mesh/ca/revoke`, `/unrevoke` | Admin; revoke/unrevoke by `node_id` (latest ledger leaf), `fingerprint`, or `serial`. Nodes apply signed feeds additively so an older feed cannot erase a revocation; un-revoking therefore requires an explicit local state clear or a fresh identity/re-enrollment before the leaf is trusted again |
| `POST /api/v1/mesh/ca/rotate` | Admin; rotate the CA with `overlap_seconds` (default 7 days) |
| `POST /api/v1/mesh/ca/overlap` | Admin; set/clear the previous-CA overlap (`0` clears) |
| `POST /api/v1/mesh/ca/enrollment-token` | Admin; create a single-use token bound to `node_id` and the CSR public key (supply `csr` or its SPKI SHA-256), with `ttl_seconds`; the token is returned once and only its SHA-256 digest is persisted |
| `POST /api/v1/nodes/register` | Auth-exempt bootstrap; plain registration still works but never grants a certificate. A CSR is signed only when the body also carries a valid `mesh_enrollment_token` bound to the same node id and key; may return a node bearer token (not an enrollment grant) |

A mesh node id must be a single lowercase DNS label
`[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?`; wildcards, slashes, spaces, dots, empty
and uppercase ids are rejected before a token is created or a CSR is signed.
Registration also rejects an unsafe `mesh_node_id` field, while legacy mDNS
`id` values remain valid for plain registration.

CSR validation requires a valid PKCS#10 signature, a subject CN exactly equal to
the token-bound `node_id`, and exactly one DNS SAN equal to it. A mismatch is
`mesh_ca_node_mismatch`; malformed PEM is `mesh_ca_csr_malformed` / missing is
`mesh_ca_csr_missing`. The leaf has CN/SAN = node id, server+client auth EKU,
`0600` key material and the CA chain. The controller records every issued leaf
in `mesh-revocations.json` (`0600`) so an operator can revoke by node id; the
node persists `quic-identity.cert.der`, `quic-identity.key.der`,
`mesh-ca.cert.pem` (a concatenated chain during overlap) and
`quic-identity.issuer.json` under the mesh state directory.

Startup order is: load the persisted node token, fetch CA status, load/renew the
leaf, fetch and verify the revocation feed, provision the QUIC listener, then
register. Direct registration carries the CSR as a fallback for controllers
that only implement the registration response. A controller without a CA, an
unreachable endpoint, or an invalid response leaves the persisted identity or
the self-signed pinning mode active; the node logs the explicit `trust_mode`
(`mesh-ca:<fingerprint>` or `self-signed-pin`).

Renewal runs every six hours. The node enrolls a fresh key/CSR when the leaf
expires within seven days or when the controller advertises a different CA
fingerprint. The response is validated against any CA in the advertised chain
and the pending key before an atomic persist; a typed failure keeps the old
identity usable. `MeshManager::reload_identity_chain` swaps the listener TLS
config and connector identity for new handshakes. Existing QUIC links survive,
and peers trusting the CA reconnect without re-pinning.

**Revocation feed.** `GET /api/v1/mesh/ca/revocations` returns
`{issued_at, expires_at, key_id, revoked: [{serial, fingerprint, reason}],
content_hash, signed_payload, signature, signature_algorithm}`. `signed_payload`
is compact canonical JSON (sorted keys) carrying `version`, timestamps, `key_id`
and the sorted revocation list; `content_hash` is its SHA-256 and `signature` is
ECDSA P-256/SHA-256 over those exact bytes with the mesh CA key. `key_id` is the
CA certificate SHA-256.

Nodes verify the feed against **every** trusted CA in the configured rotation
chain, accept each valid signature view, and merge them. Fingerprints are
global and additive; serial revocations are scoped to the signing CA key id, so
a serial from one issuer can never revoke a leaf from another issuer (the leaf
AuthorityKeyIdentifier is matched to the CA SubjectKeyIdentifier). A feed is
rejected when it is past `expires_at`, issued more than five minutes in the
future, has an excessive validity window, or has an `issued_at` that is not
newer than the last applied value for that signing CA. The last applied
`issued_at` per CA key id is persisted `0600` in
`mesh-revocation-state.json` in the node state directory, so replaying an older
valid feed cannot erase a revocation. A controller outage or unverifiable feed
never clears the current set.

Applying a feed also closes any active QUIC link whose peer certificate is now
revoked. TLS 1.3 session tickets and resumption are disabled on mesh client and
server configs (`send_tls13_tickets = 0`, `Resumption::disabled()`), so a
revoked peer cannot hide behind a cached ticket; every connection performs a
full certificate check.

During a CA rotation overlap the feed additionally carries
`signatures: [{key_id, content_hash, signed_payload, signature,
signature_algorithm}, ...]` with one entry per CA key (current first, previous
second). Each entry signs its own canonical body because `key_id` is part of the
body. A node verifies any entry whose `key_id` matches an anchor it trusts, so a
node that has not yet learned the new CA still accepts the previous-CA
signature. The Rust verifier accepts either valid entry and fails closed if none
matches the trusted CA.

**CA rotation overlap.** `POST /api/v1/mesh/ca/rotate` creates a new CA
key/certificate, archives the previous public certificate and advertises a
chain of current + previous until the overlap deadline. `mesh_ca_not_after` is
the current CA expiry and `previous_ca_not_after` is the overlap deadline (the
previous leaf trust expires with it). Rotation stages the new pair, fsyncs it,
archives the previous certificate/key and rotation state, then atomically
installs the staged pair; a crash at any point either leaves the old pair usable
or is completed from `mesh-ca.next.*` on the next start. The previous private
key is retained `0600` only for the overlap so revocation feeds can be
dual-signed, and is deleted when the overlap is cleared or has expired. Nodes
install both anchors, accept leaves signed by either until that deadline, and
after it retain only the current CA; a leaf still signed by the retired CA
forces re-enrollment. The deadline is checked inside the TLS verifier at every
handshake, not only when the identity file loads, so a long-running listener
stops trusting the previous CA without a restart. Existing links keep their TLS
session throughout.

**Enrollment auth.** Every CSR signature requires an operator-provisioned
one-time token from `POST /api/v1/mesh/ca/enrollment-token`, bound to one node
id and one CSR public key (SPKI SHA-256). Tokens expire (default one hour), are
single use, are returned once, and are persisted only as SHA-256 digests in
`mesh-enrollment-tokens.json` (`0600`). Enrollment consumes the token only after
the CSR signature/CN/SAN and key binding validate but before signing, so replay
or concurrent requests cannot mint twice. With controller auth enabled, the
revocation feed and `/api/v1/turn/credentials` still require a node bearer token
from `node_tokens.json` (or `OZMA_NODE_API_TOKEN`); that bearer token
authenticates those requests but never authorises a certificate. Registration
stays auth-exempt, stores a supplied `api_token`, and returns a node bearer
token (`node_enrollment_token`) when it minted one.

The node takes the one-time token from `--mesh-enrollment-token` /
`OZMA_MESH_ENROLLMENT_TOKEN`, or `--mesh-enrollment-token-file` (a regular file,
mode `0600`). It is sent only to `POST /api/v1/mesh/ca/enroll` and as
`mesh_enrollment_token` beside the CSR in registration; the persistent bearer
token is never used for issuance. With no one-time token the node does **not**
create a CSR or request a certificate: it uses a persisted CA-issued identity
if present, otherwise the explicit `self-signed-pin` trust mode, and logs
`mesh_enrollment_token_missing`. A rejected or failed enrollment keeps the
persisted identity and logs `mesh_enrollment_token_rejected`; there is no
unauthenticated CSR fallback. The node stores the bearer token `0600` as
`mesh-enrollment.token`.

**Operator note — rotation/re-enrollment.** A certificate can be issued only
once per one-time token, and tokens expire. To re-enroll or rotate a node's leaf,
provision a fresh token bound to the node id and the **new** CSR key, then
restart the node (or wait for the renewal loop). Reusing a consumed token,
reusing a token bound to an old CSR key, or copying a token to another node id
is rejected. Provision tokens from an admin session with the node's current CSR
(or its SPKI SHA-256); never place a token in mDNS TXT, logs or the registration
body without its CSR.

### QUIC mesh relay (TURN)

A mesh QUIC tunnel can be carried over a TURN allocation when the direct path
is blocked:

- `OZMA_MESH_RELAY=turn:host:port?transport=udp|tcp|tls` enables the relay.
  `OZMA_MESH_RELAY_USERNAME`/`OZMA_MESH_RELAY_PASSWORD` are development-only
  long-term credentials. `MeshRelayConfig` (also `MeshQuicConfig.relay`) is the
  injection point for controller/Connect-issued, scoped credentials.
- `TurnRelaySocket` is the shared `ozma-turn` adapter (`relay-socket` feature)
  used by both mesh tunnels and native sessions. It implements quinn's
  `AsyncUdpSocket` over one `TurnAllocation`: ChannelData for bound peers,
  Send/Data indications when the server refuses ChannelBind, the relayed
  address as the QUIC local address, per-peer demux, a bounded writer queue,
  background refresh, and a typed `TurnError::Expired` surfaced through the
  socket when the allocation lapses.
- Listener: on startup a node with a relay configured allocates a TURN relay
  and binds an additional QUIC listener over it. The relayed address is
  advertised as `mesh_quic_relay_endpoint` in `_ozma-mesh._udp` TXT and in the
  `MeshNode` record **only after the allocation succeeds**. A failed allocation
  logs a typed error and leaves the node direct-only; a relay candidate is
  never fabricated. TURN permissions are per-IP, so a relayed listener must
  authorize the peer's source IP (the shared relay server address in the common
  case) before its QUIC Initial can arrive.
- Connector: direct QUIC first, TURN-relayed QUIC second
  (`MeshQuicDirector`). A direct validation/authentication failure is not
  retried through the relay; transport failures are. Explicit
  `OZMA_MESH_TRANSPORT=quic` never falls back to WireGuard; both paths failing
  returns a typed `RelayUnavailable`/`RelayExpired` error.
- Relayed QUIC runs at a 1200-byte path MTU with MTU discovery disabled, so
  the four-byte TURN ChannelData header cannot push datagrams past a 1280-byte
  path.
- Credentials are short-lived, redacted from `Debug`, and never written to
  TXT, logs, errors or events.

### QUIC tunnel dataplane

- ALPN `ozma-mesh/1`, TLS 1.3 only. No custom cryptography.
- Each QUIC DATAGRAM carries `[version: u8 = 1][inner IP packet]`.
  MASQUE CONNECT-IP (RFC 9484) is the target; the compact datagram frame is
  the documented fallback until a vetted MASQUE/HTTP-3 implementation lands
  behind the same `MeshLink` contract.
- The inner MTU is 1280 or lower and is lowered further to the connection's
  datagram budget. Oversized packets get a typed
  `MeshError::TunnelPacketTooLarge` before they reach QUIC, so a narrow path
  cannot black-hole large packets. The TUN MTU must be set from the
  established link's MTU; MSS clamping remains dataplane work.
- Authentication is mutual certificate pinning: the client pins the server
  certificate SHA-256 from the mesh record, and the listener requires a client
  certificate from its trusted set. An unauthenticated listener/client mode
  does not exist. Without a mesh CA the fingerprint is the current root of
  trust; see "QUIC mesh identity, listener and trust" above for the persistent
  identity files, the 51821 default port and the documented trust gap.
- Linux TUN attachment reuses the existing bounded packet pump behind the
  `tun` crate feature. Tests use in-memory endpoints and require no root.

### Connect client tunnel transports

`ozma-client`'s Linux Connect tunnel can carry the same controller `/32`
overlay route over kernel WireGuard or the QUIC mesh tunnel:

| Selection | Behaviour |
|---|---|
| `auto` (default) | WireGuard when this host has the kernel backend and Connect returned WireGuard keys; otherwise QUIC when Connect returned `quic_endpoint` |
| `wg` / `wireguard` | Require kernel WireGuard; typed error if the backend or keys are missing |
| `quic` | Require the QUIC tunnel; typed error if QUIC fields are missing or the build lacks QUIC |

The preference is `OZMA_CONNECT_TRANSPORT`; the CLI is
`ozma-client connect-account tunnel --tunnel-transport auto|wg|quic` (the
`connect` verb remains the node-session command). Connect's optional
`transport` advertisement (`auto`, `wg`, `quic`) constrains the client; an
explicit local/remote conflict is a typed `ConnectTunnelTransportError`, never
a silent fallback.

The Connect contract extension is additive and serde-defaulted so current
responses still parse:

- `quic_endpoint` — underlay `host:port` of the QUIC mesh relay.
- `quic_fingerprint` — SHA-256 pin of the relay certificate. A missing or
  malformed pin is a typed error; there is no insecure fallback.
- `transport` — `auto`, `wg`, or `quic`.

The QUIC path uses TLS 1.3 with ALPN `ozma-mesh/1`, the existing
`QuicTunnelConnector`/`QuicMeshLink` mutual-certificate handshake, and the
established link's MTU (capped at 1280). It installs the same
`10.200.0.254/32` route through a TUN device via the mesh dataplane, then
bridges packets with the bounded pump. The per-device client certificate is
persistent under `OZMA_CONNECT_STATE_DIR` or
`$XDG_STATE_HOME/ozma/connect/quic/<device-id>`; the **Connect service must
populate the QUIC fields and trust that client certificate fingerprint** before
this path works against the production relay. That server-side contract work
is not part of this client slice.

`LinuxConnectTunnelStatus` reports `transport`, the resolved `endpoint`,
`wireguard_handshake`, `mesh_link`, `controller_reachable`, and `connected`.
`mesh_link` is the selected transport's live link health; `connected` requires
both it and an HTTP 200 from the controller `/health` route.

---

## Security Envelope

All protocols operate **inside a WireGuard mesh** (overlay network `10.200.0.0/16`, tunnel port UDP 51820). WireGuard provides mutual device authentication (Curve25519 keypairs) and encryption (ChaCha20-Poly1305) for every byte on every path. Where WireGuard is unavailable or blocked, the same overlay can be carried by a QUIC mesh tunnel with TLS 1.3 and mutual certificate pinning; the overlay address, route, DNS and policy behaviour is identical. HID/control over the legacy UDP envelope additionally requires the controller's authenticated XChaCha20-Poly1305 session and is fail-closed; all other protocols rely on the overlay.

See [security.md](security.md) for the full security architecture.

---

## Session tokens

Native session `Hello` carries a short-lived token. The token binds the
session, client, optional node, issued permissions, and an exact
issuer/audience/key-id/purpose policy to one HMAC-SHA-256 signature.

Wire form: `st3-hs256.<base64url(JSON claims)>.<base64url(HMAC-SHA-256)>`.
The MAC covers the domain separator `ozma-session-token\0` followed by the
exact bytes `st3-hs256.<payload>`, including the dot. The profile string is
authenticated, so it cannot be downgraded without breaking the MAC.
`tests/fixtures/crypto/session-token-st3-hs256-v1.json` pins a fixed
secret/claims/nonce, the canonical claims JSON, the payload, the MAC and the
complete token; `ozma-auth` and the Python fixture test must both reproduce it.

| Claim | Meaning |
|---|---|
| `iss` | Issuer. Exact match required by the verifier policy. Default `ozma`. |
| `aud` | Audience. Exact match required. Default `ozma-node`. |
| `kid` | Key id of the HMAC secret. Must be in the verifier's trusted set. |
| `purpose` | Token class. Exact match required. Default `session.media`. |
| `session_id` | The one session this token authorizes. |
| `client_id` | The paired client that may present it. |
| `node_id` | Optional node binding; media tokens always carry it in the Rust node. |
| `permissions` | Scoped permissions granted for the session. |
| `issued_at`, `expires_at` | Unix seconds; expiry is exclusive (`now >= expires_at`). |
| `nonce` | Fresh 128-bit random value for replay detection. |

**Verification policy.** The verifier requires the configured `iss`, `aud`,
and `purpose` exactly, selects the HMAC key by `kid`, and rejects any key id
that is unknown, retired, blank, or over 128 bytes. Node media admission calls
`verify_for_node`, then checks that the token's `session_id` matches the
`Hello` and its `client_id` matches the session owner. Any mismatch, malformed
claim, bad MAC, unknown key, or replayed nonce is a typed `token.invalid`;
expiry remains `token.expired`.

**Replay cache.** `TokenVerifier` can keep a bounded
`{nonce -> forget_at}` cache. Entries are retained until the token expires or
the configured TTL passes, whichever is sooner; at capacity the entry closest
to expiry is evicted. The Rust node enables it with a 3600 s TTL and 4096
entries. The cache is best-effort: a stateless verifier, a restart, or an
eviction still relies on short token lifetimes to bound replay. Keep token TTLs
short and do not treat the cache as durable single-use state.

**Rotation.** Add the new `{kid, secret}` to every verifier first, switch the
issuer's active `kid` (and policy if it changes), keep both keys trusted for at
least the longest token TTL plus clock skew, then remove the old key. A token
signed by a retired key id is rejected. Rotation does not require a profile
change.

**Cutover.** `st2-hs256` tokens and the older profile-less envelope are
rejected explicitly; there is no dual-read. This is the one-release rollback
boundary: the previous release still verifies what it issued, but this release
requires clients and controllers to re-request an `st3` token. A client that
caches an offer token across the upgrade must fetch a new offer.

---

## Port Assignments

Port 51820 is the only port exposed on the physical network. All other ports are bound to the WireGuard overlay interface.

| Port | Proto | Direction | Purpose |
|---|---|---|---|
| **51820** | **UDP** | **Any ↔ Controller** | **WireGuard tunnel** |
| 51821 | UDP | Any ↔ Any | QUIC mesh tunnel listener (`OZMA_MESH_QUIC_PORT`) |
| 7331 | UDP | Controller → Node | HID keyboard/mouse reports (AEAD session required; legacy UDP) |
| 7332 | UDP | Controller → Node | MJPEG camera feed |
| 6980 | UDP | Bidirectional | VBAN uncompressed audio |
| 7340 | UDP | Bidirectional | Opus RTP compressed audio |
| 7380 | TCP | Any → Controller | REST API + WebSocket |
| 7381 | TCP | Any → Controller | MCP server (AI agent interface) |
| 7382 | TCP | Node → Controller | Node HTTP API |
| 443 | TCP | Any → Controller | HTTPS (service proxy, when certs available) |

When `OZMA_MESH_TRANSPORT=quic` (or `auto` selects the QUIC tunnel), the mesh
link listens on its own configurable UDP port instead of 51820. WireGuard's
port remains 51820 and the two transports are never active to the same peer.

---

## Discovery (mDNS/DNS-SD)

Nodes announce themselves using mDNS.

**Service type**: `_ozma._udp.local`

**Instance name format**: `ozma-<role>-<last4mac>`

**TXT record fields**:

| Key | Example | Meaning |
|---|---|---|
| `proto` | `1` | Protocol **major** as an integer. Legacy: kept for one compatibility window; prefer the pair below. |
| `proto_major` | `1` | Protocol major version. |
| `proto_minor` | `0` | Protocol minor version, paired with `proto_major`. |
| `role` | `node`, `video-node`, `room-mic` | Node function |
| `cap` | `hid,audio,camera` | Comma-separated declared capabilities |
| `api_port` | `7382` | Node HTTP API port |
| `quic_port` | `4433` | Native QUIC/WebTransport port, when enabled |
| `hid_port` | `7331` | HID listener port (legacy UDP, AEAD session required) |
| `audio_port` | `6980` | VBAN audio port |
| `stream_port` / `stream_path` | `7382` / `/hls` | Capture stream endpoint |
| `hw` | `milkv-duo-s` | Hardware platform identifier |
| `fw` | `0.1.3` | Firmware version string |
| `machine_class` | `workstation` | `workstation`, `server`, `kiosk` or `camera` |
| `mesh_transports` | `wg,quic` | Mesh tunnel transports the node can activate (legacy: `wg`) |
| `mesh_quic_port` | `51821` | QUIC mesh listener UDP port, when provisioned |
| `mesh_quic_relay_endpoint` | `203.0.113.10:50000` | Relayed QUIC endpoint, advertised only after a TURN allocation succeeds |
| `mesh_quic_fingerprint` | `ab12…` | SHA-256 pin of the node's QUIC certificate (current trust root) |

**Controller behavior**:

1. Listens for `_ozma._udp.local` announcements on startup.
2. Negotiates the protocol version: prefers `proto_major`/`proto_minor`, falls
   back to the integer `proto` as `major.0`, accepts an older minor, and rejects
   a different major.
3. Extracts capabilities and builds node inventory.
4. Re-queries every 60 seconds; marks nodes offline if they stop responding.
5. Emits `node.online` / `node.offline` WebSocket events on inventory changes.

---

## HID Protocol

```
Byte 0: packet type
  0x01 = keyboard
  0x02 = mouse

Keyboard payload (8 bytes):
  [modifier, 0x00, key1, key2, key3, key4, key5, key6]
  Standard HID boot protocol report.

Mouse payload (6 bytes):
  [buttons, x_lo, x_hi, y_lo, y_hi, scroll]
  X/Y are 0–32767 absolute coordinates.
```

The Controller captures evdev events, translates to HID reports, and sends them
over UDP to the active node's HID port **only after an authenticated encrypted
session is established** (see [Encrypted Wire Format](#encrypted-wire-format)).
The legacy UDP envelope is the `0x01`/`0x02` payload inside the AEAD frame, not
the bare `type || payload` bytes. If the active node has no session, the
controller drops and counts the event; there is no plaintext fallback.

---

## VBAN Audio

VBAN is a simple audio-over-UDP protocol. 28-byte header + raw PCM payload.

```
Offset  Len  Field
0       4    Magic "VBAN"
4       1    Sample rate index
5       1    Samples per frame minus 1
6       1    Channels minus 1 (0 = mono, 1 = stereo)
7       1    Format (low nibble) + codec (high nibble). 0x01 = PCM int16
8       16   Stream name (null-padded ASCII)
24      4    Frame counter (uint32 little-endian)
28+     N    Raw PCM samples (interleaved channels, little-endian int16)
```

Typical config: 48000 Hz, 256 samples/frame, stereo, PCM int16.
Frame rate = 48000/256 ≈ 187.5 Hz, payload = 1024 bytes/frame.

---

## REST API

Base URL: `http://<controller>:7380/api/v1`

### Core endpoints

| Method | Path | Description |
|--------|------|-------------|
| GET | `/nodes` | List registered nodes |
| POST | `/nodes/register` | Node self-registration |
| POST | `/switch/{node_id}` | Set active node |
| GET | `/scenarios` | List scenarios |
| POST | `/scenarios` | Create scenario |
| POST | `/scenarios/{id}/activate` | Activate scenario |
| WS | `/events` | Real-time event stream |

### User management endpoints

| Method | Path | Scope | Description |
|--------|------|-------|-------------|
| GET | `/users` | read | List all users |
| GET | `/users/me` | read | Current authenticated user |
| GET | `/users/{id}` | read | Get user by ID |
| POST | `/users` | admin | Create user |
| PUT | `/users/{id}` | write | Update user (own profile) or admin (any) |
| DELETE | `/users/{id}` | admin | Delete user |

### Service proxy endpoints

| Method | Path | Scope | Description |
|--------|------|-------|-------------|
| GET | `/services` | read | List registered services |
| GET | `/services/{id}` | read | Get service details |
| POST | `/services` | write | Register a service |
| PUT | `/services/{id}` | write | Update service |
| DELETE | `/services/{id}` | write | Remove service |
| GET | `/services/{id}/health` | read | On-demand health check |

### Sharing endpoints

| Method | Path | Scope | Description |
|--------|------|-------|-------------|
| GET | `/shares` | read | List grants (given + received) |
| GET | `/shares/{id}` | read | Get grant (grantor/grantee/admin only) |
| POST | `/shares` | write | Create share grant |
| DELETE | `/shares/{id}` | write | Revoke grant (grantor/admin only) |
| GET | `/peers` | read | List linked peer controllers |
| POST | `/peers` | admin | Link a peer controller |
| DELETE | `/peers/{id}` | admin | Unlink peer |

### Routing graph endpoints

| Method | Path | Scope | Description |
|--------|------|-------|-------------|
| GET | `/graph` | read | Full routing graph (devices + links) |
| GET | `/graph/devices` | read | List all graph devices |
| GET | `/graph/devices/{id}` | read | Get device by ID |
| GET | `/graph/links` | read | List all graph links |

### Routing engine endpoints

| Method | Path | Scope | Description |
|--------|------|-------|-------------|
| GET | `/routing/intents` | read | List all built-in intents |
| GET | `/routing/intents/{name}` | read | Get intent by name |
| GET | `/routing/explain` | read | Explain current routing decision |
| GET | `/routing/feasibility` | read | Check path feasibility |
| GET | `/routing/pipelines` | read | List cached pipeline recommendations |
| GET | `/routing/simulate` | read | Simulate routing for a given intent |
| GET | `/routing/measurement_engine` | read | Measurement engine status |
| GET | `/routing/binding_loop` | read | Binding loop status |
| GET | `/routing/bindings` | read | List all registered bindings |
| GET | `/routing/bindings/current` | read | Currently active binding + intent |
| POST | `/routing/evaluate` | write | Evaluate intents against current state |
| POST | `/routing/probe/{link_id}` | write | Trigger on-demand ICMP probe for a link |
| POST | `/routing/bindings/evaluate` | write | Run one binding evaluation cycle |

### Monitoring endpoints

| Method | Path | Scope | Description |
|--------|------|-------|-------------|
| GET | `/monitoring/journal` | read | Query monitoring journal (type/device/severity/since filters) |
| GET | `/monitoring/metrics/{device_id}` | read | All metric series for a device |
| GET | `/monitoring/health` | read | Aggregated system health summary |
| GET | `/monitoring/trends` | read | Active trend alerts |
| GET | `/monitoring/link/{link_id}/history` | read | Link metric history (`?metric=latency_ms&tier=1&limit=N&since=T`) |

### External publishing endpoints

| Method | Path | Scope | Description |
|--------|------|-------|-------------|
| GET | `/publish` | read | List published services |
| POST | `/publish` | write | Publish a service externally |
| PUT | `/publish/{id}` | write | Update (public mode requires admin + confirmation) |
| DELETE | `/publish/{id}` | write | Unpublish |

### Identity Provider endpoints

These are mounted at the root, not under `/api/v1`:

| Method | Path | Description |
|--------|------|-------------|
| GET | `/.well-known/openid-configuration` | OIDC discovery document |
| GET | `/auth/jwks` | JSON Web Key Set |
| GET | `/auth/login` | Login page |
| POST | `/auth/login` | Password authentication |
| GET | `/auth/login/{provider}` | Social login redirect |
| GET | `/auth/callback/{provider}` | Social login callback |
| POST | `/auth/logout` | End session |
| POST | `/auth/token` | OIDC token endpoint |
| GET | `/auth/userinfo` | OIDC userinfo endpoint |

### WebSocket Events

Events are JSON objects with a `type` field:

```json
{"type": "node.online", "node_id": "ozma-node-a3f2", "caps": ["hid", "audio"]}
{"type": "scenario.activated", "scenario_id": "workstation"}
{"type": "audio.volume_changed", "node_id": "vm1", "volume": 0.75}
{"type": "remote_desktop.consent_request", "session_id": "...", "node_id": "..."}
{"type": "agent.approval_required", "action_id": "...", "action": "click", "node_id": "..."}
{"type": "user.created", "user": {"id": "...", "username": "alice", ...}}
{"type": "user.deleted", "user_id": "..."}
{"type": "service.registered", "service": {"id": "...", "name": "Jellyfin", ...}}
{"type": "service.removed", "service_id": "..."}
{"type": "share.created", "grant": {"id": "...", "grantor_user_id": "...", ...}}
{"type": "share.revoked", "grant_id": "..."}
{"type": "peer.linked", "peer": {"id": "...", "name": "...", ...}}
{"type": "peer.unlinked", "controller_id": "..."}
{"type": "service.published", "entry": {"id": "...", "mode": "private", ...}}
{"type": "service.unpublished", "entry_id": "..."}
```

---

## Encrypted Wire Format

All node-to-controller traffic uses AEAD encryption after session establishment.

```
Byte 0:      Version (0x01)
Byte 1:      Packet type (plaintext, in AAD)
Bytes 2-9:   Nonce counter (8 bytes, big-endian, monotonic)
Bytes 10-N:  Ciphertext + 16-byte Poly1305 MAC
```

- **AEAD cipher**: XChaCha20-Poly1305 (libsodium)
- **Key derivation**: HKDF-SHA256 from X25519 DH shared secret
- **Nonce**: 16-byte seed (from HKDF) + 8-byte counter = 24 bytes
- **AAD**: version + packet_type + counter
- **Overhead**: 26 bytes per packet (1 ver + 1 type + 8 counter + 16 MAC)
- **Replay protection**: Sliding window (64 for HID, 512 for audio)

### Packet Types

| Type | Value | Payload |
|------|-------|---------|
| Keyboard | 0x01 | 8-byte HID boot protocol report |
| Mouse (absolute) | 0x02 | 6-byte absolute mouse report |
| Audio | 0x03 | VBAN or Opus frame |
| Control | 0x04 | JSON control message |
| Mouse (relative) | 0x05 | Relative motion report |
| Keepalive | 0xFF | Empty |

### Session Establishment

1. Controller sends: version + ephemeral X25519 pubkey + Ed25519 signature + certificate + timestamp
2. Node verifies certificate against mesh CA, verifies signature
3. Node responds: version + ephemeral pubkey + signature + certificate + timestamp
4. Both compute X25519 DH → HKDF-SHA256 → session keys (separate send/recv)
5. Channel binding: both verify a session ID derived from the transcript hash
6. PyNaCl is mandatory for all of the above. If it is missing, the controller
   raises `CryptoConfigError` at startup and does not run degraded. There is no
   plaintext or HMAC-only transport mode; `OZMA_ALLOW_INSECURE_TRANSPORT` has
   been removed. Unauthenticated HID events are dropped and counted.

## Message Versioning

The protocol package version is `ozma.v1`. A new major version may break the
wire contract; a new minor version only adds messages or fields and must remain
readable by older decoders. `ProtocolVersion` is exchanged in `Hello`,
`HelloAck`, mDNS (`proto_major`/`proto_minor`), direct registration
(`protocol: {"major": n, "minor": n}`), and the `X-Ozma-Protocol: <major>.<minor>`
HTTP header. A peer that omits it predates negotiation and is treated as the
legacy minor (`major.0`); a different major fails with the typed
`unsupported_protocol` error.

`Hello` and `HelloAck` are always JSON so legacy clients can negotiate without
encoding sniffing. `HelloAck.wire_format` selects the encoding for every later
control message: native peers select protobuf, browser and legacy peers keep
JSON for the documented compatibility window.

Post-handshake control therefore follows `HelloAck.wire_format`. Both sides
encode and decode with one shared codec (`ozma-protocol-convert`): protobuf for
native sessions and JSON for the legacy/debug path. Consequences:

- A `Hello` or `HelloAck` encoded as protobuf is rejected with a typed
  `invalid_request`; the handshake is JSON.
- A frame that fails to decode in the negotiated format is a typed error. There
  is no fallback to the other format and no encoding sniffing.
- Unknown protobuf fields are skipped by the generated decoder, so a newer peer
  can add fields without breaking an older one.
- Browser WebTransport negotiates JSON until its out-of-band control senders
  move to the shared codec.

The legacy UDP AEAD envelope is separate from the session protocol and remains
in use by controller-compatible HID/audio until the encrypted path is
implemented by the Rust node. It is fail-closed: HID requires an authenticated
session and is dropped otherwise, PyNaCl is mandatory, and no plaintext or
HMAC-only fallback exists. The table above is the implementation contract;
the older `protocol/specs` documents (which used different values) are retired
and now live, unedited, in `sdk/spec/prose/protocol/`. The SDK owns the
protocol specifications; this document is a summary, not the contract.
