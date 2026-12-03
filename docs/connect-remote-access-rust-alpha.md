# Connect remote access in the Rust client

See the staged [Ozma-facing remote-access integration plan](connect-remote-access-integration-plan.md)
for the native app/helper boundary, session persistence, user flow, platform
scope, and external acceptance gates.

## Current slice: account CLI, typed API, Linux key storage, optional IP tunnel

**Alpha status:** the CLI/account and owner-scoped API work is usable without
administrative privileges. The new `ServiceChannelClient` and
`connect-account service` command provide the client-side userspace DataChannel
path; external use still depends on the private controller adapter. `LinuxConnectTunnel` is an experimental,
administrator-enabled IP-access option with kernel WireGuard or pinned-TLS
QUIC transport. Both variants use TUN and host route changes; QUIC removes the
kernel WireGuard dependency but still needs root and is not the standard alpha
remote-access path. Private Connect now has
bounded signaling and proof-checked mTLS admission deployed and synthetically
accepted in staging. The public Rust client has typed user-bearer signal
read/write methods and the Rust WebRTC offerer now performs the v2 authenticated
handshake and fixed RPC exchange after Connect admission. The controller-side
adapter, its mTLS admission/lease client, and externally tested end-to-end
non-admin flow remain alpha blockers. See the
[integration plan](connect-remote-access-integration-plan.md).

`ozma-client` now exposes `ConnectClient`, a native HTTP API client for the
invite-only Connect account session and client-device lifecycle, a Linux-only
Secret Service implementation of `ConnectDeviceKeyStore`, and
`LinuxConnectTunnel` to enroll, configure, monitor, disconnect, and revoke a
client device. The Linux CLI also has a separate non-privileged QUIC identity
registration command; it does not start a tunnel, create a TUN, or change host
routes. It covers:

- `POST /api/v1/auth/login`, `GET /api/v1/auth/session`,
  `POST /api/v1/auth/refresh`, `POST /api/v1/auth/logout`, and
  `POST /api/v1/auth/invitations/redeem`.
- `GET /api/v1/controllers` and `GET /api/v1/devices` for owner-scoped inventory.
- `POST /api/v1/devices` for enrollment, `DELETE
  /api/v1/devices/{device_id}` for revocation, and `GET
  /api/v1/devices/{device_id}/config` for configuration reads.
- `POST /api/v1/devices/{device_id}/quic-identity/challenge` and
  `POST /api/v1/devices/{device_id}/quic-identity` to register a persistent
  client certificate using a fresh proof-of-possession challenge.
- `POST /api/v1/service-sessions` for an authorization offer, plus bounded
  `POST`/`GET /api/v1/service-sessions/{id}/signals` client-role methods. These
  only broker SDP/ICE through private Connect; they do not establish or admit a
  DataChannel. No adapter mTLS credential is stored or used by this client.

`ConnectSession` owns distinct access and refresh token types. Tokens are not
serializable, `Debug` redacts them, the Connect HTTP client does not install a
default bearer token, and authenticated methods explicitly accept a
`ConnectSession`. They are not shared with `ControllerClient` credentials.
Refresh rotates the in-memory token pair after success; callers must serialize
refresh attempts because the server consumes each refresh token once. Logout
consumes the session value. On Linux, `SecretServiceConnectSessionStore`
persists sessions in the unlocked desktop Secret Service and binds each saved
session to the normalized Connect API URL. The account locator also remains in
the credential store, so tokens are never loaded for a different service URL.

The native CLI supports hidden-prompt invitation redemption/login, owner-scoped
controller and device listing, a single-request userspace service-channel
operation, and logout. Linux also supports explicit QUIC identity registration,
inspection, and revocation without opening the optional privileged tunnel:

```sh
ozma-client connect-account --connect-url https://connect.example redeem --email tester@example.com
ozma-client connect-account --connect-url https://connect.example login --email tester@example.com
ozma-client connect-account --connect-url https://connect.example controllers
ozma-client connect-account --connect-url https://connect.example devices
ozma-client connect-account --connect-url https://connect.example enroll --controller-id <uuid> --name laptop
ozma-client connect-account --connect-url https://connect.example quic-identity --device-id <uuid>
ozma-client connect-account --connect-url https://connect.example quic-identity-status --device-id <uuid>
ozma-client connect-account --connect-url https://connect.example revoke-quic-identity --device-id <uuid>
ozma-client connect-account --connect-url https://connect.example service --device-id <uuid> --controller-id <uuid>
ozma-client connect-account --connect-url https://connect.example logout
```

Passwords and invitation codes are read from hidden terminal prompts, never
command-line arguments. The CLI does not automatically refresh tokens. When a
saved session expires or is revoked, sign in again; cross-process refresh
serialization is needed before automatic rotation is safe.

`connect-account enroll` is an unprivileged registration-only action. It
creates or resumes the local WireGuard and Ed25519 service-proof identities in
Secret Service, registers their public keys with Connect, and reports the
server lifecycle state. It never creates a TUN, changes routes, invokes sudo,
or starts a tunnel. If enrollment is still pending or the request outcome is
ambiguous, rerun with the same controller ID and device name so the stable
registration ID and protected keys can be reused. `--new-registration` starts
a separate enrollment only when no registration is pending; it refuses to
replace a pending-registration locator. Resume the pending enrollment first.
A device enrolled without a supported proof-key store remains enrolled but
cannot request a service-session offer. The Linux, Windows, and macOS CLI use
Secret Service, Windows Credential Manager, and macOS Keychain respectively;
Windows/macOS native-target compile CI is defined, but native credential-store
acceptance remains pending before claiming those platforms alpha-supported.

`connect-account quic-identity` is also unprivileged. It creates or reuses the
same per-user QUIC client identity used by the optional Linux tunnel, obtains a
fresh owner-scoped challenge, signs it locally, and sends only the certificate
and proof to Connect. The private key stays in the per-user state directory
with restrictive file permissions. `quic-identity-status` reads the registered
fingerprint and generation; `revoke-quic-identity` revokes that certificate
identity without revoking the device. These commands do not issue a tunnel
grant, authorize a route, create a TUN, or change host routes. The private Connect endpoint is
implemented in migration `0014_quic_identity_lifecycle`; production must run
that migration before these commands will work against `api.ozma.sh`. Status
reports the owner-scoped registration generation and public fingerprint;
revocation invalidates the registered QUIC identity without revoking the
device. Both remain separate from tunnel grants and route authorization.

The API client accepts a caller-provided WireGuard public key. The non-tunnel
`connect-account enroll` command stores a distinct Ed25519 service-proof key
in the platform credential manager and sends only its standard-base64 raw
32-byte public key as optional `service_proof_public_key`. Linux uses Secret
Service, Windows uses Credential Manager, and macOS uses Keychain. The proof
key is never derived from or reused as a WireGuard key. Enrollment reuses the
stable registration ID and stored proof key across retries without creating a
tunnel or changing host routes. `LinuxConnectTunnel` shares the Linux
protected-key behavior. A custom store without proof-key support omits that
field; Connect will not offer it a service session.
The key signs the v2 service-channel transcript after the client validates the
offer identity and enrolled proof key. The transcript binds the original offer
nonce, session/device/controller/adapter IDs, challenge, both ephemeral keys,
and pinned adapter signing key. The private Connect signaling, v2
proof-checked consume, and lease
endpoints live in the private repository. `ConnectClient` exposes bounded
signal read/write methods, and the Rust WebRTC offerer uses them at runtime.
Connect pins the distinct adapter app-signing key in each v2 offer/grant and
verifies both peer signatures over a transcript containing the original offer
nonce and ephemeral keys. A disposable v2 staging grant passed invalid-proof
denial, nonce-bound consume, replay denial, and lease renewal through mTLS; all
responses were `no-store`, and synthetic state was cleaned up afterward. This
smoke proves HTTP admission only, not a connected DataChannel.

The first connected alpha uses application-layer ECDH because the browser API
and current webrtc-rs public API expose no DTLS exporter. Rust crypto implements
X25519, Connect-pinned adapter verification, client proof-key signatures,
transcript-bound HKDF, Finished MACs, and sequenced ChaCha20-Poly1305 frames.
The public client offerer and controller-service sidecar exchange the bounded
handshake and encrypted `ClientReady`/`Admitted` messages over the DataChannel;
the sidecar consumes only after both Finished checks, renews the lease, and
tears the channel down on renewal failure. Its fixed RPC backend authenticates
as the selected controller user. The sidecar builds locally in release mode,
but has not been installed on a real controller or accepted end to end from an
external client. A terminating-proxy test, fresh-key reconnect, revoke, and
outage acceptance remain open. Windows/macOS compile CI is defined, while
native credential-store acceptance remains pending before claiming those
platforms alpha-supported.
Explicit QUIC selection first registers the local QUIC identity, then requests
`POST /api/v1/devices/{device_id}/quic-tunnel/grant`; ordinary config reads and
WireGuard/automatic selection do not create grants. The client checks the
grant's account, device, controller, registered identity generation, exact
`10.200.0.254/32` route, audience, ALPN, relay pin, and maximum 15-minute
lifetime. The local tunnel is stopped when that grant expires. It accepts only the configured controller
`10.200.0.254/32` route and a client address in `10.200.0.2`–`10.200.0.253`.
WireGuard requires a canonical relay key; QUIC requires a resolved endpoint and
pinned certificate fingerprint. It reports connected only after a recent
WireGuard handshake or established QUIC mesh link and HTTP 200 from the supplied
controller `/health` URL. Disconnect preserves its tunnel handle on stop
failure. Revoke removes the server peer even if local stop fails, while
retaining the local key so teardown can be retried.

`connect-account service --device-id UUID --controller-id UUID` creates an
offer, gathers direct ICE candidates, authenticates the adapter from the pinned
Connect offer, waits for grant consumption, then issues one fixed read-only RPC.
It accepts repeated `--stun-url stun:HOST:PORT`; TURN is intentionally not
configured. The request operation is `controller-summary` by default, with
`nodes-list` and `node-status --node-id ID` also available. This command makes
no claim of success until the encrypted `Admitted` response arrives.

The client and local loopback protocol tests pass, including WebRTC dependency
resolution alongside the workspace crypto and WireGuard implementations. No
production controller adapter or real remote Connect DataChannel flow has yet
been run. The optional Linux IP tunnel requires root, `ip`, a TUN device, and
an unlocked Secret Service. The WireGuard mode additionally requires `wg` and
kernel WireGuard support; the QUIC mode uses TLS 1.3 and the advertised
certificate pin. Neither mode is the default alpha path. Running the whole
client as root can select a different keyring, so the optional IP mode needs a
dedicated native helper and explicit privilege/consent flow. That helper does
not address the required no-admin service-access path.
The optional Linux IP tunnel requires root, `ip`, a TUN device, and an unlocked
Secret Service. The WireGuard mode additionally requires `wg` and kernel
WireGuard support; the QUIC mode uses TLS 1.3 and the advertised certificate
pin. Neither mode is the default alpha path. The CLI currently does not start
or stop tunnels. Running the whole client as root can select a different
keyring, so the optional IP mode needs a dedicated native helper and explicit
privilege/consent flow. That helper does not address the required no-admin
service-access path.

## Exact Connect contract

The private Connect auth schema accepts email/password for login and returns
`user`, `access_token`, `refresh_token`, `token_type`, and `expires_in`.
Session lookup wraps the user in `{ "user": ... }`. Refresh accepts
`{ "refresh_token": "..." }` and rotates the pair. Logout returns HTTP 204.
Invitation redemption accepts `invitation_code`, `email`, and `password` and
returns the same token-pair response as login. The private service enforces
code length 1–1024, password length 12–1024, and email validation; the Rust
request sends those exact schema fields. It deliberately has no `Debug`
implementation so a password is not accidentally formatted into logs.

Device enrollment requires an owned active controller UUID plus a stable
UUID `registration_id`, `name`, base64 WireGuard `public_key`, `platform`, and
`client_version`. `new_connect_registration_id()` creates a UUID v4 string for
callers. Generate it before creating the device key, persist that exact string
with the pending key in the credential store, pass it to the enrollment
request, and reuse it on retries. The private service returns the existing
device for the same owner and registration ID, and rejects reuse with
conflicting enrollment data. Enrollment returns `{ "device": ..., "config":
... }`; the config may be pending or ready.
The owner-scoped config GET returns the current config, and DELETE returns
HTTP 204. The typed config deliberately preserves nullable endpoint/key/address
fields and the server's pending/ready/revoked state. The client does not
silently infer missing config values.

The contract source is the private repository's
`connect/auth/schemas.py`, `connect/auth/router.py`, and
`connect/remote_access/router.py`. The local base URL should be the Connect
service origin, for example `https://connect.example`; the client appends the
`/api/v1/...` routes.

## Remaining work before alpha remote-access acceptance

1. Implement and deploy the controller adapter: answer the SDP offer, perform
   the pinned v2 channel handshake, consume and renew the grant over mTLS,
   authorize fixed RPC calls as the controller user, and close on lease/revoke.
   Then accept the client offerer against the real private Connect staging API
   from an external non-admin network. Keep TURN disabled until paired-peer
   policy and abuse limits are proven.
2. Exercise failure recovery for that service path, including pending
   authorization, API timeouts, relay loss/restart, network changes, and
   Secret Service restart.
3. Add cross-process serialized refresh before enabling automatic token
   rotation. Keep browser pages out of private-key and host-network operations.
4. Confirm firewall and controller service exposure match the alpha's explicit
   reachable-service set. A successful transport handshake alone does not prove
   the intended service is authorized or usable.
5. Separately evaluate the optional Linux IP mode and helper on systems where
   transparent IP connectivity is a real requirement; its root, `ip`, `wg`,
   kernel WireGuard, and Secret Service prerequisites must remain optional.

The current `KernelWireguard` backend installs controller `/32` routes with
`ip route add`, which fails if a route already exists rather than replacing it.
It tracks a route only after the add succeeds, so teardown deletes only routes
created by this interface. The client accepts exactly one IPv4 `/32`
controller route and rejects other route sets rather than passing them through
unvalidated.

`ozma-client-core` remains platform-neutral. `ozma-mesh` has node-oriented
WireGuard facilities, but its mDNS-advertised `MeshManager` is not a substitute
for an unadvertised user client device. `LinuxConnectTunnel` integrates
`ConnectClient` with `KernelWireguard` for this Linux-only alpha slice; other
platforms still need their own tunnel adapter.
