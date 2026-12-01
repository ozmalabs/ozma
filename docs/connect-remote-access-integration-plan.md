# Ozma Connect remote-access integration plan

**Status:** the Linux `connect-account` CLI now supports hidden-prompt invite
redemption/login, owner-scoped inventory, and logout with an origin-bound
Secret Service session. Tunnel setup remains a library slice because no
approved privilege boundary connects a user-session keyring to host networking.
The Rust API/tunnel details and current constraints are in
[`connect-remote-access-rust-alpha.md`](connect-remote-access-rust-alpha.md).

## Boundary and platform scope

Keep account, device selection, and user-facing explanations in an Ozma-owned
application surface. Keep host networking in a native Linux component that
owns the WireGuard interface and key store. A browser page must never receive a
private key, invoke arbitrary commands, or silently request elevated access.
The existing `ozma-desktop` shell is Windows-only and cannot host the current
Linux tunnel. The current alpha implementation target is Linux desktop only;
other operating systems need separate native tunnel adapters and security
reviews.

If the browser setup UI needs to control the Linux component, define a narrow
loopback-only protocol with strict origin/CSRF checks, fixed operations, input
validation, and no generic command execution. Prefer an explicit native app
handoff where practical. Any privileged helper must expose only the required
WireGuard setup/teardown operations, use OS authorization (for example,
polkit), and keep account tokens and private keys outside the browser and
helper IPC payloads.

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

The account and inventory CLI is unprivileged. It does not invoke tunnel
enrollment or network setup. Do not run the whole process as root to bridge
this gap: that can switch to a different Secret Service identity. A dedicated
native privilege helper and explicit OS authorization must be designed first.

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
helper is used by the alpha UI.

- Show the Connect service origin and signed-in account. Let the user choose an
  owned controller from the inventory; display its name/identity and the
  supported remote surface before proceeding.
- Ask the user to name this client device and explicitly consent to creating a
  remote-access peer. Explain that Linux network setup needs host authorization
  and that the tunnel routes only the currently supported controller `/32`.
- Start the native tunnel only after the user presses Connect and grants the
  OS privilege prompt. Never connect on login, page load, or app startup without
  an explicit saved user preference and visible status.
- Show enrollment/provisioning, interface, handshake, and controller health
  status separately. A configured WireGuard interface alone is not “connected.”
- Support explicit disconnect, reconnect, and server-side revoke. On app restart,
  recover enrolled devices from Connect inventory, reconcile local protected
  keys, and explain when a device cannot be reconnected because its key is
  missing or its server state is revoked.
- Surface incomplete/retryable provisioning and cleanup failures. Preserve the
  registration ID and device key on ambiguous enrollment failures; do not
  create a second peer to make the UI appear successful.

**Gate:** a selected user can activate an invite, select an owned controller,
enroll one Linux client, inspect truthful status, disconnect/reconnect, and
revoke it without shell commands or hidden privilege escalation.

### 4. Stage and accept the real external path

- Deploy the private API and one relay zone using the private Connect staging
  runbook; confirm `/ready`, mTLS, firewall, database migrations, backups, and
  relay reconciliation first.
- From a genuinely external network, complete invitation, login, inventory,
  enrollment, handshake, controller health, disconnect/reconnect, account
  disable, device revoke, and relay-restart recovery.
- Verify the tunnel reaches only the documented controller surface; test that
  local Ozma operation continues when Connect or the network is unavailable.
- Record supported Linux distributions, kernel/WireGuard requirements, required
  host authorization, logs with secrets redacted, and recovery instructions.

**Gate:** all selected-user acceptance steps pass on supported Linux hardware.
Until then, label Connect remote access experimental and keep it out of the
general setup journey.

### 5. Evaluate QUIC and HTTPS/2 transport resilience

Keep WireGuard as the initial alpha default. After its external-network flow
passes, prototype alternatives for restrictive networks; do not make either
alternative a prerequisite for the first WireGuard alpha release.

- Evaluate raw QUIC DATAGRAM over UDP/443 for unreliable IP packets and
  reliable QUIC streams for control/configuration. Define application packet
  framing and account/device identity explicitly; RFC 9221 supplies datagrams,
  not an IP tunnel protocol. Measure loss, congestion, NAT rebinding, resource
  use, unauthenticated-handshake exposure, and MTU behavior. QUIC DATAGRAM frames
  cannot be fragmented; do not use 0-RTT for auth or tunnel payloads until a
  replay-safe design is reviewed.
- Keep FastAPI in the control plane and prototype QUIC/MASQUE data plane as a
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
- Use a versioned capability/transport response and explicit selection logic.
  Fail closed on downgrade, revoked identity, or unsupported policy; never
  expose arbitrary forwarding or LAN routes. Measure latency, throughput,
  CPU/memory, loss, reconnect, MTU, and proxy compatibility. Account for
  head-of-line blocking and nested loss recovery over HTTP/2/TCP.

**Gate:** retain WireGuard as default unless trials show a concrete need for a
second transport. Enable QUIC or HTTPS/2 only after external acceptance proves
service identity, account/device authorization, restricted routing, immediate
revocation, reconnect, MTU handling, failure isolation, and acceptable measured
performance. Prototype gates: define the control/data-plane contract; run a
loopback prototype without privileged routing; stage TUN, MTU, loss, and
reconnect behavior; reject wrong-owner, wrong-key, expired, and replayed tickets;
prove bounded revoke and restart recovery; then test QUIC on UDP/443 and
HTTP/2/TCP 443 through representative proxies. References: [Octelium's comparison](https://octelium.com/blog/quic-vs-wireguard-tunneling-vpn-ztna-security), [RFC 9001 (TLS for QUIC)](https://www.rfc-editor.org/rfc/rfc9001.html), [RFC 9221 (QUIC DATAGRAM)](https://www.rfc-editor.org/rfc/rfc9221.html), [RFC 9484 (CONNECT-IP)](https://www.rfc-editor.org/rfc/rfc9484.html), [RFC 9298 (CONNECT-UDP)](https://www.rfc-editor.org/rfc/rfc9298.html), and [RFC 9113 (HTTP/2)](https://www.rfc-editor.org/rfc/rfc9113.html).

## Explicitly not part of this integration

- A browser-only WireGuard implementation or a browser button that launches
  privileged commands.
- Automatic tunnel creation, broad default routes, arbitrary peer routes, or
  an implicit fallback that exposes the controller publicly.
- Windows/macOS support through the current Linux-only tunnel module.
- Connect-hosted widget distribution; the free widget repository remains
  independent of Connect account and availability.
