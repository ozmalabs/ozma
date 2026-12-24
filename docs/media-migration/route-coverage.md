# DAG I: signed four-store worker route inventory

At `e4711a484`, the `media` process fixture registers **21 of 130 manifest
HTTP operations**. The other 109 are absent from this registration. Across
the wider Python surface, 111 operations have no registration here. These
form the queue for [integration review](remaining.md). Other Rust implementations
and tests can cover operations independently.

From the repository root, using only Python 3.9+ and Git:

```sh
python3 scripts/media_route_coverage.py --baseline
python3 scripts/media_route_coverage.py
python3 -B -m unittest discover -s tests/unit -p test_media_route_coverage.py
```

The first command reads all four inputs from `e4711a484` (requires local
history). The second and the tests use the working tree. JSON rows are sorted
by method and exact, case-sensitive path template. `python` records decorator
presence; `manifest`, `media` and `probe` hold route IDs or `null`. Filter on
`python == true` and `media == null` for the remaining Python operations.

## What the counts include

The [actual manifest](../../capabilities/media/manifest.json) has 128 route
IDs. Content GET/HEAD and watchlist POST/DELETE each share an ID. The 43 native
and 87 compatibility operations all occur in the Python decorators. Aliases,
including `/emby`, count separately. No implicit HEAD or OPTIONS are added.

| Signed process variant | Registered IDs | Operations | From manifest | Manifest operations absent | Extra Python operations | Fixture only |
|---|---:|---:|---:|---:|---:|---:|
| `media` | 26 | 27 | 21 | 109 | 5 | 1 |
| `probe` | 25 | 26 | 20 | 110 | 5 | 1 |

Both clone browse, progress GET/POST, HLS creation, asset GET and session
DELETE, and content GET/HEAD. Only `media` clones content-ticket POST. Both
clone 12 compatibility operations: stream GET and PlaybackInfo, Logout,
Playing, Progress and Stopped POSTs on both aliases. That leaves 34 native
and 75 compatibility manifest operations outside the `media` fixture.

Seven more Python operations bring the Python total to 137. Under
`/api/v1/media/`, both workers add GET `continue-watching`, `playback` and
`hls-jobs/{job_id}`, plus POST `playback/open` and `playback/event`. Neither
adds GET `movie-watches` or POST `movie-watches/{watch_id}/cancel`.
**DELETE `hls-jobs/{job_id}` is fixture-only** and earns no Python coverage.

## Evidence boundary

The [script](../../scripts/media_route_coverage.py) reads literal FastAPI
decorators from [native API](../../controller/api.py) and
[Jellyfin router](../../controller/jellyfin_compat.py) source. It models
[`signed_as(true, capability)`](../../ozma-media-parity/src/shadow/sqlite/progress_write_test/dispatch.rs)
with a reviewed expansion of cloned IDs and synthetic registrations. A SHA-256
check pins the route constants, alias helpers and builder. Even formatting in
those sections requires review: compare both branches, update the expansion,
digest and expected rows together, then rerun the tests. The baseline command
remains available while another change edits the worker.

The Rust regression signs both fixture manifests and admits them through the
Host with the Unix fixture's route policy. It checks each method, path and ID
against the working-tree inventory. Run it from the repository root:

```sh
cargo test --locked --manifest-path ozma-media-parity/Cargo.toml --lib inventory_matches_admitted_worker_routes
```

Admission does not start a worker or exercise handlers. DAG I still needs per-operation comparisons of
authorization, responses, effects and recovery on disposable state.
