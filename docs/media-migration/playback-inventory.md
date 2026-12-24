# Media playback route inventory (prerequisite note)

This records the new viewer-bound playback routes added to the Python controller
in `controller/api.py`. The default registry is in `controller/media_playback.py`;
`controller/media_playback_sqlite.py` implements optional same-host coordination.
These routes are **not yet in checked-in A3 ownership**:
`docs/controller-migration/ownership-map.json`, `capability-map.json`, the
callbacks graph, `capabilities/media/inventory.json`, and the generated media
manifest/contract were not regenerated for them. Until the A3 owner records
their paths, handlers and ownership in the generated inventory, they cannot
appear in the generated capability manifest; do not hand-edit generated
outputs to claim them.

| Route | Handler | Required scope | Auth / binding | Notes |
|---|---|---|---|---|
| `GET /api/v1/media/continue-watching` | `list_media_continue_watching` | `read` | Authenticated named viewer bound to the media catalog principal; `auth: required` | Lists viewer-scoped continue-watching items (`limit=20`); `Cache-Control: no-store`. |
| `GET /api/v1/media/playback` | `read_media_playback_session` | `read` | Authenticated named viewer bound to the media catalog principal; `auth: required` | Requires exactly one `session_id` query value; returns observed state only, never the lease token; `Cache-Control: no-store`. |
| `POST /api/v1/media/playback/open` | `open_media_playback_session` | `write` | Authenticated named viewer bound to the media catalog principal; `auth: required` | Opens one exclusive, short-lived playback-owner lease for the authorized offer; returns `session_id`, `generation`, `lease_token`; `Cache-Control: no-store`. |
| `POST /api/v1/media/playback/event` | `record_media_playback_event` | `write` | Authenticated named viewer bound to the media catalog principal; `auth: required` | Records one strictly sequenced owner-observed event for the bound session/offer/grant; `Cache-Control: no-store`. |

Scope and binding details:

- Each handler calls `_media_playback_context(request, scope)`. That helper calls
  `_require_scope(request, scope)` (so `read` for the two GET routes and
  `write` for the two POST routes) and then requires `catalog_user_is_bound`
  for the authenticated request context and the configured media principal.
  A missing or mismatched viewer binding is refused with `403`; missing runtime
  configuration is `503`.
- `_media_playback_context` also rejects a missing, empty or non-string
  configured principal scope/user ID as `503`. No route accepts a principal or
  owner identity from the request body as authority.
- `POST /api/v1/media/playback/open` and `POST /api/v1/media/playback/event`
  authorize against the media index's currently active offer/grant and bind
  sessions to `principal_scope` and `principal_user_id`. The default registry
  loses leases on process exit. When configured, the shared registry preserves
  them across worker restarts within the same boot. Neither grants byte access.
- The generated `_require_node_use` guard fix preserves these ordinary route
  scopes: `_require_node_use` is an additional conditional node-owner check, not
  a replacement for middleware/handler scope authorization.

## Asynchronous HLS preparation

`POST /api/v1/media/offers/{offer_id}/hls` retains its write scope. With
`Prefer: respond-async`, a 202 response gives a job ID and a relative
`status_url`. Poll `GET /api/v1/media/hls-jobs/{job_id}` with read scope
under the same authenticated viewer. Pending returns 202; success returns
the session payload with 200. A job handle cannot authorize media access.
The controller rechecks the exact offer and grant. A missing job after
restart or a closed result requires fresh user-visible preparation.

The queue runs in one process, even when the writer registry uses SQLite.
Route polls to the originating worker. Jobs are not part of the catalog
backup. The synchronous default and Jellyfin PlaybackInfo remain separate
compatibility paths; measure their request budgets independently.

## Optional Kodi receiver

Setting `OZMA_MEDIA_KODI_DEVICE_ID` selects the server-managed receiver routes
in `controller/media_receiver_api.py`. Inventory these separately from the
default service. `GET /api/v1/media/receiver` requires read access. The two
POST routes `/api/v1/media/receiver/play` and `/api/v1/media/receiver/control`
require write access. The controller retains the receiver's lease secret.
The `receiver:` owner prefix is reserved even when this option is disabled.

In managed mode, the legacy `/api/v1/media/play`, `/api/v1/media/control`
and `/api/v1/media/offers/{offer_id}/play` handlers refuse legacy commands
with HTTP 409 after checking the router binding. Other integrations capable
of controlling Kodi directly must be kept separate during qualification.

Related new source files and tests: `controller/media_playback.py`,
`tests/unit/controller/test_continue_watching.py`, and
`tests/unit/controller/test_playback_owner_api.py`.

No generated outputs, sign-offs, or capability contract artifacts are changed
by this inventory note.
