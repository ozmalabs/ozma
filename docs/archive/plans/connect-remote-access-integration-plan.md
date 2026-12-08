# Ozma Connect remote-access integration plan

**Status (2026-12-03):** the Linux `connect-account` CLI supports hidden-prompt
invite redemption/login, owner-scoped inventory, logout, and the `service`
command's selected controller-user login and fixed read-only RPC path. The
optional Linux routed tunnel supports kernel WireGuard and pinned-certificate
QUIC, both through TUN and host route configuration requiring administrator
privileges. Private Connect has bounded grant-bound SDP/ICE signaling and
proof-checked mTLS adapter admission implemented and synthetic-staging-accepted.
Public `main` now includes the WebRTC offerer and answerer, encrypted admission,
fixed controller-user login, authenticated read-only RPC backend, protected
runtime configuration/secret loading, and a runnable controller-service
sidecar with a bounded session runner. Offline release build of the sidecar
and local client checks pass. On 2026-12-03, a synthetic staging v2 grant
passed invalid-proof denial, nonce-bound consume, replay denial, and lease
renewal through the mTLS edge; each response was `no-store`. Synthetic state
was removed and its temporary certificate revoked afterward. This proves the
staging admission API, not an external end-to-end DataChannel session.
External session and lease/revoke acceptance, sidecar installation on a real
controller, selected-user UX, and operational rollout remain alpha gates.
TURN policy also remains deferred. The SDK QUIC mesh tunnel is separate routed-IP work: Connect
scoped authorization/configuration, certificate lifecycle, and external QUIC
acceptance remain outstanding. The Rust client details and platform constraints are in
[`connect-remote-access-rust-alpha.md`](../../connect-remote-access-rust-alpha.md).

## Boundary and platform scope

Keep account, device selection, and user-facing explanations in an Ozma-owned
application surface. Standard local operation and remote service access must
work without root/admin, TUN creation, kernel WireGuard, device adapters, or
operating-system route changes. Use authenticated application/service channels
with explicit controller/node service authorization. Do not turn these
channels into arbitrary IP forwarding or a generic proxy.

A browser page must never receive a private key, invoke arbitrary commands, or
silently request elevated access. The current `ozma-desktop` shell is
Windows-only; platform-specific userspace transports still need acceptance on
each supported alpha platform. The standard alpha journey must not depend on a
Linux-only tunnel adapter.

Keep the TUN-based WireGuard and QUIC routed tunnels as separate optional modes
for users who explicitly want transparent IP access and can grant host
privileges. QUIC is an implemented transport choice for the current Linux
`/32` tunnel contract, not the SDK's complete routed mesh roadmap. If the
browser setup UI controls those optional Linux components, use an explicit native app handoff
or a narrow loopback protocol with strict origin/CSRF checks, fixed operations,
and no generic command execution. Any privileged helper must use OS
authorization and keep Connect credentials outside helper IPC. Private-key
handoff needs its own reviewed design; it is not a prerequisite for the
standard service-access path.

## Implementation stages

### 1. Complete the Connect client contract

- [x] Add typed owner-scoped `GET /api/v1/controllers` and `GET /api/v1/devices`
  methods matching the private API schemas. Preserve server status and
  provisioning states; do not infer controller ownership client-side.
- Keep login, invitation redemption, session lookup/refresh/logout, enrollment,
  device config, and revocation on the existing `ConnectClient` boundary.
- [x] Handle unknown lifecycle states by failing deserialization closed rather
  than treating them as authorization to connect.
- Document contract versioning across public client and private service releases.

**Gate:** a native client can list only the signed-in user's controllers and
devices and can identify a device that is active, pending, revoked, or in an
error state.

### 2. Add protected account/session persistence

- [x] Store Connect access/refresh credentials in the Linux OS credential
  service; the session and last-account locator are bound to the normalized
  Connect service URL. Do not
  put them in settings files, logs, browser storage, CLI arguments, or the
  controller's local API token store.
- Serialize refresh for each account. Persist the rotated refresh credential
  atomically before another request can use the previous value. Explicit logout
  revokes then removes the stored session; add stale-session cleanup on server
  rejection and account removal.
- Keep device WireGuard private keys and pending registration IDs in the
  existing protected device-key store, separate from account credentials.
- [x] Make first-time invite activation and login explicit in the Linux CLI;
  passwords and invitation codes use hidden terminal prompts. The CLI does not
  automatically refresh tokens; expired sessions require re-login until
  refresh can be serialized across processes.

**Gate:** restart the app and recover the account/device inventory without
reusing a consumed refresh token or exposing credentials in application logs.

### 3. Build a user-triggered Linux onboarding and device flow

The account and inventory CLI is unprivileged. The current kernel tunnel is an
optional administrator-enabled feature; do not make its helper a prerequisite
for ordinary Ozma remote access. Do not run the whole process as root: that can
switch to a different Secret Service identity.

#### Required alpha path: userspace service access

- The service-access contract and private backend signaling/admission slice
  are implemented and accepted in synthetic staging. The Rust client offerer
  drives the typed Connect signaling methods, authenticates the adapter pin,
  encrypts all fixed-RPC frames, and does not return a channel until Connect
  admission succeeds. `connect-account service` performs one selected
  read-only RPC without TUN or routes. The controller adapter that answers and
  renews the Connect lease is still absent. The device's optional WireGuard
  config does not grant or establish this application service channel. Keep
  Connect backend code private.
- Let the user select an owned controller and a named, explicitly supported
  service. Keep the allowed service set and authorization bound to the signed-in
  account, enrolled device, and controller/node identity. Do not infer access
  from discovery or from possession of a WireGuard key.
- Use an unprivileged WebRTC DataChannel for the fixed typed controller RPC.
  The client is the offerer and the controller-side adapter is the answerer.
  Try direct ICE first. TURN stays disabled until paired-peer destination
  restrictions and abuse limits are implemented and proven; only then may it
  relay opaque DTLS packets. TURN provides transport only; Connect authorization and
  controller JWT permissions remain separate. Do not prompt for elevation or
  install system routes during this flow.
- Show service identity, authorization state, selected path (direct or
  relayed), connection health, and actionable failure/retry state separately.
- Reconnect after address/NAT changes without changing the logical device
  identity. On revoke or grant expiry, deny new channels and terminate active
  service sessions within the server contract's documented bound.
- Keep local Ozma operation available when Connect or the network is down. Do
  not silently expose a public endpoint or widen a service grant as fallback.

**Userspace gate:** from a non-admin device on an external network, an invited
user reaches the selected typed controller RPC. Prove direct ICE success where
possible and force direct-path failure to prove TURN packet relay, then verify
reconnect, revoke, expiry, Connect outage, and truthful path status without OS
route changes.

#### Private Connect signaling and session-admission status (staging accepted)

- Implemented in the private server: enrollment accepts and validates an
  optional standard-base64 raw 32-byte Ed25519 `service_proof_public_key`,
  allows a one-time null-to-key upgrade for an otherwise identical
  registration, snapshots the key into new grants, and rejects service offers
  for devices without it.
- Implemented in the Rust `connect-account enroll` flow on Linux, Windows, and
  macOS. It stores a separate Ed25519 proof key in the platform credential
  manager (Linux Secret Service, Windows Credential Manager, or macOS Keychain)
  across retries, and sends only the public key. The key is never derived from
  or reused as the WireGuard X25519 key. Enrollment does not create a tunnel or
  change host routes. Unsupported platforms and custom stores without protected
  proof-key support omit the field and remain ineligible for service-session
  offers. Windows/macOS native-target compile CI is defined, but native-store
  acceptance remains pending before claiming alpha support; no end-to-end
  application service channel is implemented yet.
- A Windows/macOS `ozma-client` native-target compile workflow is now defined;
  it checks the library and binaries on native Windows and macOS runners.
  This is a compile gate only and does not exercise the OS credential stores.
  Future native-store acceptance should use random disposable account,
  registration, and device identifiers and verify: proof-key write and reload
  across a fresh store instance; binding the registration to a device while
  preserving the same public key; removal of the pending entry after binding;
  retry-safe repeated binding; rejection of conflicting account/device
  bindings; removal of a bound proof key during device cleanup; and removal of
  a pending proof key during registration cleanup. Each acceptance run must
  clean up all generated native-store entries, including after failed steps.
- **Implemented and staging-accepted in private Connect:** bounded SDP/ICE
  rendezvous uses separate user-bearer and paired-adapter mTLS directions,
  exact live-grant/controller/device/service binding, ordered PostgreSQL
  writes, request/session/rate/lifetime bounds, no-store responses, and
  consume/revoke/expiry cleanup. Migration `0011_service_session_signals` is
  deployed to the isolated staging database. Synthetic staging acceptance
  passed concurrent offer serialization, client offer/ICE, adapter mTLS
  offer-read/answer/ICE, Ed25519 challenge proof, one-time ticket consumption,
  replay denial, and signaling closure/event purge on consume. Synthetic rows
  were removed, the temporary client certificate was revoked, and its refreshed
  CRL was deployed and verified at the edge. The backend code and hosted APIs
  remain in the private Connect repository; none of them has been moved into
  this public Ozma tree. Connect carries signaling only, never DataChannel
  bytes.
- **TURN remains disabled.** Do not issue TURN credentials until a deployed
  peer-permission policy proves that a grant can relay only to its paired
  WebRTC peer and blocks private, loopback, link-local, metadata-service, and
  unpaired public destinations. Prove allocation, bandwidth, lifetime, and
  abuse limits, and that credentials cannot be used as a general UDP relay.
  Never put a Connect bearer token or TURN password in a URL or log.
- The first connected alpha uses versioned application-layer ECDH because the
  browser API and current webrtc-rs public surface do not expose a DTLS exporter.
  Private Connect v2 offers now snapshot a separate adapter Ed25519 app-signing
  key, and private consume reconstructs the nonce-bound transcript and verifies
  both the adapter and enrolled-client signatures before one-time ticket
  consumption. The Rust primitive performs X25519 agreement, transcript-bound
  HKDF, role-specific Finished MACs, and sequenced ChaCha20-Poly1305 framing.
  Rust and Python share a transcript-hash conformance vector. The isolated
  controller-service test exercises bounded v2 handshake wire messages,
  encrypted `ClientReady`/`Admitted` controls, grant-consume ordering, and RPC
  over a loopback DataChannel. The public Rust client drives Connect signaling
  and performs the client side of this handshake; the controller sidecar
  consumes and renews grants through mTLS. A synthetic staging v2 admission
  smoke passed proof denial, nonce-bound consume, replay denial, and lease
  renewal, but does not run the Finished handshake or DataChannel. External
  end-to-end acceptance remains required before enabling peers. A
  terminating-proxy test and reconnect with fresh key material remain required.
  Browser support is deferred until the enrolled proof-key operations work in
  WebCrypto. Private
  Connect's proof verification, atomic grant consume, short-lease renewal, and adapter mTLS
  routes are implemented and passed the
  synthetic staging acceptance above. The public `ConnectClient` now exposes
  typed user-bearer signal methods used by the native WebRTC offerer. The
  controller-side adapter now invokes the signer, consumes the grant, and
  renews the lease. External DataChannel and lease/revoke acceptance remain
  required before selected users can be enabled. TURN remains
  disabled pending paired-peer policy proof; if enabled later it will relay
  opaque DTLS packets only, never authorize service requests.
- Keep controller-user authentication separate from Connect account auth. The
  proposed selected-tester flow below provisions a local controller user and
  uses a fixed `auth.login` operation after channel admission; the adapter
  retains that user's JWT only for the channel and preserves target scopes.
  The client and adapter now implement this flow; selected-user UX and external
  credential-handling acceptance remain. Never forward a Connect bearer as a
  controller JWT.
- Treat the five-minute ticket expiry as the admission deadline. After
  admission, have the controller adapter renew an authenticated status lease
  every 5–10 seconds, with each lease capped at 10 seconds. Revoke or invalid
  state denies renewal; close DataChannels within 30 seconds. If Connect is
  unreachable, fail closed within 15 seconds. Polling current grant state is
  the initial alpha mechanism; a durable push/outbox can follow if measured
  needs justify it.
- The typed offer client receives authorization offers; `ConnectClient` writes
  client-direction signals and reads adapter-direction signal batches; the
  native WebRTC offerer consumes those APIs and verifies the protected-key
  transcript. The controller adapter consumes the grant, authenticates to the
  controller, and renews the lease. No production end-to-end service
  channel has yet been externally accepted. UI must not report connected until
  that complete path is accepted.

#### Service transport endpoint and DataChannel scope (selected; read-only RPC implemented)

- Do not treat the existing native `ozma-webrtc` helper as the endpoint for
  `ozma.controller.ui-api`. That helper runs with an Ozma node and serves node
  display sessions; adding a DataChannel there would terminate at that node,
  not at the controller UI/API service.
- Put the DataChannel answerer at the controller service that owns the typed
  RPC. Connect rendezvous carries bounded SDP/trickle signaling only; TURN
  relays opaque DTLS packets when direct ICE fails. There is no separate
  application-data gateway in this first WebRTC path, and Connect does not
  forward service bytes.
- **Controller adapter placement (implemented; acceptance remains):** a small
  `ozma-controller-service-adapter` sidecar alongside the Python controller,
  with its own Rust workspace/lockfile and only the `webrtc-rs` DataChannel
  dependencies. Do not extend `ozma-webrtc-native`: it is a node-side media
  helper with OpenH264/PipeWire dependencies and a Unix-socket protocol for
  video offers/candidates/bitrate, not the controller API. The sidecar verifies
  the v2 application-layer handshake, pinned adapter signature, both Finished
  MACs, and encrypted DataChannel frames before it consumes a grant. The
  synthetic staging smoke accepted the separate HTTP proof/consume/renew
  contract; it does not validate this live peer flow. The adapter
  runtime, sidecar process, and controller backend are implemented. Its only
  controller HTTP calls are the fixed
  `/api/v1/auth/token` and `/api/v1/remote-control` endpoints over the local
  trusted interface; it retains the selected user's controller JWT in memory
  for that session and never substitutes Connect credentials. Connect's
  private mTLS listener/auth dependency, v2 consume/renew contract, and bounded
  rendezvous are implemented; run external DataChannel acceptance against the
  answerer before any selected users are admitted.
  The existing `ozma-controller-service` package contains a local DataChannel
  test and fixed read-only RPC framing/dispatch. It now also has a direct-ICE
  answerer wired to the mTLS Connect client, with public-candidate filtering,
  v2 channel admission, consume-before-Admitted ordering, and lease-driven
  WebRTC teardown. A bounded runner polls grants and supervises up to sixteen
  sessions. Production configuration/secret loading, controller-user login,
  and the authenticated RPC backend are implemented. External v2 acceptance,
  packaging/service deployment, and selected-user UX remain open.
- **Implemented target-side slice:** `POST /api/v1/remote-control` accepts
  only `controller.summary`, `nodes.list`, and `nodes.get_status`. It uses
  strict request/response models, requires enabled controller authentication,
  JWT `read` scope, and per-node `use` permission, and omits node host/IP,
  ports, and tokens. For this route, unowned/unassigned legacy nodes fail
  closed unless the user is the explicit node owner, parent-machine owner, or
  has an explicit `use`-level share; JWTs missing a user identity are rejected.
  Ordinary controller routes retain their existing unowned-node behavior. This
  prepares the controller RPC surface; it does not create a Connect channel.
- Continue with fixed typed controller RPC for v1, optionally presented
  through a deliberately small remote-control UI. The existing full React
  controller UI depends on a broad REST surface, GraphQL, WebSockets, and media
  routes; a same-origin proxy for that UI would expose too much for the first
  alpha. Add only explicitly scoped node-session, power, and display actions
  after defining their request/response schemas and target-side permissions.
  Every node ID and session ID must be checked against the selected controller.
  GraphQL, arbitrary HTTP methods/paths, terminal/input WebSockets, service
  proxy routes, and media streams stay out of v1.
- Controller JWT authentication and its user scopes remain required at the
  target. A Connect grant authorizes the transport only; it does not create a
  controller user or replace controller login. The alpha deployment must keep
  controller authentication enabled because the current disabled-auth mode
  grants all scopes. Do not forward or reinterpret Connect bearer tokens as
  controller credentials.
- **Selected-tester credential flow (implemented; external acceptance open):** Connect
  invitation acceptance proves access to Connect, not to an Ozma controller.
  For alpha, an operator separately provisions each selected tester as a local
  controller user and grants that user only the required node `use`
  permissions. The user supplies the controller username/password in the
  Connect client after the adapter has verified device proof, atomically
  consumed the Connect grant, and opened the admitted WebRTC DataChannel. Add
  one fixed `auth.login` adapter operation submits those credentials only
  to the controller's existing `POST /api/v1/auth/token` endpoint over its
  local trusted interface. Require a non-empty username and an enabled local
  `UserManager`; do not fall back to the legacy password-only admin token path.
  The adapter keeps the resulting controller JWT in memory for that channel,
  never sends it to Connect or returns it to the client, and attaches it only
  to the fixed `/api/v1/remote-control` call for each RPC.
  Keep the existing controller login, role-to-scope mapping, read-scope check,
  and per-node `use` check authoritative. This is a constrained credential
  bootstrap for real controller users, not a Connect-to-controller identity
  mapping or service account.
- Rate-limit login attempts per channel and controller user, use generic login
  failures, never log/store passwords or target JWTs, clear channel credential
  state on close/revoke/lease expiry, and reject another `auth.login` after
  successful authentication. Logout closes the channel; a fresh channel is
  required for another login. Do not add arbitrary path forwarding. Controller
  users and their passwords remain managed locally for alpha; automatic
  provisioning/identity federation is deferred. Verify credential handling
  during deployed end-to-end acceptance before selected-user rollout.
- **DataChannel RPC v1 framing and local transport experiment:** the public
  `ozma-client/src/service_rpc.rs` defines strict typed request/response frames,
  with an 8 KiB request bound and 64 KiB response bound. The isolated
  `ozma-controller-service` crate tests a local loopback DataChannel and has a
  fixed read-only dispatcher and production sidecar. This path is now wired to
  Connect admission and controller authentication; external acceptance remains. Use
  one ordered, reliable DataChannel and UTF-8 JSON messages. The implemented
  frame shape uses `contract_version`, `request_id`, `operation`, and optional
  `node_id`; success frames echo the version, request ID, and operation with a
  typed `result`, while error frames carry a finite `error.code` and no free-
  form message. It supports only `controller.summary`, `nodes.list`, and
  `nodes.get_status` plus the fixed `auth.login` request; it does not use a
  `type`/`payload` envelope. The adapter maps these fields to the
  controller's existing `/api/v1/remote-control` request model and maintain
  controller authentication separately. Reject unknown fields, versions,
  operations, and malformed IDs; never accept URLs, paths, host/port, or
  transport candidates inside RPC messages.
- **Proposed adapter runtime limits (not yet enforced end to end):** 16 in-flight
  requests, 30-second request deadline, 60-second idle timeout, and 30 requests
  per second with a burst of 60 per session. The local framing bounds requests
  to 8 KiB and responses to 64 KiB; enforce frame limits before parsing in the
  adapter. Reject oversized frames before JSON parsing, close on repeated
  protocol violations, and close on channel loss. V1 has no chunking, binary
  payloads, streaming responses, or arbitrary method calls; any display/media
  feature needs a separately reviewed contract.
- The adapter must bind the channel to the admitted grant's exact device,
  controller, and service tuple, but must still call the existing target RPC
  under a real controller JWT so target-side scopes and node permissions are
  checked on every request. The proposed local-user login/bootstrap is a
  flow is implemented; do not ship a channel adapter that substitutes a
  Connect token or silently bypasses controller auth. Bind
  admission to the Ed25519 proof challenge and exact service tuple; keep
  target-side authorization active after transport admission.
- Reuse of the current node media helper is only a transport prototype option
  for a node service with an explicit node service ID. It does not satisfy the
  controller UI/API service gate or change the direct-target/controller-adapter boundary.

#### Linux helper security design

Keep the user-session coordinator responsible for Connect API calls, account
tokens, Secret Service access, device-key lifecycle, and config validation. The
root helper receives no Connect token, API URL, account/registration ID, DNS or
health URL, and offers no generic process execution or caller-supplied program
arguments. Expose only bounded `start`, `stop`, and `status` operations through
a protected Unix socket or system D-Bus; verify the caller with peer credentials
and enforce the OS authorization policy. The helper tracks only its own
UUID-derived interfaces.

The helper must independently validate all network inputs: one derived
interface name, an address inside the assigned `10.200.0.0/24` range, exactly
the authorized controller `10.200.0.254/32` route, a single peer, bounded MTU
and keepalive, and a validated key and relay endpoint. Do not grant the CLI
setuid or broad `CAP_NET_ADMIN`. The current kernel WireGuard path needs the
private key when configuring the interface, so a future IPC contract must
explicitly address key handoff: preferred design is a one-shot anonymous file
descriptor transferred with `SCM_RIGHTS`, consumed and zeroized by the helper,
never JSON, argv, environment, logs, or disk. Harden the current predictable
temporary-key-file path before introducing privileged IPC; it is not a safe
helper boundary.

**Helper acceptance:** reject caller spoofing, cross-user interface operations,
invalid or out-of-range routes/configuration, stale-interface confusion,
symlink/TOCTOU attacks, duplicate route conflicts, and stale requests. Prove
crash/restart cleanup and truthful stop/revoke failure reporting before the
optional IP-tunnel mode is offered to users.

- Keep the current `/32` kernel tunnel only as an advanced optional path. Its
  setup must be explicitly user-triggered and clearly describe the route and
  required host authorization. Never connect on login, page load, or startup
  without explicit saved consent and visible status.
- Preserve existing idempotent enrollment, stable registration ID, protected
  device key, disconnect/reconnect, and server-side revoke behavior. Surface
  retryable provisioning and cleanup failures; do not create a second peer to
  make the UI appear successful.

**Optional IP gate:** a selected user can explicitly enable the `/32` tunnel on
a supported Linux host with visible OS authorization, inspect truthful
interface/handshake/health status, disconnect/reconnect, and revoke it. Failure
or unavailability of this optional mode must not block standard userspace access.

### 4. Stage and accept the real external path

- Deploy the private API and one relay zone using the private Connect staging
  runbook; confirm `/ready`, mTLS, firewall, database migrations, backups, and
  relay reconciliation first.
- From a genuinely external network and a non-admin account, complete
  invitation, login, inventory, userspace service authorization, direct path,
  forced relay fallback, service health, reconnect after network change, account
  disable, device revoke/expiry, and relay-restart recovery.
- Verify each channel reaches only its documented controller/node service; test
  that local Ozma operation continues when Connect or the network is
  unavailable.
- Separately document the optional Linux TUN/kernel WireGuard mode, supported
  distributions, host authorization, redacted diagnostics, and recovery steps.

**Gate:** the userspace flow passes on the supported non-admin alpha platforms.
Until then, label Connect remote access experimental and keep it out of the
general setup journey. The optional privileged IP mode has a separate gate.

### 5. Evaluate QUIC and HTTPS/2 transport resilience

The public Rust `main` branch now has a first QUIC transport for the optional
Linux Connect `/32` tunnel. It uses `ozma-mesh` QUIC DATAGRAM framing, ALPN
`ozma-mesh/1`, TLS 1.3 certificate pinning, and an in-process loopback packet
test. The Connect client selects WireGuard when available and advertised, or
QUIC when WireGuard is unavailable and QUIC config is advertised; explicit
selection does not silently downgrade. Both paths still require TUN, host
routes, root, and a controller health probe, so this does not satisfy the
no-admin alpha requirement. Private Connect does not yet advertise QUIC config
or manage the corresponding certificate lifecycle, and there is no external
QUIC flow acceptance. Keep this transport behind that separate routed-IP gate.

The public SDK now exposes Linux `connect-account quic-identity`,
`quic-identity-status`, and `revoke-quic-identity` commands. Registration uses
a fresh proof-of-possession challenge; status and revoke operate on the
owner-scoped identity lifecycle. These commands run without TUN creation or
host route changes and do not grant tunnel authorization. The private Connect service has the
matching identity challenge/registration lifecycle in migration
`0014_quic_identity_lifecycle`, but production remains at migration 0013.
Deploying that migration would allow identity enrollment only; no Connect
tunnel grant, scoped endpoint authorization, or QUIC gateway is available.
Keep QUIC config unadvertised until those controls and external relay
acceptance are complete.

The public mesh implementation now has a direct-first `MeshQuicDirector` and
a Quinn UDP socket over TURN with ChannelData and Send/Data fallback, bounded
queueing, allocation refresh/expiry, and advertised relay endpoints only after
successful allocation. The loopback TURN test server proves direct failure to
relay fallback; it is not acceptance against an operated TURN service. Relay
credentials are currently injected through a mesh config/environment for
development; private Connect still must issue scoped credentials, advertise
the capability/config, bind the exact `/32` authorization, and revoke live
sessions.

- Evaluate raw QUIC DATAGRAM over UDP/443 for unreliable IP packets and
  reliable QUIC streams for control/configuration. Define application packet
  framing and account/device identity explicitly; RFC 9221 supplies datagrams,
  not an IP tunnel protocol. Measure loss, congestion, NAT rebinding, resource
  use, unauthenticated-handshake exposure, and MTU behavior. QUIC DATAGRAM frames
  cannot be fragmented; do not use 0-RTT for auth or tunnel payloads until a
  replay-safe design is reviewed.
- Keep FastAPI in the control plane and implement QUIC/MASQUE data plane as a
  separate Rust gateway on the relay host. Connect owns account/device
  authorization and revocation, then supplies the gateway an authenticated,
  short-lived authorized roster. Do not forward packets in FastAPI handlers or
  model QUIC sessions as WireGuard peers. Start with one Linux client, one zone,
  and the existing controller `/32` scope. Bind each QUIC ticket to account,
  device, controller, client public key, allowed routes, and expiry; TLS
  transport authentication alone does not prove Connect ownership. Disable
  0-RTT, bound handshake resources, and fail closed when the authorization
  roster is stale.
- For UDP-blocked paths, evaluate MASQUE `CONNECT-IP` over HTTP/2 on
  HTTPS/TCP 443. Use `CONNECT-UDP` only when proxying a restricted UDP service
  is enough. Ordinary HTTP/2 `CONNECT` carries TCP and is not an IP tunnel.
  Verify the TLS edge and intermediaries preserve HTTP/2 Extended CONNECT and
  capsule handling without downgrading or rewriting requests. Restrict proxy
  targets to the authorized controller route and bind the connection to the
  same account/device authorization and revoke behavior.
- Complete a versioned Connect capability/config response, endpoint and
  certificate lifecycle, and explicit server-side selection before enabling
  the existing client QUIC option for any users. Then exercise UDP/443 reachability,
  authorization freshness, revocation, reconnect, MTU/PMTUD, and failure
  isolation against the Melbourne relay and representative external networks.
- The SDK's fuller QUIC/TURN roadmap also includes host/server-reflexive/relay
  candidates, TURN allocation for native sessions, selected-path telemetry,
  and reuse of TURN for service sessions. The new mesh path is TURN-relayed
  raw QUIC DATAGRAM, not MASQUE CONNECT-IP over HTTP/3 and not Connect-issued
  credentials; these remain distinct follow-up gates.
- Use a versioned capability/transport response and explicit selection logic.
  Fail closed on downgrade, revoked identity, or unsupported policy; never
  expose arbitrary forwarding or LAN routes. Measure latency, throughput,
  CPU/memory, loss, reconnect, MTU, and proxy compatibility. Account for
  head-of-line blocking and nested loss recovery over HTTP/2/TCP.

**Gate:** keep this routed-IP milestone separate from the no-admin alpha
service channel. Enable QUIC for selected users only after Connect-side
advertisement and credentials are implemented and external acceptance proves
identity, account/device authorization, restricted routing, bounded revocation,
reconnect, MTU handling, failure isolation, and acceptable measured performance.
Keep HTTPS/2 MASQUE behind evidence that UDP/443 and TURN cannot serve the
required networks. References: [Octelium's comparison](https://octelium.com/blog/quic-vs-wireguard-tunneling-vpn-ztna-security), [RFC 9001 (TLS for QUIC)](https://www.rfc-editor.org/rfc/rfc9001.html), [RFC 9221 (QUIC DATAGRAM)](https://www.rfc-editor.org/rfc/rfc9221.html), [RFC 9484 (CONNECT-IP)](https://www.rfc-editor.org/rfc/rfc9484.html), [RFC 9298 (CONNECT-UDP)](https://www.rfc-editor.org/rfc/rfc9298.html), and [RFC 9113 (HTTP/2)](https://www.rfc-editor.org/rfc/rfc9113.html).

## Explicitly not part of this integration

- A browser-only WireGuard implementation or a browser button that launches
  privileged commands.
- Automatic tunnel creation, broad default routes, arbitrary peer routes, or
  an implicit fallback that exposes the controller publicly.
- Windows/macOS support through the current Linux-only tunnel module.
- Connect-hosted widget distribution; the free widget repository remains
  independent of Connect account and availability.
