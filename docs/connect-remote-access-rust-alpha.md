# Connect remote access in the Rust client

See the staged [Ozma-facing remote-access integration plan](connect-remote-access-integration-plan.md)
for the native app/helper boundary, session persistence, user flow, platform
scope, and external acceptance gates.

## Current slice: typed API, Linux key storage, and tunnel lifecycle

`ozma-client` now exposes `ConnectClient`, a native HTTP API client for the
invite-only Connect account session and client-device lifecycle, a Linux-only
Secret Service implementation of `ConnectDeviceKeyStore`, and
`LinuxConnectTunnel` to enroll, configure, monitor, disconnect, and revoke a
client device. It covers:

- `POST /api/v1/auth/login`, `GET /api/v1/auth/session`,
  `POST /api/v1/auth/refresh`, `POST /api/v1/auth/logout`, and
  `POST /api/v1/auth/invitations/redeem`.
- `POST /api/v1/devices` for enrollment, `DELETE
  /api/v1/devices/{device_id}` for revocation, and `GET
  /api/v1/devices/{device_id}/config` for configuration reads.

`ConnectSession` owns distinct access and refresh token types. Tokens are not
serializable, `Debug` redacts them, the Connect HTTP client does not install a
default bearer token, and authenticated methods explicitly accept a
`ConnectSession`. They are not shared with `ControllerClient` credentials.
Refresh rotates the in-memory token pair after success; callers must serialize
refresh attempts because the server consumes each refresh token once. Logout
consumes the session value. There is no secure persistent Connect token storage yet.

The API client accepts a caller-provided WireGuard public key. `LinuxConnectTunnel`
persists the private key and stable UUID v4 registration ID before enrollment,
reuses them while provisioning is pending, and binds the ready device in
Secret Service. It accepts only the configured controller `10.200.0.254/32`
route, a client address in `10.200.0.2`–`10.200.0.253`, a canonical relay key,
and a resolved relay endpoint. It reports connected only after a recent kernel
WireGuard handshake and HTTP 200 from the supplied controller `/health` URL.
Disconnect preserves its kernel handle on stop failure. Revoke revokes the
server peer even if local stop fails, while retaining the local key so teardown
can be retried.

`cargo check -p ozma-client` passes with the installed stable Rust toolchain
and the PipeWire clang include path configured. Formatting and whitespace checks
also pass. No test suite or real remote network flow has been run. The Linux
slice requires root, `ip`, `wg`, WireGuard kernel support, and an unlocked
Secret Service; it is not yet alpha-ready.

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

1. Run a selected-user flow against a deployed Connect service from an external
   network: invitation, login, device enrollment, tunnel health, disconnect,
   reconnect, and server revocation.
2. Exercise failure recovery on a Linux host, including pending provisioning,
   API timeouts, local setup failure, stop failure, and Secret Service restart.
3. Decide and document token persistence/refresh for the desktop app. Refresh
   calls must be serialized because the server consumes each refresh token once.
4. Confirm firewall and controller service exposure match the alpha's explicit
   reachable-service set. The tunnel health probe alone does not prove the
   intended control surface is protected or usable.
5. Calibrate support and operational requirements for selected alpha machines;
   this implementation requires Linux root privileges, `ip`, `wg`, WireGuard
   kernel support, and an unlocked D-Bus Secret Service.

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
