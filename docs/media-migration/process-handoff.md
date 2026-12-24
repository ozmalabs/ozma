# Same-host Python playback-owner process handoff

## Scope

`tests/unit/test_media_process_handoff.py` exercises the real shared SQLite
playback registry (`controller.media_playback_sqlite.SqlitePlaybackOwnerRegistry`)
with two independent Python processes contending for the same viewer and
playback owner. It covers owner `SIGKILL`, deterministic lease expiry and
reacquisition, refusal of the stale owner, playback-session progress
protection, SQLite integrity after reopen, and strict temporary cleanup.

The suite uses only private temporary paths, a shared test clock file, and
bounded subprocess waits. It makes no network, provider, media-byte, hardware,
or production-path calls. It changes no generated contract, sign-off, or
capability manifest.

## Reproduce

Run from the repository root with the controller test interpreter:

```sh
../ozma/.venv/bin/python -m pytest -q tests/unit/test_media_process_handoff.py
```

The focused suite passes locally (`2 passed`). Its temporary root is created
under pytest's private `tmp_path`, with mode `0700`; worker scripts, result
files, clock files, and the SQLite database are mode `0600`. The workspace
removes its root and reaps any child processes even when a test fails.

## What the tests qualify

- **Two-process contention.** Two separate Python processes synchronize on a
  private barrier and call `open_session` for the same viewer, scope, and
  owner through the same real SQLite database. Exactly one wins generation 1;
  the other is refused with `PlaybackConflictError`/HTTP `409`. The error
  response does not reflect the winner's lease token.
- **Owner kill and expiry.** The winning process is killed with `SIGKILL` and
  reaped. Its durable session remains active until the lease TTL expires: a
  fresh process can still read the persisted observed state, and an immediate
  `open_session` for the same viewer/owner still returns `409`. Advancing the
  shared test clock from `1000.0` to `1060.5` past the 60-second TTL allows a
  fresh process to reacquire with generation 2, a new session ID, and a new
  lease token.
- **Stale-owner refusal.** After replacement, the killed owner's expired
  session ID/generation/token are refused with HTTP `409` for reads and
  events. Errors and observed responses never contain the old or replacement
  lease token, and the raw tokens are not present in the SQLite main file or
  any sidecar.
- **Progress protection (registry-supported scope).** Within a live session,
  heartbeats renew expiry without moving `position_ms`; stale or duplicate
  event sequences and stale-owner events are refused without overwriting the
  saved position. A replacement session starts at `opening`/`0 ms` rather than
  inheriting the old session's progress. Its own recorded progress is
  protected from the old owner's token and survives reopen.
- **Integrity and reopen.** A fresh registry instance in the test process and
  another independent Python process reopen the same private SQLite path,
  observe the active generation-2 session and progress (`2400 ms`), and still
  refuse the old session. `PRAGMA integrity_check` returns `ok`; metadata
  reports schema version 1 and generation 2; the old row is expired/invalid
  and the replacement row is active. The database and any sidecars are
  private, regular, single-link files.
- **Strict cleanup on failure.** An injected test failure after spawning a
  child that holds an open playback session still terminates/kills and reaps
  the child and removes the entire private temporary root, leaving no
  `media-process-handoff-*` directory or live PID behind.

## Boundary of this qualification

This is **player/playback-owner fencing only**, using the Python SQLite
registry on one Linux host and one boot identity. It is not a production
storage lease and does not qualify Rust ownership rollback.

| Area | Covered here | Not covered / still needed |
|---|---|---|
| Playback owner fencing | Same-host cooperating Python processes serialize `open_session`/events through SQLite; generation increments monotonically; TTL expiry releases the owner slot; stale generation/token/sequence is refused. | The OS does not release the lease on process kill; the row stays live until TTL expiry or explicit invalidation. This registry does not lock a live SQLite connection for the process lifetime. |
| Progress protection | Session-row `position_ms` and state survive reopen; heartbeat and rejected/stale events cannot overwrite it; replacement progress cannot be mutated by the old owner. | No automatic progress transfer to the replacement session and no transactional protection of separate `MediaIndex` progress, continue-watching rows, provider state, or HLS packages. Cross-store atomicity is not provided. |
| Production storage lease | None. The test opens only the playback registry database. | `MEDIA-STORAGE-LEASES` remains open: there is no implemented epoch/stop-then-start exclusive storage lease over the controller catalog, compatibility SQLite database, media files, or HLS package directories; no guarantee that a killed or fenced worker cannot write those resources; no `CoreClient::leases()` handoff or lease delivery/fencing to a Rust worker; no network-filesystem or cross-host fencing. |
| Rust owner handoff and rollback | None; all participants are Python processes. | Rust media worker ownership handoff, Rust owner rollback, shadow-worker cutover, live controller cutover, and cross-owner storage-write refusal remain unqualified. The Python-only recovery rehearsal in [rollback-rehearsal.md](rollback-rehearsal.md) and the compatibility-store reopen note in [compat-reopen.md](compat-reopen.md) keep those limits. |

The SQLite registry can reject stale playback-session reads and events; it
cannot by itself prove that a prior process or a Rust owner has stopped
writing other durable resources. A production cutover still requires a
fenced exclusive storage lease with a monotonic epoch, proof the old storage
writer is fenced, and exercised stop-then-start handoff and rollback evidence.
