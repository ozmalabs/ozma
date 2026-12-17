# Media Routing

**Status:** Draft  
**Version:** 0.1

This document adds the **content layer** to Ozma's routing model. It is the
missing middle between an intent ("play Dune on the TV") and a signal pipeline
(Kodi → HDMI → lounge display).

The routing engine deliberately does not know what "Dune" is. Content
resolution belongs to a media source adapter; target selection belongs to the
graph and zone model; transport belongs to the route calculator.

---

## 1. Two different questions

| Question | Owner |
|---|---|
| What did the user mean? | Cognition backend (rules and/or Ocelot) |
| Which library item is it? | Media source adapter (Jellyfin/Kodi/MA/Spotify) |
| Which receiver should play it? | Zone/alias resolver on the graph |
| How does the signal reach that receiver? | Route calculator |
| What is playing and where? | Playback session store |

A `media.play` intent is therefore executed in two phases:

1. **Resolve** — query → `MediaItem`; target phrase → `MediaReceiver` device.
2. **Activate** — source adapter starts playback on the receiver; the route
   calculator selects/activates the output pipeline if Ozma owns the signal.

For a Jellyfin/Kodi setup the second phase may be a control-path operation:
Jellyfin tells Kodi to play an item, and Kodi owns the HDMI output. Ozma still
models the receiver and its state, even when it does not carry the video bits.

---

## 2. Media intent

```yaml
Intent:
  name: media.play
  description: Play a library item on a receiver
  priority: 60
  streams:
    - media_type: video
      required: true
      content:
        query: "Dune"
        kind: auto          # movie | series | episode | track | album | playlist
        service: auto       # jellyfin | kodi | spotify | music_assistant | auto
        item_id: null       # resolved id, optional
      target:
        zone: lounge        # spatial zone or room
        receiver: null      # DeviceRef; resolved from zone/defaults if absent
        phrase: "the TV"    # original user phrase, for aliases/explainability
      playback:
        mode: play          # play | resume | next | shuffle | search
        profile: null       # user/library profile (e.g. Jellyfin user)
        quality: null       # intent preference, not a hard constraint
```

`content` and `playback` are new fields on `StreamIntent` (or on a dedicated
`MediaIntent`). They are data for the media adapter, not constraints for the
transport router.

### Resolution order

1. Explicit receiver/device in the utterance.
2. Explicit room/zone.
3. Person/profile default.
4. Originating zone (satellite/mic/agent).
5. Global service default.
6. Ask for clarification.

This mirrors the existing zone-distance preference in the route cost model.
The resolver MUST return the phrase it used and why, for explainability.

---

## 3. Media items and sessions

```yaml
MediaItem:
  id: string
  source: "jellyfin" | "kodi" | "spotify" | "music_assistant"
  kind: movie | series | episode | track | album | playlist
  title: string
  year: uint?
  show_title: string?
  season: uint?
  episode: uint?
  runtime_seconds: uint?
  metadata: object?          # artwork, provider ids, versions, subtitles

PlaybackSession:
  id: string
  intent_id: string?
  source: DeviceRef
  receiver: DeviceRef
  item: MediaItem
  state: starting | playing | paused | stopped | buffering | failed
  position_ms: uint?
  duration_ms: uint?
  queue: MediaItem[]
  profile: string?
  started_at: datetime
  updated_at: datetime
```

A session is not a pipeline. A pipeline can be replaced/failovered without
losing the playback session; a session can move to another receiver (cast
transfer) without changing the item.

---

## 4. Adapter contracts

### Media source

```python
class MediaSourceAdapter:
    service_type: str

    async def search(query: str, kind: str, profile: str | None,
                     limit: int = 10) -> list[MediaItem]: ...

    async def next_up(series_id: str, profile: str | None) -> MediaItem | None: ...

    async def play(item: MediaItem, receiver: DeviceRef,
                   mode: str = "play") -> PlaybackSession: ...

    async def state(session: PlaybackSession) -> PlaybackState: ...

    async def health() -> dict: ...
```

Implementations:

- **Jellyfin** — `/Items` for search, `/Shows/NextUp` for next episode,
  `/Sessions/{id}/Playing` where the client supports remote control.
- **Kodi** — `VideoLibrary.GetMovies/GetTVShows`, `VideoLibrary.GetEpisodes`,
  `Player.Open`; useful as a receiver/bridge when Kodi owns the display.
- **Music Assistant** — audio sources and queues; never video.
- **Spotify** — Spotify Connect/librespot; audio only.

### Media receiver

```yaml
MediaReceiverDevice:
  type: media_receiver
  receiver_type: kodi | chromecast | dlna_renderer | airplay | spotify_connect | tv_app
  control:
    protocol: jsonrpc | jellyfin_session | upnp | cec | ir
    address: ...
  playback_state: PlaybackState
  can_receive_from: ["jellyfin", "kodi", "spotify"]
```

The graph model already has `MediaReceiverDevice`; this document adds the
minimum control and session fields needed for `media.play`.

---

## 5. Execution flow

```
utterance
  └─ cognition backend
       ├─ Ocelot (optional, graph-native understanding seed)
       └─ deterministic rules (always available)
            └─ media.play intent
                 ├─ source.search / source.next_up
                 ├─ target resolver (zone, alias, profile, defaults)
                 ├─ source.play(item, receiver)
                 ├─ route calculator (if Ozma carries the signal)
                 └─ playback session + state
```

The cognition backend NEVER calls a media API directly. It only produces a
structured intent. This keeps the same text → intent contract for rules, Ocelot,
LLMs, and tests.

---

## 6. Optional Ocelot cognition backend

Ocelot is a graph-native cognition engine with a stateful OpenAI-compatible
chat API (`/v1/chat/completions`, model `ocelot`). Ozma may register it as an
optional `CognitionProvider`:

```python
class CognitionProvider:
    name: str
    async def understand(text, context) -> CognitionResult: ...
    async def health() -> dict: ...
```

The provider asks Ocelot for one JSON object:

```json
{
  "intent": "media.play",
  "confidence": 0.92,
  "slots": {
    "query": "Samurai Pizza Cats",
    "kind": "series",
    "target": "TV",
    "mode": "next"
  },
  "reply": null
}
```

The router validates the shape and falls back to deterministic rules when
Ocelot is unavailable, returns non-JSON, or is unsure. Ocelot remains an
**understanding seed**, not a hard dependency.

---

## 7. Plugin registration

New plugin capabilities:

- `cognition_backend` — `register_cognition_provider(provider)`
- `media_router` — `register_media_router(router)`

Built-in plugins:

- `ocelot-cognition` — optional, enabled by `OZMA_OCELOT_TOKEN`.
- `media-router` — Jellyfin/Kodi video, enabled by `OZMA_KODI_*` and/or
  `OZMA_JELLYFIN_*`.

Controller endpoints:

```http
GET  /api/v1/cognition/health
POST /api/v1/cognition/understand   {text, context}
POST /api/v1/intent                 {text, context}
GET  /api/v1/media/health
GET  /api/v1/media/search?query=...&kind=...
POST /api/v1/media/play             {query, kind, target, mode}
GET  /api/v1/media/catalog/search?q=...&limit=50&cursor=...
```

The media-router endpoints require a JWT bound to the configured
`OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID`: search requires `read`, playback
requires `write`, and health requires `admin`. Provider profile IDs are fixed
in server configuration and cannot be selected in a request. Set
`OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID` to the Ozma user UUID and
`OZMA_JELLYFIN_USER_ID` to the corresponding Jellyfin viewer ID. Health omits
provider URLs and error bodies. A timeout after Kodi accepts `Player.Open` but
before item readback is returned as HTTP 504 with
`detail.code=playback_outcome_unknown`; clients must inspect receiver state
before retrying. The router only accepts `play` and `next` modes. Existing
resume state is applied by Kodi when available.
Search responses include `complete` and `unavailable_providers`. Voice play
results include `search_complete` and the same provider list; an incomplete
search with no match reports `search_incomplete` instead of claiming the item
is absent. Partial results remain usable but are marked incomplete. Provider
error bodies and credentials are not returned or logged.

`/api/v1/media/search` is the deployment-bound voice adapter. The canonical
index endpoint `/api/v1/media/catalog/search` searches the durable scoped
catalog and returns provider item identity, freshness evidence, and a signed
snapshot cursor. It requires a read-scoped JWT whose named user ID matches
`OZMA_MEDIA_PRINCIPAL_USER_ID`; it never resolves a viewer from query
parameters, WireGuard identity, or a legacy admin token. Query length is
limited to 200 characters and page size to 100 rows. The API currently permits
the indexed `prefix` mode only; substring search remains unavailable until
the index can bound its database work. A cursor is bound to the viewer's
configured principal scope and search filters; a changed snapshot returns
`409` and a malformed or mismatched cursor returns `400`.

The voice web console becomes a client of `POST /api/v1/intent`; it no longer
owns media parsing or routing.

### Configuration

```sh
# Optional graph-native cognition
OZMA_COGNITION=auto          # auto | rules | ocelot
OZMA_OCELOT_URL=http://127.0.0.1:8790/v1
OZMA_OCELOT_TOKEN=...
OZMA_OCELOT_MODEL=ocelot

# Video adapter
OZMA_KODI_URL=http://192.168.40.35:8080
OZMA_KODI_USER=kodi
OZMA_KODI_PASSWORD=...
OZMA_JELLYFIN_URL=http://127.0.0.1:8096
OZMA_JELLYFIN_API_KEY=...
OZMA_JELLYFIN_USER_ID=...
OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID=...  # Ozma UUID authorized for this fixed provider viewer
OZMA_MEDIA_ROUTER=1                    # set to 0 to disable the media router

# Optional TV wake (Kodi/CEC usually handles this)
OZMA_HA_URL=http://127.0.0.1:8123
OZMA_HA_TOKEN=...
OZMA_TV_ENTITY=media_player.lounge_tv
```

Without `OZMA_OCELOT_TOKEN`, deterministic rules remain active. The controller
loads the media router from `main.py` when `OZMA_MEDIA_ROUTER` is enabled. If
the router is not configured, or the requested provider is unavailable, the
endpoints return a sanitized service error. Search and playback also remain
unavailable until the named Ozma viewer binding is set.

The optional controller catalog poller is separately configured with a
private index path and an explicit Jellyfin-to-Ozma identity binding:

```sh
OZMA_MEDIA_INDEX_PATH=/var/lib/ozma/media-index.sqlite
OZMA_MEDIA_PRINCIPAL_SCOPE=viewer:ozma-user-id
OZMA_MEDIA_PRINCIPAL_USER_ID=ozma-user-id
```

It reuses the configured Jellyfin URL, API key, and Jellyfin user ID above,
but verifies the API key against `/Users/Me` on every sync before importing
into the configured scope. Keep this token dedicated to the selected viewer.
With any setting missing, catalog sync and index search stay unavailable.

---

## 8. Open issues

- Jellyfin `NextUp` needs a user id; profiles must map to Jellyfin users.
- Kodi's Jellyfin addon playback may need a receiver adapter rather than a
  direct `Player.Open`; model both and prefer the official Jellyfin session
  path when it works.
- DRM apps (Netflix etc.) cannot be searched/launched through this contract;
  they remain input/CEC/IR control, not library items.
- Version/edition disambiguation (4K, director's cut, subtitles) needs a
  `MediaItem.metadata` policy and a clarification response.
- Multi-user Spotify accounts and Jellyfin profiles should be resolved by the
  same profile resolver, not by each adapter.
- Long-running playback session state should survive controller restarts.
