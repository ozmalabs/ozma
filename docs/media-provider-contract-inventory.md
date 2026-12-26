# Media Provider Contract Inventory

**Contract revision:** 1 (inventory baseline, 2026-12-12)
**Status:** Reviewed repository baseline for K-media handoff; not a claim of
provider parity.

This inventory records the provider behavior that is evidenced in the current
repository. A configured endpoint or a passing fake-provider test is not proof
that a live provider deployment or client profile is qualified. Each operation
must retain its provider identity, authority, observed state source, and
evidence level.

The machine-readable version 1 declarations are in
`controller/media_contracts.py` (`repository_baseline_contracts`). They contain
repository evidence only; deployment and client qualification must be added
from their own reports rather than inferred from adapter code.

## Capability vocabulary

| Capability | Meaning |
|---|---|
| `search` | Find provider items from a query under a declared principal and scope. |
| `resolve_item` | Resolve a provider reference to a specific item or edition. |
| `read_catalog` | Read item metadata and library membership. |
| `read_availability` | Observe whether a provider can serve an item to a principal now. |
| `request` | Submit an acquisition request; acceptance is not import or playability. |
| `read_job` | Observe provider-side request, download, or import state. |
| `play` | Ask a provider or receiver to start a selected item. |
| `control` | Pause, seek, stop, or otherwise control a session. |
| `observe_session` | Read session or progress state, with its source and freshness. |
| `deep_link` | Return a provider-owned link without claiming stream access. |
| `launch` | Launch an app or link on a receiver; launch evidence is not playback evidence. |
| `record` | Capture or record a declared input under a scoped grant. |
| `transcode` | Materialize a declared format transform with output evidence. |

Capability state is one of `supported`, `limited`, `delegated`,
`unintegrated`, or `unsupported`. The state applies to an operation and profile,
not to a provider in general. Credentials are scoped independently from
capability declarations. Each observed result should carry provider, operation,
principal/scope, timestamp, freshness, and whether it is reported, observed,
measured, or inferred.

## Current repository evidence

| Provider or category | Repository implementation and evidence | Current operation states | Principal and state authority | Gaps before qualification |
|---|---|---|---|---|
| Jellyfin | `controller/media_router.py`, `controller/voice_jellyfin.py`, `controller/jellyfin_catalog.py`, `controller/media_index.py`; deployed playback described in [mesh coverage](archive/plans/home-assistant-mesh-coverage.md#jellyfin-playback-on-an-ozma-virtual-display) | `search` supported; `read_catalog` supported for bounded, viewer-scoped full and timestamp-filtered sync, including `UserData` progress projection; `read_availability` limited; `play` delegated through provider stream plus configured receiver; `observe_session` limited to Kodi/player readback | API key plus scoped Jellyfin user ID for catalog sync; Jellyfin owns catalog, entitlement, and provider playback progress | Full scans stage and publish atomically; deltas use `MinDateLastSaved` overlap and do not infer deletion. The local read API exposes provider progress separately from Ozma-owned progress and has no Jellyfin writeback. On 2026-12-14, a live test started from an empty viewer-scoped full scan, staged one hash-verified sample, and observed that new item in a subsequent incremental poll (`full_scan=false`, one row); the temporary index and media were removed, and exact stale item metadata was deleted without deleting files. Jellyfin omitted `DateLastSaved` from the item response. The 2026-12-14 one-second-overlap control trial returned both old and new samples; it is superseded by the later 60-second-margin production-overlap qualification. A direct future-bound query returned zero rows while an unfiltered query returned one, confirming the deployed Jellyfin 12.0.0 honors `MinDateLastSaved` for that case. The first 2026-12-15 overlap trial did not poll while waiting, so its cursor did not advance and its result is not valid selectivity evidence. A corrected 60-second-margin trial advanced the cursor with twelve incremental polls. The control-only request returned zero items with a cutoff 61.325 seconds after the unchanged control `DateCreated`; a new item was then returned alone by the next non-full delta (`received=1`), while the full-scan watermark was preserved. This qualifies one production five-minute overlap sequence on Jellyfin 12.0.0, not large catalogs or concurrent changes. A separate same-shape viewer-scoped `/Items` probe on a bare media file (no NFO) found `DateLastSaved=null`; `MinDateLastSaved` returned zero for both a cutoff before `DateCreated` and later cutoffs, while `MinDateCreated` was ignored. A repeat produced the same result. The production-adapter delta used NFO-backed items: after the unchanged control aged out, a newly indexed item was returned alone and its NFO Overview projected even though the returned item still had `DateLastSaved=null`. This narrows the behavior: the bare item is not returned, while the NFO-backed update is; Jellyfin's effective change time is not exposed in `DateLastSaved`. Do not infer a general `DateCreated` fallback or incremental discovery for every null-date item; retain periodic full scans for new-item and deletion reconciliation. On 2026-12-15, an NFO Overview update was projected through a non-full delta; the adapter now fingerprints stable metadata when `DateLastSaved` is missing, and a repeated live run confirmed `source_revision` changed. Playback progress is excluded from that fingerprint. Other metadata fields and server update patterns remain open. The mode-600 fixture also authenticated a dedicated viewer and completed a scoped full sync. Deployed JMP 1.12.0 played a freshly indexed Sintel trailer through its HTML video player, with seek/pause/resume/stop readback, first frame at about 648 ms, 75 frames in three seconds with zero reported drops, and virtual-output audio capture. A later repeat manually imported the public Blender Sintel feature through Radarr, then used viewer-scoped PlaybackInfo, authenticated ranged stream and start/stop events to play the 681,285,280-byte H.264/MKV through mpv 0.37.0 to virtual video/audio outputs; seek, pause/resume and zero-session cleanup passed. Radarr's record and file were removed; after Jellyfin's completed library scan retained stale metadata, the exact item was explicitly deleted without touching files, and viewer readback returned 404 and zero search results. This full-feature playback was not initiated by a fresh Seerr request and does not qualify JMP's native MPV plugin, independent A/V drift, LAN, or a physical receiver. |
| Seerr | `controller/voice_seerr.py`, `controller/voice_terminal.py`, `controller/media_acquisition.py`; deployed request flow described in [mesh coverage](archive/plans/home-assistant-mesh-coverage.md#request-a-missing-movie-through-seerr) | `search` supported for exact movie title/year; `request` supported after confirmation and duplicate check; `read_job` limited to request feed/status; availability watches expose the TMDB-derived `movie:tmdb:<id>` work identity. Authenticated discovery joins exact TMDB identity to fresh catalog records in the bound viewer scope and reports offer/grant evidence separately from Seerr availability. The durable media-index projection tracks submitting, accepted, Radarr-queued, Jellyfin-imported, receiver-observed-playable, unknown, and rejected states separately from local playback-watch state. | API key plus configured Seerr user ID; Seerr owns request and approval state | Movie-only; no season/Sonarr workflow. A mode-600 local qualification fixture (outside the checkout) authenticated the linked test account on 2026-12-14. A bounded Sintel request completed through Radarr download/import and Jellyfin offer discovery; cleanup removed the Radarr record and media, while Seerr retained an inactive status-4 history row after request cancellation. Live watch restart reconciled a lost Seerr reply without a duplicate and expired the viewing intent while acquisition remained accepted. A separate live lost-reply check recovered the provider request ID from status readback. The authenticated deployed Seerr discovery endpoint now has one positive live join: exact TMDB 45745 to a fresh viewer-scoped Jellyfin item, matching source revision, and a ready authorized offer; Seerr availability remains `not_checked`. Voice watches and acquisition projections remain separate SQLite stores linked by the durable watch occurrence. Broader request/feed consistency across provider restarts and live state changes remains unqualified. Local fixtures cover exact same-work discovery, stale/out-of-scope filtering, distinct same-title works, no request/playback side effect, durable acquisition state, delayed import, complete versus truncated Radarr queue reads, local watch cancellation/expiry without acquisition cancellation, and newest-cursor bootstrap followed by a filtered viewer request feed. The request-feed fixture advances the cursor over other-user, 4K, and inactive rows, while returning only eligible regular movie requests. An ambiguous POST receives one immediate status read; resumed unknown acquisitions receive rate-limited, read-only status reconciliation and are never resubmitted. |
| Radarr | `controller/voice_seerr.py:download_status` | `read_job` limited to bounded queue observation | API key; Radarr owns queue state | Optional evidence only. A missing queue row proves neither no download nor playable ETA. A live read-only check through Seerr's configured HTTPS Radarr instance returned `not_found` for the test TMDB work; the instance was marked inactive, and no provider state changed. On 2026-12-16, ten distinct rows from a 48-row page were sampled through the production adapter, prioritizing any downloading or failed-import rows; all ten returned `queued` with no ETA. The aggregate report excludes titles, TMDB IDs, API keys, and provider payloads. This widens the live sample but still does not qualify active-download ETA, import failure, page-bound/truncation, queue-change races, or broader live queue behavior. Protected evidence: [`live-radarr-download-status-2026-12-16-155802837990.json`](</home/matt/.config/ozma/media-qualification/evidence/live-radarr-download-status-2026-12-16-155802837990.json>) (SHA-256 `dd8334be56b4049755b6a1997aa1455b48b7bd497a6b9a90f1765320bef09138`, mode 0600). No request or download write operation. |
| Home Assistant | `controller/media_router.py` | Limited TV power control: read the configured `media_player` state, issue one `turn_on` only for an off/unavailable state, and read state back; an already-on target is a no-op. | Home Assistant bearer token and configured entity; Home Assistant owns entity state. | `provider-rpc.json` exercises off → wake → on readback, already-on no-write, and HTTP 503 state-read failure with no write through the production adapter and fake transport. This is adapter behavior only; live Home Assistant authorization, egress, and entity behavior remain unqualified. On 2026-12-16 the running controller was healthy, but a container environment inspection found `OZMA_HA_URL`, `OZMA_HA_TOKEN`, and `OZMA_TV_ENTITY` unset; the adapter reads these settings directly from the process environment, so there is no configured live target to qualify in this deployment. |
| Kodi | `controller/media_router.py` | `play` delegated; `control` supports pause, resume, absolute seek, and stop with active-player readback; `observe_session` limited to active player/readback | JSON-RPC credentials; Kodi owns receiver/player state | Local tests preserve same-provider edition IDs, require clarification for ambiguous matches, filter explicit release-year qualifiers, and read back the active library item ID/type before reporting playback. Transport failures, server errors, or unreadable replies for `Player.Open` remain uncertain and are not retried; only an explicit RPC rejection of the resume option allows one fallback. Receiver selection is deployment-bound. On 2026-12-14, a direct Jellyfin viewer-token stream played through Kodi raw JSON-RPC: Kodi was idle before launch, reported 4.35 seconds of advancing video, and returned to idle after stop; the temporary item/file were deleted and the viewer token revoked. A live `MediaRouter.play` run then selected a short Kodi library movie while idle, received matching item-ID/type readback, observed advancing playback, and stopped to zero active players. This qualifies configured adapter selection, launch, readback, and stop on the deployed Kodi receiver; neither run used an Ozma playback grant or captured decoded video/audio, TV HDR state, or continuation handoff. |
| Plex | `controller/integrations/media.py` | `read_catalog` unsupported in practice; `status` is a placeholder returning zero counts and `unknown` version | Token is accepted by constructor; no live API call is implemented | No search, ingestion, playback, capability discovery, or qualification. |
| Emby | No adapter found in repository search | `unintegrated` | None | Contract and auth scope not inventoried from a live instance. |
| YouTube / streaming services | No provider adapter found in repository search; generic bounded catalogue contract in `controller/voice_catalog.py` is deployment-provided | `search` limited through an external catalogue; `play` delegated; `deep_link` and `launch` unintegrated | Catalogue supplies offers and destination; playback provider owns stream/session | No official YouTube or streaming-service integration, deep-link/launch adapter, or playback observation evidence. |
| Tuner / capture workflow | `controller/media_workflow.py`, `controller/media_workflow_runtime.py`, and `controller/media_tuner.py` define versioned one-off workflows, checkpointed execution, and an atomic single-tuner reservation/conflict ledger. `/api/v1/media/workflows/jobs` exposes owner-scoped create/list/status/cancel/dispatch/resume and conflict reconsideration routes; tuner dispatch rejects conflicted, non-scheduled, and premature reservations and marks elapsed windows missed. A startup scheduler polls due tuner work, recovers running checkpoints after restart, and uses renewed SQLite worker leases to serialize dispatch. `tests/unit/controller/test_api_governance.py` qualifies owner binding, cross-user isolation, owner-filtered listing, conflict visibility/reconsideration, cancellation, dispatch timing, and scheduled fake-adapter execution. | Schedule ledger and API exist; `record` remains unintegrated and no tuner/guide adapter is registered | Opaque operator binding plus scoped secret reference; provider/device remains source authority | Synthetic guide/channel remaps only. No deployed device/provider adapters or hard process resource containment; recovery still depends on adapter idempotency and deadline enforcement. Live EPG mapping, recording/retention deletion, independently integrated output index, deployed sharing policy, and playback qualification remain open. |
| Music / audiobook server | No specialist media adapter found in repository search | `search`, `play`, `control`, and `observe_session` unintegrated for these provider types | None | Keep specialist semantics in provider-specific contracts; audiobook cross-device resume is not qualified. |
| FFmpeg / transform execution | `controller/routing/ffmpeg_provider.py`, `controller/routing/ffmpeg_executor.py`, `controller/routing/transforms.py`; legacy `ozma-encode/src/ffmpeg.rs` remains separate | `transcode` limited: exact-format graph planning uses verified, instance-bound capabilities; installed build inventory covers encoders, decoders, and filters; fixture verifiers cover remux, video/audio encode, narrow 8-bit SDR colorspace conversion, HDR10 metadata-preserving HEVC encode, and HDR10-to-BT.709 Hable tone-map execution | Selected local executable/build and configured per-instance capacity; executor probes stream and first-frame metadata before publication | The synthetic HDR10 tone-map fixture also checks seven grayscale levels and six colored patches against analytic Hable/BT.709 references on the selected software build. Real-content quality, broader gamut accuracy, named HDR/SDR display playback, Dolby Vision, subtitle rendering, hardware paths, live reservations/concurrency, the full source × transform × receiver matrix, and live receiver output remain open. |

**Live Seerr request-feed check (2026-12-15):** A read-only run against the
configured Seerr account used the Python `requested_movies(None)` bootstrap
and then `requested_movies(cursor)`. It returned a cursor with zero historical
items, followed by a monotonic cursor and zero new eligible viewer items.
Both requests were GETs to `/request` (`take=1` bootstrap, `take=50` poll);
the report contains only sanitized method/path/query metadata and is stored at
`/home/matt/.config/ozma/media-qualification/evidence/live-seerr-request-feed-2026-12-15.json`
with mode 0600. No provider state was modified. The live run proves current
bootstrap and empty-feed behavior only; the sanitized M0 fixture separately
proves selection and cursor advancement across ineligible rows.

**Live Seerr/Jellyfin discovery check (2026-12-15):** The read-only
`qualify_live_seerr_scoped_discovery.py` run found one exact Seerr result for
Big Buck Bunny (TMDB 10378), confirmed the Seerr account's Jellyfin user link,
and received HTTP 200 with zero matching items from that viewer's scoped
Jellyfin search. Seerr reported no existing request or availability; no
request was submitted and neither provider was modified. Protected report:
`/home/matt/.config/ozma/media-qualification/evidence/live-seerr-scoped-discovery-2026-12-15.json`
(mode 0600). This confirms current provider identity and unavailable state; it
does not by itself exercise the controller discovery endpoint.

**Live controller discovery API (2026-12-15):** The authenticated controller
route was then qualified against live Seerr with a complete full sync of the
linked Jellyfin viewer into a temporary private index. It returned the exact
`movie:tmdb:10378` result, `catalog_projection=joined`, `availability=not_checked`,
and zero catalog matches. The temporary index and app state were removed;
neither provider was modified. This proves live provider search through the
route and an empty viewer-scoped join. Positive catalog/offer matching remains
synthetic fixture evidence. Protected report:
`/home/matt/.config/ozma/media-qualification/evidence/live-seerr-discovery-api-2026-12-15.json`
(mode 0600).

## Rust parity evidence handoff

The M0 captures in [`docs/media-migration/m0/`](media-migration/m0/) are
replayable Python reference evidence at the recorded A3 inventory hash. Their
scope is narrower than the provider operation inventory above. Use this map
when K-media assigns each operation, event/RPC, durable resource, and receiver
outcome to a fixture or an explicit deferred/out-of-scope reason. Each captured
JSON HTTP response in `catalog.json` now also carries `json_text_key_order`, a
sanitized compact text form that preserves the Python response's key order and
integer values through outer fixture serialization. This is normalized from
parsed JSON, not the original numeric token bytes. P1 remains the evidence
for generic >64-bit integer handling and NaN rejection:

| Provider or surface | Captured evidence | Still needed for K-media / Rust parity |
|---|---|---|
| Jellyfin compatibility facade | [`coverage.json`](media-migration/m0/fixtures/coverage.json) has HTTP coverage for all 87 indexed Jellyfin-compatible handlers, including PlaybackInfo, ranged direct-stream responses, session start/progress/stop, and both `/emby` aliases. Its dispatch audit classifies 13 public and 74 MediaBrowser-protected operations. [`catalog.json`](media-migration/m0/fixtures/catalog.json) sends a valid controller JWT, trusted WireGuard source, and invalid MediaBrowser token to all 74 protected operations (222 HTTP 401 denials), and a valid MediaBrowser token to all 62 protected GETs (60 route-specific responses; HLS asset aliases require a scoped ticket). It also covers canonical and `/emby` shape-fallback denials and direct-stream ticket/header fallback, plus HLS session creation, playlist/segment delivery, cross-principal denial, close, and post-close denial. [`hls.json`](media-migration/m0/fixtures/hls.json) captures one successful 240p package, validates its private segment, verifies a grant-bound ready session survives index reopen, and proves startup cleanup of an expired package and abandoned build. | These are local facade/packager and durable-index fixtures, not upstream Jellyfin calls. Public-route behavior, protected write effects with valid credentials, provider failures, every shape-dependent fallback, GTX 1660 SUPER encoder path, and receiver playback remain separate qualification work. |
| Jellyfin catalog and local media routes | [`catalog.json`](media-migration/m0/fixtures/catalog.json) captures scoped catalog responses, selected denied-principal cases, and local metadata/identity writes against temporary state. [`jellyfin-sync.json`](media-migration/m0/fixtures/jellyfin-sync.json) runs the production adapter through a fake HTTP transport for paged full sync, fixed-overlap delta update, metadata fingerprinting when `DateLastSaved` is absent, 401/403 credential rejection, 429 rate limiting with `Retry-After` and no retry, a sanitized transport timeout, failed partial snapshots, and a changed page total. All captured provider requests are viewer-scoped GETs; the fixture verifies principal isolation, playback-progress-independent revisions, retained unknown rows, no publication of staged items, and no deletion on provider failure. | These are synthetic upstream responses, not live provider evidence. Broader catalog sizes, concurrent same-total changes, actual account revocation, provider-specific 5xx behavior, and storage-lease durability remain live or contract qualification items. |
| Seerr | [`recovery.json`](media-migration/m0/fixtures/recovery.json) captures accepted lost-POST reconciliation, unresolved absent/failed readback, and definite HTTP 400 rejection; ambiguous paths assert one POST and no retry. [`seerr-feed.json`](media-migration/m0/fixtures/seerr-feed.json) captures the new single-method bootstrap and filtered cursor feed. [`acquisition.json`](media-migration/m0/fixtures/acquisition.json) persists one acquisition through accepted, queued, imported, and playable states across index reopen, with idempotent duplicate begin. [`decisions.json`](media-migration/m0/fixtures/decisions.json) covers generic provider failure not being reported as no-match. Protected live reports cover empty-feed bootstrap/continuation, exact-work search with linked Jellyfin scope, and one positive deployed controller join from Seerr TMDB 45745 to the fresh viewer item and authorized ready offer. | Timeout and status failure are sanitized state-machine seams rather than real Seerr responses; the acquisition progression is local projection evidence, not proof of each upstream Seerr/Radarr/Jellyfin event. Rate-limit/truncation behavior and branch transitions remain to be mapped. Positive controller discovery/offer joining is qualified for one sample; the live request feed had no newly eligible items, and broad request/acquisition consistency remains open. |
| Kodi / receivers | [`provider-rpc.json`](media-migration/m0/fixtures/provider-rpc.json) captures a production JSON-RPC active-player read, exact-item playback through `_play_kodi_item`, pause/resume/seek/stop confirmation through `MediaRouter.control`, already-paused idempotence, no-active, ambiguous-player, and mismatched-grant no-write outcomes, and lost command/readback replies that yield `outcome_unknown` after one effect attempt. It also captures sanitized HTTP 401/503 failures, transport failure, invalid JSON/shape, and a JSON-RPC `-32601` error. It asserts transport loss and HTTP 503 during `Player.Open` through both the adapter and `_play_kodi_item` workflow produce `outcome_unknown` after exactly one open attempt. [`decisions.json`](media-migration/m0/fixtures/decisions.json) captures matching/mismatched readback and lost `Player.Open` reply. A live read through `MediaRouter._kodi` in the healthy `ozma-controller` container called `Player.GetActivePlayers` and observed one video player; protected evidence is `/home/matt/.config/ozma/media-qualification/evidence/kodi-provider-read-2026-12-16/player-get-active-players.json`. This qualifies that live read path only. | Live provider auth/error behavior, per-receiver grants, physical output, and readback recovery boundaries remain separate qualification items. |
| Radarr | [`radarr.json`](media-migration/m0/fixtures/radarr.json) exercises `download_status` against a mocked HTTP transport: matching ETA, complete paginated no-match, matching item on page two, a queue total changing between pages, the five-page bound, full pages without a total, failed import, HTTP 401, malformed response shape, and timeout. Workflow capture still uses a synthetic provider definition without dispatch. Live read-only adapter probes now qualify one complete absence and one existing matching queue row classified `queued` (no ETA). | Active downloading/ETA, failed-import matching state, page-bound/truncation behavior, queue changes, and provider failures remain unqualified live. The reader scans at most five 100-row pages and reports `incomplete` rather than absence when the page bound is reached, totals change, or a known total is not satisfied. A short final page or a stable total fully covered by the read is required to establish no match. A matching row on a consistent page retains its decision-relevant status. Any deferred write surface remains explicitly unsupported. |
| FFmpeg and shared probe library | [`probe.json`](media-migration/m0/fixtures/probe.json) captures H.264/AAC/forced-subtitle serialization, 8-bit and 10-bit AV1 RFC 6381 parsing, invalid/missing source errors, bounded subprocess outcomes, and stable build inventory fingerprints. The Python listing parser now accepts hyphenated names and reports this host's `libaom-av1` encoder consistently with successful probing. [`hls.json`](media-migration/m0/fixtures/hls.json) covers one CPU-generated 240p VOD package. | This is one installed FFmpeg build and one CPU HLS profile, not the source × transform × receiver matrix. Kiro should preserve hyphenated encoder/decoder/filter names in the Rust library; GPU, HLS route/segment delivery, and broader transform parity remain open. |
| Events, RPCs, and durable resources | [`durability.json`](media-migration/m0/fixtures/durability.json) confirms a scoped catalog row, completed sync cursor, watermark, and snapshot revision survive reopening the SQLite index; [`acquisition.json`](media-migration/m0/fixtures/acquisition.json) covers one durable acquisition trajectory and scope isolation; [`hls.json`](media-migration/m0/fixtures/hls.json) confirms a published grant-bound HLS session survives index reopen with principal-scoped lookup. | These do not cover the complete event/RPC edge set or B1-granted storage lease discovery and lifecycle. K-media must enumerate each edge and resource from the owned inventory, then map it to replayable parity evidence or a reasoned deferral. |

These gaps do not invalidate the M0 acceptance criterion. They prevent using
M0 alone as K-media sign-off or as complete Rust parity evidence.

**Native media delivery qualification (2026-12-15):** A real 854×480 H.264/AAC
Sintel trailer was registered in an isolated `ozma-local` index with a
viewer-scoped playback grant. Production controller handlers selected the
offer and served authenticated byte ranges; an unbound viewer received 403.
mpv played through the controller content endpoint to Xvfb and a temporary
PipeWire audio sink, with seek/pause/resume readback and decoded frame/audio
capture. The exact grant was revoked and the temporary media/index removed.
This qualifies native delivery with real source bytes, but does not establish
provider-owned Jellyfin playback, household LAN performance, or a physical
receiver. Protected evidence:
`/home/matt/.config/ozma/media-qualification/evidence/native-real-controller-delivery-2026-12-15/report.json`.

**Kodi live control qualification (2026-12-14):** The write-scoped media API
started one library item on the idle Pi receiver, confirmed item identity, paused,
repeated pause without toggling, resumed, sought to 20 seconds, and stopped to
zero active players. Kodi JSON-RPC introspection identified the absolute
`Player.Position.Time` seek schema; an earlier relative-seconds attempt was not
counted as passing. The final live report is
`/home/matt/.config/ozma/media-qualification/evidence/kodi-live-playback-2026-12-14/media-control-api.json`.
The route is qualified through a local API handler and live receiver, not a
deployed controller process or playback-grant session.

**Jellyfin live qualification update (2026-12-14):** After the sample was
indexed by the production adapter, a deliberately invalid viewer token received
HTTP 401 and the sync state became `revoked`; the prior catalog row remained
available as `unknown`, with its full-scan watermark preserved. This exercises
credential rejection without revoking the real account. After exact test-item
cleanup, a complete full sync marked the absent row stale and removed it from
the fresh view. The protected report is
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-catalog-sync-2026-12-14/live-outage-and-deletion-reconciliation.json`.
This does not qualify an actual account revocation or a provider outage.

## Contract requirements for new adapters

An adapter declaration must identify:

1. A stable provider namespace and contract revision; provider item IDs remain
   opaque and do not become canonical work or edition IDs.
2. Each capability and operation profile, including whether it is native,
   limited, delegated, or unavailable.
3. Authentication principal and grant scope for catalog reads, requests,
   capture, derived assets, and playback separately.
4. The authoritative state source, update method (event, cursor, or polling),
   rate/latency constraints, and stale/unknown behavior.
5. Evidence returned by each effect: accepted, queued, imported, ready,
   launched, or observed playing are distinct outcomes.
6. Idempotency or reconciliation behavior after a timeout or lost response.
7. Explicit compatibility limitations for clients, media types, and operations.

This revision is an audit baseline. It does not satisfy the provider-backed
release gate: live deployment qualification, durable indexing, and the named
receiver scenarios remain outstanding. Update the rows as adapters are
implemented, and keep the evidence reference for each changed state.
