# Jellyfin progress: read-only provider sync

The Python controller at `82987150b` has no outbound progress writeback
operation. `controller/api.py` saves authenticated progress through
`MediaIndex.save_playback_progress` in the native index. The progress GET
returns native and provider positions separately. `controller/jellyfin_compat.py`
explicitly excludes provider writeback; its Playing handlers update local
sessions and return `X-Ozma-Progress-Mode: provider-read-only`. Exporting
migration progress and forwarding client traffic through a proxy are separate
operations.

## Offline qualification

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --test provider_sync
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib provider_ticks_across_unix_replacement
CARGO_BUILD_JOBS=2 cargo clippy --locked --offline --lib --tests -- -D warnings
```

`tests/provider_sync.rs` starts a disposable Axum peer on `127.0.0.1` with
an ephemeral port for each client. `scripts/provider_sync_fixture.py` runs
the real `JellyfinCatalogAdapter.sync` and `sync_incremental` against it with
a temporary `MediaIndex`. The Rust test client runs the same sequence against
a fresh peer and writes a second Python-created `MediaIndex`. After each of
the 17 calls Rust closes its connection. Python reopens the database and
compares both viewers with the reference run: sync result, cursor, timestamps,
scope and sync revisions, error state, catalog metadata, retained user data,
freshness, source revision, projected provider progress and native progress.
Rust independently reopens the rows and checks its shadow progress projection
against Python. The next request derives its overlap or full-scan decision
from the persisted sync state.

## Disposable SQLite boundary

The parent creates a private directory and starts the Python readback helper
there. The helper accepts no path, creates `sync.sqlite`, seeds Alice's native
position and adds a random run marker. Triggers reject native progress inserts,
updates and deletes. Rust opens the existing file without creation or symlink
following, checks the pinned device and inode, private directory, ownership,
file links and SQLite sidecars, and verifies the marker on open and inside
each write transaction. The parent removes the directory on drop.

The single writer stages each full or incremental page in `media_scan_items`
under a scoped `media_scan_generations` row. No transaction spans a network
wait. A complete count is required before an immediate transaction publishes
the observations, marks missing rows stale for full scans, updates the cursor
and revisions, and removes the generation with its staged rows. On provider
failure a separate outcome transaction discards staging, marks fresh rows
unknown and records the failure while preserving the prior watermark.

`staged_rows_and_failed_commit_never_replace_the_live_snapshot` rejects an
incomplete generation, then forces a deferred foreign-key failure at commit.
An independent connection sees the previous rows, freshness and cursor both
before publication and after rollback. The test explicitly discards the
unpublished generation and compares Python readback with the original state.
It also checks that a mismatched run marker prevents reopening.

## Four-store Unix worker (Linux, `235df3024`)

The dispatch fixture opts in by binding `private/provider.sock` before
activation. Only the private launcher supplies the ephemeral loopback port
and explicit full or incremental ticks. The test uses the same fixed clock,
bounded reader, ordered peer, staging and publication code as the standalone
suite. Each tick verifies `GET /Users/Me` for synthetic Alice before requesting
items. The launcher binds that account to `viewer:fixture-user-1`. The worker
peer and standalone Python comparison both supply `Tmdb`. The shared SQLite
reader accepts the single numeric identifier under any ASCII casing of that
namespace. It rejects conflicting keys and preserves the original key for browse.

The parent marks the disposable Python-seeded `index/native.sqlite` with the
scope and peer port and keeps WAL open. The worker checks the pinned index
and sidecars, all four storage grants and their epochs before opening the
index, checks the marker before network access, and repeats the checks after
identity verification and inside each write transaction before work and
commit. The test changes each store's epoch before a tick and changes the
index epoch again between staging and publication. The latter leaves the live
position, cursor and revision intact.

Drain uses the worker's existing cancellation and join mechanism. The test
waits for the peer to receive a second page request, unloads the worker while
the reply is withheld, and checks the stop notification, unchanged sync state
and one unpublished row. The replacement serves the prior 321 ms position
before receiving a tick. Its first explicit tick discards abandoned staging
for this fixture and uses the persisted watermark with five minutes of overlap.
The authenticated progress GET then returns 876 ms alongside the original
899 ms native position. A different principal gets 403. Identity mismatch
and a separate real timeout hide provider progress; only an explicit tick
starts recovery. The script rejects extra requests and outbound mutations.
There is no background polling interval or public sync route.

## Loopback transport

The peer accepts only the scripted bodyless `GET /Users/Me` and `GET /Items`
requests. It checks one viewer-specific MediaBrowser Authorization header,
the requested fields, page offsets, viewer and incremental date filter.
Synthetic tokens pass to Python on stdin. Neither client uses a configured
origin, proxy or live credential. Private path, source, URL and token markers
in responses must stay out of stored Python references, diagnostics and
projected results. A redirect targets an unexpected local path; following it
fails the request trace.

## Observed behavior

- Two viewers share an item ID and TMDB identity. Alice's native position
  stays at 899 ms as her provider position changes from 321 to 876 ms. Bob's
  played state is independent. UserData alone does not change the fallback
  source fingerprint. `DateLastSaved` takes precedence when present.
- Incremental polling overlaps the previous watermark by five minutes.
  An omitted item survives a delta. A completed full scan marks missing
  items stale. Stale and unknown rows yield no provider progress.
- HTTP 401 during identity lookup and 403 during item fetch produce `revoked`.
  A mismatched viewer, redirect with an invalid page, inconsistent total or
  timeout produces `unavailable`. Previously fresh rows in that scope become
  unknown. A failed second page leaves the original tick values intact and
  no staged scan rows in either database. The next explicit incremental call performs a
  full scan after failure.
- The timeout case withholds a valid second page for two seconds against a
  500 ms deadline. The ordered request trace rejects extra calls, retries,
  redirect follows and writes. The fixture drives individual adapter calls;
  it does not start `run_catalog_sync`, which has its own identity preflight
  and periodic polling loop.

Coverage is limited to synthetic ASCII movie metadata, fixed-length JSON,
one item per page, up to four items and a fixed observation clock. The Rust
model does not implement a persistent sync daemon, provider mutations or
general Jellyfin transport. No production route or dependency is added.
