# Jellyfin/Kodi Media Router

Video-only content resolver. It searches the Jellyfin and/or Kodi library,
selects the item (next unwatched episode for a series), and starts playback on
the lounge Kodi player.

Enable:

```sh
export OZMA_KODI_URL=http://192.168.40.35:8080
export OZMA_KODI_USER=kodi
export OZMA_KODI_PASSWORD=...
export OZMA_JELLYFIN_URL=http://127.0.0.1:8096
export OZMA_JELLYFIN_API_KEY=...
export OZMA_JELLYFIN_USER_ID=...
export OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID=...  # Ozma user UUID
```

To send an Ozma catalog offer to Kodi through viewer-granted native delivery,
also configure the controller's LAN origin as seen by the receiver:

```sh
export OZMA_MEDIA_RECEIVER_CONTENT_ORIGIN=https://ozma.example.lan
```

The Compose deployment reads these provider settings and the receiver origin
from the repository's ignored `.env` file. Keep that file private (`0600`), set
`OZMA_AUTH=1`, and bind the media router to a named Ozma user. Compose stores
that deployment's users and media index in its persistent data volume and
mounts the Jellyfin media path read-only for path resolution. Use an HTTPS
origin trusted by Kodi. A plain HTTP LAN origin does not protect a short-lived
content ticket from other devices on that network.

The controller uses this explicit origin to create an absolute content URL and
sends Kodi a five-minute, read-scoped `ozma_media_content` cookie ticket. Kodi
must be able to reach the origin; when using HTTPS, its certificate must be
trusted by the receiver. The content endpoint accepts ticket-bound `HEAD` metadata probes and
`GET` byte-range reads without placing the ticket in a query string. The
`POST /api/v1/media/offers/{offer_id}/play` operation requires
`write`, checks that the offer is ready and granted to the named viewer, and
reports success only after Kodi reads back that exact content endpoint. Keep
the existing `/api/v1/media/play` operation for Kodi/Jellyfin library-ID
selection; it does not use an Ozma delivery grant.

To control a grant-bound Kodi stream through `POST /api/v1/media/control`, pass
its `offer_id` with the action. The handler revalidates that viewer's active
grant and checks that Kodi's current item still points to the exact configured
content URL before changing playback.

Optional TV wake via Home Assistant:

```sh
export OZMA_HA_URL=http://127.0.0.1:8123
export OZMA_HA_TOKEN=...
export OZMA_TV_ENTITY=media_player.lounge_tv
```

Music is deliberately not handled here; Music Assistant owns audio. The
controller exposes `GET /api/v1/media/health`, `GET /api/v1/media/search`, and
`POST /api/v1/media/play`. Search is bound to the configured Ozma user and
requires `read`; playback requires `write`; health requires `admin` and returns
sanitized provider status. The configured Jellyfin viewer is fixed server-side
and cannot be overridden by a request. Kodi playback that lacks provider
readback returns `playback_outcome_unknown`; inspect the receiver before any
retry. Disable startup integration with `OZMA_MEDIA_ROUTER=0`.

Search results identify the provider-reported item and include normalized-title
similarity evidence. Playback results add the selection basis and, after Kodi
confirms the active library item, the observed provider item ID and media type.
Similarity scores use Python's `SequenceMatcher` ratio; they are ranking
evidence, not calibrated probabilities. Ambiguous play results include the
candidate identities and their search evidence. Search responses report
`complete` and `unavailable_providers` so a partial provider outage is not
mistaken for a complete no-match result; provider error bodies are not returned
or logged.
