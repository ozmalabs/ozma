# Compatibility store reopen qualification (MEDIA-STORAGE-LEASES)

This note records same-host, Python-only reopen qualification for the Jellyfin
compatibility SQLite store (`OZMA_JELLYFIN_COMPAT_DB`). It supports the
`MEDIA-STORAGE-LEASES` compatibility-store reopen item with executable evidence;
it does **not** claim production storage fencing or close that item.

## Reproduce

Run from the repository root with the controller test interpreter:

```sh
../ozma/.venv/bin/python -m pytest -q tests/unit/controller/test_media_compat_reopen.py
```

The focused suite uses only temporary paths. It makes no live provider or
network calls and uses no operator or production secrets. Its SQLite files,
users file, media file, and HLS package root all live under pytest's private
temporary directory.

## What the test qualifies

The test creates a real `JellyfinCompatibilityRuntime` SQLite database, a
`MediaIndex`, a private synthetic local media source, and a private temporary
HLS root. It exercises supported routes and runtime methods through a FastAPI
`TestClient`; it does not call internal write helpers to manufacture a passing
reopen.

- **Issuance.** Two named viewers authenticate through the compatibility
  login route and receive opaque MediaBrowser tokens. Direct-play
  `PlaybackInfo` issues a stream ticket and playback session; progress updates
  persist session state and position. HLS play selection issues an HLS package,
  playback session, stream ticket, and `compat_session_hls` binding. The test
  records only hashes and boolean outcomes, never token values.
- **Real close/reopen.** After discarding the original runtime, index, and
  application, fresh `JellyfinCompatibilityRuntime` and `MediaIndex` instances
  open the same existing database paths, and a fresh application serves
  requests.
- **Actual survival.** The test checks that the following survive reopen:
  - the compatibility `server_id` and private `0600` regular database file;
  - old MediaBrowser tokens for both users and token-to-user authorization;
  - the compatibility item identity mapping used by `/Items/{id}` routes;
  - direct-playback session state, device binding, and progressed position,
    including `/Sessions` visibility and range delivery with the old ticket;
  - the stream-ticket rows and active ticket-to-token relationship;
  - the `play_session_id` to `hls_session_id` binding and its ready HLS index
    session/package root, with the old playlist and segment still delivered
    after reopen.
- **User isolation.** A second viewer's token cannot read or write the first
  viewer's playback session, cannot create a ticket/session under another
  user's identity, gets no cross-viewer `/Sessions` listing, has no cross-scope
  HLS index lookup, and cannot use a bare MediaBrowser header as an HLS ticket.
  A ticket remains a scoped bearer capability by design; its raw value is never
  logged or serialized into the database.
- **Expiry and revocation.** Revoking a single stream ticket survives reopen
  without revoking its login token or session; revoking a login token survives
  reopen with its tickets rejected and its sessions stopped; expired tokens,
  expired tickets under a live token, and idle playback sessions remain invalid
  after reopen. Because the real implementation has bounded TTLs (minimum 60
  seconds for tokens and 300 seconds for default tickets), the test represents
  elapsed time deterministically by updating expiry/idle timestamps in the
  temporary SQLite database, as existing compatibility tests do; normal runtime
  expiry predicates are then exercised across reopen.
- **No secret leakage.** Raw tokens/tickets are stored only as SHA-256 hashes.
  The test scans the temporary SQLite file, WAL/SHM/journal sidecars, and
  decoded cell values for raw token and ticket strings; verifies the temporary
  users file does not contain the raw passwords; and captures application logs
  at `DEBUG` to verify no issued tokens or tickets appear. The test and this
  note contain no issued values.
- **Missing-package recovery.** After reopen, the on-disk HLS package directory
  is removed while the durable compatibility binding and index session remain.
  HLS asset requests then fail closed with `404`; the unrelated direct playback
  session and ticket still work. Stopping the stale HLS playback session through
  the supported compatibility route clears `compat_session_hls`, discards the
  index session, tolerates the already-missing package during cleanup, and
  permits a fresh HLS `PlaybackInfo` to publish and serve a new private package.
  Because the HLS session capacity is bounded, the stale session must be
  stopped or expired/discarded before a replacement HLS session is allocated.

## Proposed handoff and restart policy

These are proposed operational rules for the media contract owners. They are
documented here so the reopen evidence has an explicit boundary; they are not
implemented or enforced by this qualification.

### Resource and ownership rules

- Treat the compatibility SQLite database, the media catalog index, HLS package
  files, and playback owner leases as **separate resources**. There is no
  cross-database transaction that makes a compatibility mutation atomic with a
  catalog or package mutation.
- Require one exclusive compatibility-store owner at a time. The owner must be
  established before opening or writing the database, and ownership transfer
  must be stop-then-start with a monotonic epoch (storage lease/fencing) rather
  than two processes sharing the file.
- A proposed handoff sequence is: stop admitting new compatibility requests;
  drain/stop in-flight responses; revoke or retain sessions as policy requires;
  stop the old owner and release its storage lease; acquire the exclusive
  compatibility lease with a new epoch on the new owner; only then open the
  same private database and resume service. A new owner must refuse to open or
  write if it cannot prove the old owner is fenced.
- Never place raw MediaBrowser tokens, stream tickets, provider secrets, or
  lease tokens in logs, docs, fixtures, or the compatibility database. Opaque
  token/ticket values stay client-side; the store retains only hashes and
  non-secret binding identifiers. Provider credentials remain outside this
  compatibility SQLite store.

### Restart policy by case

| Case | Proposed policy |
|---|---|
| Same-owner process restart on the same host | Reopen the same private `0600` database after the prior runtime is stopped. Preserve server identity, hashed tokens/tickets, sessions/progress, item mappings, and HLS bindings while they remain unexpired and unrevoked. Revalidate the current offer/grant and package on each request. The qualification in this note covers this orderly discard-and-reopen case. |
| Planned handoff to another owner/worker | Stop-then-start with a new exclusive lease epoch and proof the old writer is fenced. Do not allow concurrent writers or assume the compatibility DB is safe to share through the current process-local playback registry. Handoff to a Rust/media worker remains unqualified until storage lease delivery and fencing are implemented and exercised. |
| Revocation/expiry after restart | Preserve revocation and expiry decisions across reopen: revoked logins reject old tokens and tickets and keep sessions stopped; revoked tickets stay rejected; expired tokens/tickets/idle sessions fail closed. Do not rehydrate revoked authority or treat a stored session as authorization without revalidation. |
| Missing or corrupt HLS package | Fail closed (`404`) for package assets; keep compatibility auth/session rows auditable and leave direct playback unaffected. Recovery path: stop the stale playback session through the supported route to clear the binding, or let expiry cleanup discard it, then request a fresh HLS preparation/package. Startup cleanup reclaims expired rows/packages; a missing package is not treated as valid media. |
| Unplanned crash or storage failure | Not qualified by this test; rely on SQLite's normal same-host recovery only after an exclusive owner is re-established, and treat uncertain package/lease state as needing cleanup before serving. Production crash/cutover acceptance still requires fenced storage, lease delivery, and exercised rollback evidence. |

## Explicit non-claims

- This is an orderly close/reopen of the same temporary SQLite path by Python
  instances on one host. It does not prove cross-process or cross-host fencing,
  storage lease delivery, epoch enforcement, or refusal of a stale writer.
- It does not qualify Rust media worker hand-off, live controller cutover,
  multi-replica sharing, network-filesystem locking, crash/power-loss
  injection, or production backup/restore.
- HLS packaging is a private synthetic fixture in the test; no real ffmpeg,
  NVENC GPU, provider call, or provider credential recovery is exercised.
- `MEDIA-STORAGE-LEASES` still needs the proposed fenced exclusive storage
  leases, epoch/stop-then-start hand-off, lease delivery to the worker, and an
  exercised single-owner hand-off before production use. This note changes no
  generated contract, sign-off, blocker, or capability manifest.
