# Jellyfin progress: read-only provider sync

The Python controller at `844a05629` has no outbound progress writeback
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
CARGO_BUILD_JOBS=2 cargo clippy --locked --offline --lib --tests -- -D warnings
```

`tests/provider_sync.rs` starts a disposable Axum peer on `127.0.0.1` with
an ephemeral port for each client. `scripts/provider_sync_fixture.py` runs
the real `JellyfinCatalogAdapter.sync` and `sync_incremental` against it with
a temporary `MediaIndex`. The Rust test client runs the same sequence against
a fresh peer. It buffers each bounded scan in memory and uses the existing
shadow progress projection. The test compares both viewers after every call:
sync result, cursor, timestamps, revision, error state, retained user data,
freshness, source revision, projected provider progress and native progress.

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
  no staged Python scan rows. The next explicit incremental call performs a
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
