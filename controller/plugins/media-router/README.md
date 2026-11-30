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
```

Optional TV wake via Home Assistant:

```sh
export OZMA_HA_URL=http://127.0.0.1:8123
export OZMA_HA_TOKEN=...
export OZMA_TV_ENTITY=media_player.lounge_tv
```

Music is deliberately not handled here; Music Assistant owns audio. The router
returns structured `{ok, reply, item, series, resumed}` results, and exposes
`GET /api/v1/media/health`, `GET /api/v1/media/search`, and
`POST /api/v1/media/play`.
