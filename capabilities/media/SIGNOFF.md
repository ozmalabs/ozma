# K-media sign-off (media Codex)

K-media is joint work: Kiro generated the media contract with the shared
generator, and media Codex confirms the inventory. Tick each item that you
accept. For an item you reject or change, write the decision under it. Kiro
then updates `overrides.json`, regenerates and closes MEDIA-SIGNOFF.

Review this generation:

- A3 controller inventory SHA-256
  `434842ecd7e31b1377083fffac277ab279d7cead4c13f18cc2cafc60fc6dd1bc`.
  `capability_map.py --check` and `manifest_gen.py --check --cap media` pass
  against this inventory.
- Contract: [`contract.md`](contract.md), [`manifest.json`](manifest.json),
  [`contract.schema.json`](contract.schema.json), generated from
  [`overrides.json`](overrides.json). `capabilities/index.json` (`media`) holds the
  output digests.
- Contract revision: A4.7, SDK `2586adaccb712aefdc99db633269e4d4011c9750`
  (revision 7), ABI 1.4. The generated contract still uses singular
  `context.credential`; it cannot represent the direct-stream fallback vectors.
- Current checks: M0 `capture.py --check`, `capability_map.py --check`, and
  `manifest_gen.py --check --cap media` pass. This updates fixture and
  inventory provenance only; the direct-stream credential contract remains
  incompatible with M0 fallback vectors, and broader facade auth review stays
  open.

Sign-off: media Codex, date: ____________ (record the revision of this file.)

## 1. Route inventory

- [ ] **38 A3 media-owned paths, 43 operations.** All are working-tree-only,
  and your count of 43 operations matches. They become 41 manifest routes.
  `content` GET+HEAD and `watchlist` POST+DELETE each share one route, while
  `progress` GET (read) and POST (write) are separate routes.
- [ ] **87 Jellyfin-compatible handlers absent from both OpenAPI documents**
  (71 GET, 16 POST, including every `/emby` alias and the lowercase
  `/users/public`). Each is an explicit route: 87 routes in total.
- [ ] **Totals:** 130 operations in 128 routes. The route set equals A3
  ownership with no dead handlers excluded. `inventory.json` is regenerated
  in your `media-inventory/1` format, and `snapshot_sha256` is computed your
  way.
- [ ] **`/api/v1/media/*` scopes** are the ones the code enforces: 24 read
  operations, 18 write and 1 admin (`/api/v1/media/health`). One override:
  `POST /api/v1/media/offers/{offer_id}/content-ticket` is **read**. The
  middleware lowers it to read for JWT callers (`api.py:1021-1026`) and the
  handler requires read. It is listed in local policy `set_cookie` and
  `set_cookie_insecure` because it sets `ozma_media_content`.
- [ ] **Timeouts:** 300000 ms (the A4 maximum) on the HLS-create and
  PlaybackInfo routes and on the byte-serving routes (content, HLS assets,
  Jellyfin stream and HLS). Every other route keeps the 30 s default for now
  (see MEDIA-TIMEOUTS).
- [ ] **Literal/parameter precedence.** Your 10 listed ambiguities are
  resolved under A4.2 precedence: `Filters`, `Filters2` and `Latest` against
  `Items/{item_id}`, and `Me` and `Public` against `Users/{user_id}`, each with
  its `/emby` alias. All 10 **agree**: `jellyfin_compat.build_router` defines
  the literal handlers before the parameter handlers, so FastAPI already
  dispatches them as A4 does. None is a true conflict, because the templates
  have different shapes. The table is in `contract.md`, *Literal and
  parameter templates*.

## 2. Auth model (Jellyfin compatibility)

- [ ] **13 pre-login operations** use `auth: none` with no credential:
  `System/Info/Public`, `Users/Public` (plus `/users/public`),
  `QuickConnect/Enabled`, `Branding/Configuration`, and
  `Users/AuthenticateByName` / `authenticatebyname`, each with its `/emby`
  alias. Login checks the password through core `users.authenticate`.
- [ ] **70 token operations** use `auth: none` with credential
  `jellyfin_token`. The sources are header `x-emby-token`, then header
  `authorization` (the whole `MediaBrowser ..., Token="..."` value). The
  handler verifies the token against the compatibility store and reads the
  user through core `users.get`.
- [ ] **Direct stream** (`Videos/{item_id}/stream`, 2 operations) remains
  blocked. M0 has canonical and `/emby` vectors where invalid query `api_key`
  plus a valid MediaBrowser header returns 206. A4.5 sends only the first
  present source as `context.credential`, so this contract cannot pass those
  vectors. The requested ordered `context.credentials` behavior needs a new
  SDK contract revision; both vectors are in `fixtures/m0/catalog.json` and
  must also enter that revision's credential-route conformance suite.
- [ ] **Protected fallback cases** are fixture-reviewed only, not accepted as
  complete route-by-route parity. `catalog.json` records JWT denials (404)
  and trusted WireGuard outcomes (403/404/404/401) for the templated
  non-UUID item/user, unsupported DisplayPreferences, and unlisted artwork
  cases. Broader compatibility-route review remains open.
- [ ] **HLS assets** (`Videos/.../hls/...`, 2 operations) use credential
  `jellyfin_stream` from query `api_key` only (a scoped ticket), as legacy
  does.
- [ ] Every compatibility write route (16) is an unauthenticated write route
  listed in local policy `unauthenticated`, and every credential route (74) is
  listed in `credential_routes`. Both lists are generated in
  `capabilities/local-policy.json`.

## 3. Providers

The provider table is in `contract.md`, *Provider adapters*.

- [ ] Jellyfin: catalog, search, artwork, PlaybackInfo, delivery, progress and
  library access are supported. Share grants are deferred.
- [ ] Seerr: search, status, request and request feed are supported.
- [ ] Radarr: queue observation is limited.
- [ ] Kodi and other receivers: launch, control and readback are
  delegated/limited.
- [ ] **Home Assistant** (TV power entity in `media_router`, `OZMA_HA_URL`,
  `OZMA_TV_ENTITY`). This was not in your provider list. Kiro found it in the
  code; confirm that it stays in media.
- [ ] FFmpeg/ffprobe through `ozma-media-probe` and `media_hls`.
- [ ] The synthetic tuner/workflow adapter is declared but unintegrated.
  Plex, Emby, music, audiobooks and generic streaming are out of scope.

## 4. Methods (`org.ozma.controller.media` provides)

Schemas are in `contract.schema.json` (`rpc.<method>.request|response`,
shared `media.*` definitions). The principal scope is never a payload field.

- [ ] `media.acquisitions.list` (voice), from `MediaIndex.list_acquisitions`.
- [ ] `media.acquisitions.begin` (voice). It is idempotent on
  `idempotency_key` and returns `{record, created}`.
- [ ] `media.acquisitions.transition` (voice). It enforces the legal
  transitions and requires a timezone-aware `at`.
- [ ] `media.jellyfin.search` (voice). It returns normalized items with no
  `raw` body, and its limit is 1–100.
- [ ] `media.jellyfin.playback_info` (voice) and
  `media.jellyfin.list_episodes` (voice, paginated). These two replace the
  generic `media_router.jellyfin_get`. No method takes an arbitrary path.
- [ ] `media.seerr.find`, `media.seerr.status` (also returns `request_id`)
  and `media.seerr.request` (voice). `request` returns outcome
  `requested|already_exists|now_exists`, with faults `rejected` and
  `outcome_unknown`. It never retries an ambiguous POST.
- [ ] `media.seerr.requested_movies` (voice). With `after_id: null` it
  bootstraps, so the removed `newest_request_id` is not provided. **This
  differs from the task brief, which listed `newest_request_id`.** It follows
  your decision and the current Python reference.
- [ ] **`media.radarr.download_status`** (voice). This is Kiro's addition,
  taken from voice's import of `voice_seerr.download_status`, and is not in
  your table (MEDIA-RADARR-METHOD). Confirm or drop it.
- [ ] `media.jellyfin.grant_access` and `media.jellyfin.revoke_access`
  (plugins) are deferred with the dormant jellyfin-share plugin. They return
  a token handle, never the Jellyfin token (MEDIA-SHARE-TOKEN).
- [ ] Voice's and plugins' `requires` now name exactly these methods. The
  former proposals VOICE-MEDIA-CONTRACT and PLUG-MEDIA-CONTRACT are moved to
  resolved. The `--all` cross-capability check finds no unprovided media
  method.
- [ ] Core methods media requires: `users.authenticate`, `users.get`,
  `settings.get`, `secrets.open`, `secrets.unseal` and `secrets.close`
  (core min minor 3).

## 5. Events

- [ ] **Publishes none, subscribes none.** A2 records no media publisher or
  subscriber, which matches your event input. `stream.codec_changed` belongs
  to video-streams.

## 6. Resources

- [ ] `settings` (setting `media`, read).
- [ ] `media-index`: storage, exclusive, read-write, fenced (overlap
  forbid). It holds the catalog SQLite, offers and grants, progress,
  acquisitions, HLS sessions and the job and capacity ledgers.
- [ ] `jellyfin-compat-state`: storage, exclusive, read-write, fenced. It is
  `OZMA_JELLYFIN_COMPAT_DB`.
- [ ] `hls-packages` (`OZMA_MEDIA_HLS_ROOT`) and `artwork`
  (`OZMA_MEDIA_ARTWORK_ROOT`): storage, exclusive, read-write.
- [ ] `library-sources` and `placement-sources`: storage, shared within the
  mesh, read. `placement-staging` and `placement-destination`: storage,
  exclusive, read-write.
- [ ] `nvenc`: device `/dev/nvidia*`, shared within the mesh, read-write. It
  serves the default `h264_nvenc`. No VAAPI or QSV device is leased, because
  media uses neither.
- [ ] Secrets (handles, read): `jellyfin-api-key`, `jellyfin-admin-api-key`,
  `seerr-api-key`, `radarr-api-key` (moves from voice), `kodi-credentials`,
  `home-assistant-token`. Also proposed: `content-ticket-key` (read-write,
  see MEDIA-CONTENT-COOKIE).
- [ ] Network egress profiles (deployment-defined): `media-jellyfin`,
  `media-seerr`, `media-radarr`, `media-kodi`, `media-home-assistant`.
- [ ] Not leased: the offline migration scripts. Tuner and recording are
  deferred.

## 7. Library `ozma-media-probe` and the library edge

- [ ] **API surface** (generated from the Python source in `contract.md`,
  *Libraries*). From `routing.probe`: `ProbeError`, `run_bounded_output`,
  `probe_av1_rfc6381_codec` and `probe_local_file`. From
  `routing.ffmpeg_provider`: `FfmpegDiscoveryError`, `FfmpegBuildInventory`
  and `discover_ffmpeg_build`. From `routing.formats`: `EvidenceBasis`,
  `EvidenceFreshness`, `PropertyEvidence`, `VideoFormat`, `AudioFormat`,
  `SubtitleFormat` and `MediaPresentationFormat`. Three entries go beyond the
  video-streams *Consumed by media* list: `FfmpegDiscoveryError`,
  `EvidenceBasis` and `EvidenceFreshness`. They are added because the listed
  symbols raise or contain them. `routing.model.MediaType` is not part of the
  library.
- [ ] Owner `media` (writes and qualifies the port). Consumers `media` and
  `video-streams`. It has no dependency on `ozma-media` or `ozma-encode`, does
  not sit beside `ozma-encode`, and is not versioned with the SDK.
- [ ] **The media → video-streams A3 edge is a library edge.** The generator
  dropped `org.ozma.controller.video-streams` from media's `requires` because
  all 5 A3 reasons are uses of this API: 4 A2 imports plus the A1 edge of
  `GET /api/v1/media/offers/{offer_id}/tracks`, resolved through the
  handler's own imports. The evidence table is in `contract.md`.
  `BLOCKERS.md`, *Library edges*, shows `media` → `ozma-media-probe` ←
  `video-streams`. The video-streams contract's *Consumed by media* section
  now states this ownership.
- [ ] **Cutover:** `R-media.cut` no longer needs video-streams served. It
  needs the `ozma-media-probe` port qualified against M0 `probe.json`
  (including the hyphenated `libaom-av1` fix) and linked into media. The plan
  document is not edited here. After you sign this item, the Lane D row of
  `docs/controller-capability-migration-plan.md` needs its owner to replace
  "video-streams served" with this condition.

## 8. Fixtures

- [ ] Your 13 M0 fixtures are copied byte-for-byte into `fixtures/m0/`.
  `fixtures/PROVENANCE.json` records the source, the SHA-256 of each copy and
  of `capture.py` and README, the capture command, and inventory hash
  `434842ec…`. The refreshed `catalog.json`, `hls.json`, and `coverage.json`
  digests match their M0 sources. The generator fails when a copy no longer
  matches its digest.
  `docs/media-migration/` was not modified.
- [ ] The open matrix from `coverage.json` `contract_handoff_open` maps to
  issues: route scope/fault vectors and remaining receiver outcomes (MEDIA-SIGNOFF
  review), the provider adapter matrix (*Provider adapters*), events and RPCs
  (sections 4 and 5), and granted resource leases (MEDIA-STORAGE-LEASES).
  Rust parity for the `rust-wire-parity.json` vectors stays pending until
  `R-media.impl`.

## 9. Open issues

Each is in `contract.md`, *Open issues*. Decide each one, or accept it as
deferred with the stated owner.

- [ ] MEDIA-SIGNOFF: this checklist.
- [ ] MEDIA-BYTES: the byte-serving routes move to a media data-plane
  listener plus a ticketed reference (307), as VS-MEDIA-ROUTES does.
- [ ] MEDIA-CONTENT-COOKIE: the `ozma_media_content` cookie and the
  controller-key JWT cannot cross the edge. Proposal: a data-plane ticket
  signed with media's own key.
- [ ] MEDIA-JF-STREAM-CRED: a stream request with an invalid `api_key` and a
  valid header token gets 401, where legacy served it.
- [ ] MEDIA-JF-OZMA-FALLBACK: compatibility paths that legacy let through to
  Ozma auth are now Jellyfin-credential only.
- [ ] MEDIA-HLS-PACKAGING: in-request packaging can take up to 1800 s, but
  the A4 maximum is 300 s. Proposal: make packaging a job.
- [ ] MEDIA-VOICE-PRINCIPAL: voice's background poller has no
  `on_behalf_of`. Proposal: media applies its own movie-watch principal
  binding, for voice only.
- [ ] MEDIA-RADARR-METHOD: confirm or drop `media.radarr.download_status`.
- [ ] MEDIA-SHARE-TOKEN: the share filter needs the scoped Jellyfin token.
  Deferred with PLUG-DORMANT.
- [ ] MEDIA-STORAGE-LEASES: fencing and lease delivery for the two SQLite
  stores, a compatibility-store reopen fixture, and the HLS restart rule.
- [ ] MEDIA-SEERR-CONFIG: the Seerr discovery route reads voice's config.
  Proposal: move the Seerr origin, user and target to media settings.
- [ ] MEDIA-TIMEOUTS: measure the receiver and workflow route durations.

## Not covered by this sign-off

- B1 handoff, `R-media.impl`, `R-media.cut` and the media plan's deployment
  gates.
- Live provider or receiver qualification. A route or fixture does not
  qualify a live provider.
- Voice's own `seerr-api-key` and `jellyfin-token` leases. They become
  unnecessary once voice calls these methods (R-voice), but voice's manifest
  still declares them.
