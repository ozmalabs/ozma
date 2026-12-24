# Playback lease writes: offline parity

Run from `ozma-media-parity` on Linux with the project Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --test playback_write
CARGO_BUILD_JOBS=2 cargo clippy --locked --offline --test playback_write -- -D warnings
```

`scripts/playback_write_fixture.py` creates six synthetic owners for one viewer
using `controller.media_playback_sqlite.SqlitePlaybackOwnerRegistry`. It takes a
SQLite backup before the first event and runs the reference trace on the original.
The helper accepts no database argument. The temporary backup path and synthetic
lease credentials travel over the child process pipe. Closing the pipe releases
the temporary directory; the test checks cleanup on success.

`tests/playback_write.rs` opens only the existing backup for writes. Each event
runs in a separate `BEGIN IMMEDIATE` transaction. The 36 steps cover playing,
pausing, seeking in both states, closing, and a write after close. They also check
missing sessions, viewer scope and user, another owner's token, stale generation,
duplicate and decreasing sequences, and expiry. The test compares the complete
observed response, invalidation boolean or error status and message. After every step it reopens the
database read-only and compares every session column and the metadata row.

The injected clock starts one ten-second lease at 100 and the others at 102.
Playing just before expiry leaves the deadline unchanged. At the deadline
the rejected event rolls back its expiry sweep; a successful event on the second
lease then persists the first lease's expiry. Direct SQLite snapshots avoid
triggering another sweep during verification.

The test checks the deadline before each heartbeat and after reopening. Wrong
scope, user or token leaves it unchanged. A heartbeat at 111.5 moves the deadline
from 112 to 121.5 while preserving `playing` and position 350. A duplicate at 113
fails, a pause at 114 succeeds, and heartbeats at 121.5 and 122 cannot revive
the lease. Separate owners reject heartbeats after `failed`, `ended` and explicit
invalidation. The trace supplies both generation and token to `invalidate_session`.
A mismatch returns false and still commits the expiry sweep, as verified at 112.

This Linux integration test assumes valid typed requests, a healthy registry and
one boot. Python retains session creation and generation allocation. The `lost`
event, optional invalidation credentials, reboot handling, filesystem and schema
defenses, concurrent writers and production routing remain outside this check.
