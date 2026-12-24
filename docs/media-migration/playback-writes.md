# Playback lease writes: offline parity

Run from `ozma-media-parity` on Linux with the project Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --test playback_write
CARGO_BUILD_JOBS=2 cargo clippy --locked --offline --test playback_write -- -D warnings
```

`src/playback_writer.rs` exposes `Writer::acquire` and `Writer::record` for
synthetic SQLite connections. `Writer::new` takes the TTL and session capacity.
Each call accepts a clock value and uses `BEGIN IMMEDIATE`. The writer takes no
database path. It checks the fixture's application ID (`0x4f5a5057`) before the
expiry sweep. The test removes that marker and verifies both entry points refuse
the copy without changing either table. This marker guards against accidents;
it does not authenticate a database.

## Acquisition and fencing

Two temporary Python registries seed the Rust copies with existing leases. Across
15 lifecycle operations and three generation-limit operations, the harness compares
each result and both tables after reopening. The registries mint independent random
session IDs and tokens. The comparison substitutes Rust IDs and recomputes each
expected SHA-256 digest from the returned Rust token. Python then reopens both
Rust copies and reads the newest active leases.

The lifecycle includes a conflict with the seed, replacement after close, separate
users and scopes sharing an owner, full active capacity, inactive eviction, expiry,
and events using Rust-issued credentials. Twice, eight Rust threads synchronize
before opening the same owner on independent SQLite connections. One succeeds,
seven return 409, and the persisted counter advances once, matching one Python
open. The limit trace starts the synthetic counter at `2^63 - 2`, allocates the
last generation, and checks that a subsequent 503 rolls back expiry and fencing.

## Original event corpus

An additional race opens a separate SQLite copy in eight child processes.
After all connections report ready, the parent releases the contenders and
requires one generation-2 lease, seven 409 conflicts and two persisted rows
including the original owner. The child reports only its outcome.

`scripts/playback_write_fixture.py` creates seven synthetic owners for one viewer
using `controller.media_playback_sqlite.SqlitePlaybackOwnerRegistry`. It takes a
SQLite backup before the first event and runs the reference trace on the original.
The helper accepts no database argument. The temporary backup path and synthetic
lease credentials travel over the child process pipe. Closing the pipe releases
the temporary directory; the test checks cleanup on success.

`tests/playback_write.rs` opens only the existing backup for writes. Each event
runs in a separate `BEGIN IMMEDIATE` transaction. The 38 steps cover playing,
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
the lease. Separate owners reject heartbeats after `failed`, `ended`, `lost` and explicit
invalidation. The trace supplies both generation and token to `invalidate_session`.
A mismatch returns false and still commits the expiry sweep, as verified at 112.

This Linux integration test assumes valid typed requests, a healthy registry and
one boot. Its registry-only trace uses ASCII identifiers and an offer-ID-only
binding. The [Unix dispatch test](progress-dispatch.md) binds all eight fields
from the media index and verifies them through Python after each retirement.
Optional invalidation credentials, reboot handling, filesystem
and schema defenses and production routing remain
outside this check.
