# Playback ownership across clients and workers

## Authority

The media index authorizes the viewer and exact offer. A playback lease
coordinates one writer for `(principal_scope, principal_user_id, owner_id)`.
The player reports its own state. A controller response accepting a command
does not establish that the receiver played anything. A different owner ID
is a different player; the lease does not limit a viewer to one screen.

Use three different counters:

* A local generation isolates callbacks when a player, output or media source
  changes. A client must not reuse this value after reattaching a player.
* A controller generation fences the session that accepted a particular
  writer. Always check the opaque session ID too, including after restarts.
* The event sequence orders observations within one controller session.
  Heartbeats have sequence numbers but do not change the observed position.

## Deployment choices

The default registry belongs to one process. A restart loses the registry
and rejects all old sessions. This mode is appropriate for an isolated
single-worker installation. Do not place independent registries behind a
load balancer for one logical controller.

The optional shared registry targets cooperating processes on **one Linux
host** with a private database on local disk, a common boot identity and a
common monotonic clock. They must share the same trusted catalog, auth keys
and principal configuration. Use a separate database for coordination. A
worker restart is different from a host reboot: a surviving worker must
still recognize the live lease. Do not back up and restore active leases.
Never switch registry mode while a writer may still be active. Stop the
players and drain the old workers before changing configuration.

Initialization and runtime transactions take the same advisory lock on the
registry file. A transaction holds it until SQLite closes the connection and
finishes any final WAL checkpoint. This prevents startup validation from
reading generation metadata and session rows from different commits. All
participating processes must use the same locking protocol. A competing
writer gets a conflict (409); a store that cannot be locked within the
bounded wait remains unavailable. Do not delete the WAL or lock files to
resolve contention.

This design does not support placing the database on a network filesystem,
running independent registries on multiple hosts or electing a controller
during a network partition. A remote player may reach one controller over
authenticated HTTPS. Multiple controller hosts would require a common
authority that can fence stale effects at the receiver and storage boundary.

## Explicit handoff

1. Pause the source and wait for the player's observation. Save and read back
   progress for the exact viewer, work and edition. If saving fails, leave
   the source paused and report the failure.
2. Stop the source and release its lease. Check release before starting the
   destination. If the outcome is uncertain, do not retry a play command.
3. The viewer explicitly selects the destination. Resolve the edition again,
   recheck access and choose tracks it supports. Do not transfer a bearer
   token, lease token, delivery cookie or HLS session between clients.
4. Acquire a new binding and require observed position advancement. A stale
   source callback must not update the new lease. Progress APIs remain an
   independent viewer-authorized surface; cooperating clients must cease
   writes on loss. This sequence is not an atomic cross-device transaction.

## Optional managed receiver

To make a configured Kodi target available in the browser, set these values
in the service's private environment file. Use the existing principal binding
for the media router. The example names are placeholders.

```ini
OZMA_MEDIA_KODI_DEVICE_ID=lounge-player
OZMA_MEDIA_KODI_TARGET=lounge
OZMA_KODI_URL=https://kodi.example.invalid
OZMA_KODI_USER=media
OZMA_KODI_PASSWORD=replace-with-private-value
OZMA_MEDIA_RECEIVER_CONTENT_ORIGIN=https://media.example.invalid
```

Both endpoints must use HTTPS except in loopback tests. The receiver needs
to reach the media origin. Use a trusted TLS reverse proxy to the loopback
service and keep credentials out of URLs. Leave `OZMA_MEDIA_KODI_DEVICE_ID`
unset to retain the legacy HTTP controls. Enabling it reserves control for
the [managed endpoints](media-migration/playback-inventory.md#optional-kodi-receiver).

An active receiver handle belongs to the process that issued it. Even when
using a shared registry, route subsequent controls to that process. The
registry can reject a competing writer, but cannot reconstruct the remote
session's secret or transfer the active connection. If control is lost,
inspect the physical receiver before trying to play again. Lease expiry does
not prove that a remote device stopped playing buffered content.

If Kodi switches to another item, the original session cannot control it.
The controller can still hold the original lease until expiry. A new play
request during that window may return HTTP 409. Do not retry automatically:
verify the active item at the receiver and wait for the old lease to be
released or expire before explicitly starting another session.

## Content ticket signing authority

The five-minute `ozma_media_content` cookie ticket is bound to the viewer,
exact offer, grant ID, source revision and principal scope, and every
`GET`/`HEAD` content request rechecks that binding and the active grant.
Today it is signed with the controller's Ed25519 JWT key (`OZMA_JWT_KEY_FILE`,
or the mesh identity key only as an unprovisioned compatibility fallback) and
verified by the controller auth middleware. A dedicated media content-ticket
key is possible in the future: a separate media data-plane listener could hold
its own signing key, with the controller issuing under a key ID or trusting
the media verification key, while preserving the same claims, path-scoped
cookie and `|Cookie=` delivery shape. That requires explicit key provisioning
and rotation support in verification; until then a worker or media capability
must not be given the controller signing key.

Standard controller verification refuses a token carrying the media-only
`ozma-media-content` audience when no audience is explicitly expected, so the
same ticket works only as the scoped delivery cookie, not as a bearer,
WebSocket, GraphQL or controller-session credential. Rust core-auth and the
legacy driver also reject this audience, including in a list, during ordinary
login verification. A separate signing authority remains a deployment gate
for delegating delivery to a worker.

## Qualification boundaries

Exercise the same owner from competing processes separately from testing
browser-to-native continuation. The first test checks mutual exclusion;
the second checks playback continuity. A simulated device withdrawal tests
invalidation logic. Physical output, decoder and encoder removal still need
independent hardware observations. A Python restart rehearsal cannot qualify
Rust rollback, and wire-vector parity cannot approve a deployment contract.

### Local results, 2026-12-24

The [two-process contention test](media-migration/process-handoff.md)
opens the same owner from independent Python processes. One wins. After
that process is killed, the other must still wait for the lease to expire.
The replacement has a fresh generation and the old token cannot update
its progress. The test advances a shared clock and checks SQLite integrity
on reopen. It covers the player registry only.

The [sustained playback run](media-migration/sustained.md) used the SQLite
registry and headless mpv. Direct playback lasted 130 seconds with six
heartbeats. CPU-encoded HLS ran for 45 seconds with two heartbeats. All four
sessions closed, and fresh clients resumed from controller progress. Under
CPU contention, the original 30-second native deadline expired in four of
nine trials. With the same 120-second deadline as the browser, all four
follow-up starts succeeded, including a 60.6-second cold start. One earlier
failure lacked a captured error and remains unexplained.
The separate one-second NVENC check establishes basic encoder availability
only. Audio and video went to null outputs.

`python3 scripts/qualify_media_handoff.py` ran a disposable packaged service,
Chromium and headless mpv against one synthetic 45-second clip. The browser
closed at 12,869 ms. Native playback resumed there, advanced and closed at
13,750 ms. Continue Watching in the browser resumed at 13,750 ms and advanced
to 14,570 ms. The old browser credential was refused against the native session.
A lease without heartbeats expired after 60 seconds; another remained active
past its original deadline after three renewals. Revoking the grant prevented
new playback and progress writes. This was sequential, explicit continuation
on one host. It did not exercise a remote network or automatic failover.

`python3 scripts/qualify_media_rollback.py` separately exercised [local Python
recovery](media-migration/rollback-rehearsal.md). Its disposable service used
the default in-memory registry. The catalog backup excludes writer leases.

The [loaded rollback rehearsal](media-migration/loaded-rollback.md) uses
the shared SQLite registry and compatibility store. A competing server must
fail to acquire the service root while reads and writes continue. After the
owner exits, the successor must recover every acknowledged position, preserve
the compatibility viewer and accept a fresh write. A missing response alone
cannot tell the client whether a mutation committed. Read back the saved
position before deciding whether a new user action is needed. This drill
restarts the same Python build; a Rust writer still needs its own rehearsal.

`python3 scripts/qualify_media_receiver.py` drove the browser panel against
the production controller and a loopback Kodi JSON-RPC simulation. Switching
the simulated active item removed confirmation. An immediate takeover and a
stale pause were rejected without an extra receiver effect. After advancing
the injected registry clock beyond expiry, an explicit play obtained a new
session and the browser confirmed stop. The simulation does not verify device
output, a physical network or Kodi's handling of long-lived content tickets.
