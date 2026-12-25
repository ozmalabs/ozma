# DAG I: signed four-store worker route inventory

With six Jellyfin asset GETs added after `525374d2c`, the `media` process
fixture registers **130 of 130 manifest HTTP operations** and all seven
additional Python operations. Both signed variants register all 87 Jellyfin
operations. Registration is complete for `media`; the [HLS credential
differences](progress-dispatch.md#jellyfin-images-and-hls-525374d2c) still
block a claim of full behavioral parity.

From the repository root, using only Python 3.9+ and Git:

```sh
python3 scripts/media_route_coverage.py --baseline
python3 scripts/media_route_coverage.py
python3 -B -m unittest discover -s tests/unit -p test_media_route_coverage.py
```

The first command reads all four inputs from `e4711a484` (requires local
history). That baseline retains 21 manifest operations for `media` and 20
for `probe`, with Jellyfin images, Videos HLS, client, session listing,
library, discovery and connection routes, control, play,
granted offer play, acquisitions, catalog artwork, Seerr discovery, health,
router search, placement and optimization policies, placement jobs,
workflow jobs, watchlist, movie watches, both item PUTs, the four imported
catalog reads, track discovery, search,
item lookup and offer selection absent from both. The second command uses
the working tree. Tests check both inventories when local history permits.
JSON rows are sorted
by method and exact, case-sensitive path template. `python` records decorator
presence; `manifest`, `media` and `probe` hold route IDs or `null`. Filter on
`python == true` and `media == null` to check for omissions (currently none).

## What the counts include

The [actual manifest](../../capabilities/media/manifest.json) has 128 route
IDs. Content GET/HEAD and watchlist POST/DELETE each share an ID. The 43 native
and 87 compatibility operations all occur in the Python decorators. Aliases,
including `/emby`, count separately. No implicit HEAD or OPTIONS are added.

| Signed process variant | Registered IDs | Operations | From manifest | Manifest operations absent | Extra Python operations | Fixture only |
|---|---:|---:|---:|---:|---:|---:|
| `media` | 136 | 138 | 130 | 0 | 7 | 1 |
| `probe` | 135 | 137 | 129 | 1 | 7 | 1 |

Both clone catalog browse, search, item, collections, collection members,
library access and identity candidates GET, item identity and metadata PUTs,
watchlist GET/POST/DELETE, offer selection GET,
progress GET/POST, offer tracks GET, HLS creation, asset GET and session
DELETE, and content GET/HEAD. Both also clone workflow list and detail GETs
and submit, cancel, reconsider, resume and dispatch POSTs. Both clone GET and
PUT for each of placement and optimization policies, placement job list GET
and placement job cancel POST. Both now register every native manifest GET,
including acquisitions, catalog artwork, Seerr discovery, admin health and
router search. Both clone `control`, `play` and `offers/{offer_id}/play`
POSTs under `/api/v1/media/`. Only `media` clones content-ticket POST.
That gives `media` all 43 native operations and `probe` 42. Both
clone 87 of 87 compatibility operations: stream GET and PlaybackInfo, Logout,
Playing, Progress and Stopped POSTs on both aliases, plus 21 connection,
24 library, 24 client and session operations and six asset GETs. Each asset
template is registered at the root and under `/emby`:

* `/Items/{item_id}/Images/{image_type}`
* `/Items/{item_id}/Images/{image_type}/{image_index}`
* `/Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path:path}`

The client and session operations use both prefixes:

* GET `/DisplayPreferences/{preference_id}`, `/Playback/BitrateTest`, `/Sessions`,
  `/Shows/NextUp`, `/Studios` and `/SyncPlay/List`
* GET `/Items/{item_id}/Ancestors`, `/Items/{item_id}/Collections`,
  `/Items/{item_id}/Similar`, `/Items/{item_id}/ThemeMedia` and
  `/Users/{user_id}/Items/{item_id}/Intros`
* POST `/Sessions/Capabilities/Full`

Each library path below has both a root and an `/emby` GET registration:

* `/UserViews`, `/Users/{user_id}/Views`
* `/Items`, `/Users/{user_id}/Items`, `/Items/{item_id}`, `/Users/{user_id}/Items/{item_id}`
* `/Items/Latest`, `/Items/Filters`, `/Items/Filters2`, `/UserItems/Resume`
* `/UserItems/{item_id}/UserData`, `/Users/{user_id}/Items/{item_id}/UserData`

| Jellyfin connection paths | Method | Operations |
|---|---|---:|
| `/System/Info/Public`, `/Branding/Configuration`, `/QuickConnect/Enabled`, `/Users/Public` and their `/emby` aliases, plus `/users/public` | GET | 9 |
| `/System/Info`, `/System/Endpoint`, `/Users/Me`, `/Users/{user_id}` and their `/emby` aliases | GET | 8 |
| `/Users/AuthenticateByName`, `/Users/authenticatebyname` and their `/emby` aliases | POST | 4 |

The manifest has no `/emby/users/public` registration. The inventory retains
the distinct route IDs for paths differing only in case.

Seven more Python operations bring the Python total to 137. Under
`/api/v1/media/`, both workers add GET `continue-watching`, `playback`,
`hls-jobs/{job_id}` and `movie-watches`, plus POST `playback/open`,
`playback/event` and `movie-watches/{watch_id}/cancel`.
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

The [Jellyfin asset test](progress-dispatch.md#jellyfin-images-and-hls-525374d2c)
compares image bytes, rewritten playlists and MPEG-TS segments across
replacement. It separately asserts known differences for duplicate query
tickets and header-only HLS requests.

The [Jellyfin client and session test](progress-dispatch.md#jellyfin-client-and-session-routes-d58880a91)
compares Python responses and session maintenance, checks bounded bitrate
delivery and exercises worker loss during a capabilities POST.

The [Jellyfin library test](progress-dispatch.md#jellyfin-library-reads-5e01e129c)
compares controller responses and durable item mappings, including provider
progress, page boundaries, scoped access and revocation across replacement.

The [Jellyfin connection test](progress-dispatch.md#jellyfin-discovery-and-connections-c34dd29af)
compares both signed workers with Python using private synthetic accounts,
including durable login, logout and worker loss after token issuance.

The [receiver POST test](progress-dispatch.md#native-receiver-posts-2bd84ea08)
compares controller responses, fake device calls and state, including worker
loss after a command. Registration counts do not imply live device support.

The [native GET TCP test](progress-dispatch.md#native-provider-and-storage-reads-11a5063e6)
compares the five reads with Python across replacement. It uses a private
artwork store, scoped SQLite rows, a fake router and a fake Seerr transport.

The [placement TCP test](progress-dispatch.md#placement-and-optimization-policies-and-placement-jobs-db8c7a567)
compares the six operations against Python, including policy revisions,
capacity, job cancellation and reservation release across worker replacement.

The [workflow jobs TCP test](progress-dispatch.md#workflow-jobs-57027af9f)
compares responses, jobs, reservations, worker leases and fake queue submissions.
Resume coverage is limited to preconditions and denials. Dispatch stops at
queue admission. Registration does not imply successful execution.

The [watchlist and movie watch TCP test](progress-dispatch.md#watchlist-and-movie-watches-94d6ee0ba)
compares five operations with Python, including scoped rows, concurrent
changes, rollback and recovery from lost replies.

The [catalog edit TCP test](progress-dispatch.md#catalog-item-edits-4f8662fd1)
compares both PUTs with Python, including durable effects, rollback and
readback after losing a committed response.

The [imported catalog TCP test](progress-dispatch.md#imported-catalog-reads-32586802f)
compares the four new handlers with Python across worker replacement, including
the current collection-member field ordering, viewer isolation and stale policy.

The [catalog and selection TCP test](progress-dispatch.md#discovery-catalog-and-offer-selection-4d4157867)
checks Python responses, signed page continuation and playback of a selected
offer before and after worker replacement in both variants.

For `GET /api/v1/media/offers/{offer_id}/tracks`, the separate
[TCP qualification](progress-dispatch.md#offer-track-discovery-03c5c9c5f)
compares both signed variants with the Python endpoint and uses the returned
indices for playback across replacement. Admission alone does not start a
worker or exercise handlers. DAG I still needs per-operation comparisons of
authorization, responses, effects and recovery on disposable state.
