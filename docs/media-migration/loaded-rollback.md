<!-- SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException -->
# Loaded rollback rehearsal (Python only)

From the repository root on Linux, use a Python environment with the packaged
service dependencies and FFmpeg (`ffmpeg` with libx264 and AAC, plus `ffprobe`):

```sh
PATH=../ozma/.venv/bin:$PATH scripts/qualify_media_loaded_rollback.py
PATH=../ozma/.venv/bin:$PATH scripts/qualify_media_loaded_rollback.py --response-loss
PATH=../ozma/.venv/bin:$PATH python -m pytest -q tests/unit/test_media_loaded_rollback.py
```

Exit zero and a JSON report with `ok: true` indicate a successful same-host
stop-then-start drill. **This does not qualify switching to or from a Rust
writer.** Both owners run the same Python build. Recovery reopens the current
databases; it does not restore a snapshot, downgrade a schema, test another
host, or exercise a live Jellyfin provider or external player.

The script takes no state or credential inputs. It uses a new private directory
under `/tmp`, a synthetic three-second clip, generated credentials and an
ephemeral IPv4 loopback listener. It enables shared SQLite playback and the
local Jellyfin compatibility facade. It strips ambient Ozma configuration and
disables HTTP proxy use. Foreground children are reaped and disposable state
is removed on success and on exceptions. An uncatchable kill of the harness
itself bypasses cleanup; the drill targets only its first service child.

1. Set up and scan with the packaged service. Log in through both APIs and open
   a persistent playback lease. Two workers concurrently browse the catalog
   and submit distinct, increasing progress positions, one write at a time.
2. Require successful reads and writes during a second foreground launch on
   the same root. Require the specific owner-lock refusal. A port conflict or
   generic startup failure fails the drill. Kill the incumbent with `SIGKILL`
   during load and reap it before launching its replacement.
3. Compare acknowledged positions in order with an audit table populated by
   disposable SQLite insert and update triggers inside the progress transaction.
   A final request may have committed before losing its response. Allow only
   that one extra attempted position and never resend it. The audit detects
   repeated upserts even if the final position is unchanged. This measures
   replay in this run; it supplies no general client retry guarantee.
4. Check SQLite integrity and foreign keys in all three stores, the single
   playback session and compatibility token, and the final progress row.
   Reopen, verify the prior compatibility login and playback generation over
   HTTP, read progress, verify unchanged history, make one fresh write and
   run packaged health. After shutdown require exactly that one additional
   mutation and repeat database checks.

## Deterministic response loss

`--response-loss` arms a one-shot HTTPX response hook after contention. The
hook reads and checks the real server's HTTP 200 and matching position, closes
the response, and raises a dedicated `ReadError` before the writer receives
the result. This simulates loss at the client boundary. The writer exits
without retrying; browse load continues until SIGKILL. Other transport errors
fail the drill until the marker immediately preceding the kill call, including
while waiting for the injected loss.

Require `responses_dropped: 1`, `lost_response_resolved_by_get: true`, and
`attempted == committed_before_reopen == acknowledged + 1`. The fresh
successor GET must return the last attempted position (`successor_get_position_ms`)
before any new write. The ordered audit must contain exactly one entry for
each attempt, including the hidden success. In default mode `responses_dropped`
counts only deliberate injections; SIGKILL can independently interrupt a reply.

Each worker has a 1,000-request ceiling and a 10 ms pause between requests.
HTTP timeouts are three seconds per operation, startup polls for up to 20
seconds per owner, and each contender has six seconds to exit. If a lock
refusal completes too quickly to observe both a read and a write during that
launch, the drill allows up to three contender launches in total. Every one
must fail on the lock; no progress request is retried. Counts depend
on scheduling. The kill may land between writes; this is a bounded crash test,
not evidence of a specific interruption point inside SQLite.
