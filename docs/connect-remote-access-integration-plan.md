# Ozma Connect remote-access integration plan

**Status:** planned; the current `LinuxConnectTunnel` is a library slice, not a
complete user flow. The Rust API/tunnel details and current constraints are in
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

- Add typed owner-scoped `GET /api/v1/controllers` and `GET /api/v1/devices`
  methods matching the private API schemas. Preserve server status and
  provisioning states; do not infer controller ownership client-side.
- Keep login, invitation redemption, session lookup/refresh/logout, enrollment,
  device config, and revocation on the existing `ConnectClient` boundary.
- Document contract versioning and handle unknown response fields/states
  without treating them as authorization to connect.

**Gate:** a native client can list only the signed-in user's controllers and
devices and can identify a device that is active, pending, revoked, or in an
error state.

### 2. Add protected account/session persistence

- Store Connect access/refresh credentials in the OS credential service; do not
  put them in settings files, logs, browser storage, CLI arguments, or the
  controller's local API token store.
- Serialize refresh for each account. Persist the rotated refresh credential
  atomically before another request can use the previous value. Clear the
  stored session on logout, server rejection, or account removal.
- Keep device WireGuard private keys and pending registration IDs in the
  existing protected device-key store, separate from account credentials.
- Make first-time invite activation and login explicit, with password entry in
  a native trusted surface and no logging of codes/passwords/tokens.

**Gate:** restart the app and recover the account/device inventory without
reusing a consumed refresh token or exposing credentials in application logs.

### 3. Build a user-triggered Linux onboarding and device flow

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

## Explicitly not part of this integration

- A browser-only WireGuard implementation or a browser button that launches
  privileged commands.
- Automatic tunnel creation, broad default routes, arbitrary peer routes, or
  an implicit fallback that exposes the controller publicly.
- Windows/macOS support through the current Linux-only tunnel module.
- Connect-hosted widget distribution; the free widget repository remains
  independent of Connect account and availability.
