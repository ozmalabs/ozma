# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Media library resolution and playback adapters.

This is the content layer that sits between a structured media intent and the
routing engine. It answers "which item did the user mean?" and "play it on this
receiver". The routing engine remains responsible for the signal path.

First implementation: Jellyfin/Kodi library search + Kodi JSON-RPC playback.
The same interface can be backed by the official Home Assistant Jellyfin
integration or Music Assistant for audio later.
"""

from __future__ import annotations

import asyncio
import difflib
import logging
import os
import re
from dataclasses import dataclass, field
from typing import Any, Optional
from urllib.parse import urlsplit

import httpx

if __package__:
    from .ozma_media import MediaId, OzmaMedia
    from .jellyfin_auth import jellyfin_authorization_header
    from .picture_policy import plan as picture_plan
else:
    from ozma_media import MediaId, OzmaMedia
    from jellyfin_auth import jellyfin_authorization_header
    from picture_policy import plan as picture_plan

log = logging.getLogger("ozma.media_router")

UNSUPPORTED_ROOM_WORDS = (
    "office", "bedroom", "kitchen", "study", "shed", "workshop",
    "bathroom", "ensuite", "hallway", "laundry",
)
TV_WORDS = ("tv", "television", "telly", "lounge", "living room", "living", "kodi", "here")
MUSIC_WORDS = ("spotify", "music", "song", "album", "playlist", "radio", "podcast")
KODI_EFFECTFUL_METHODS = {"Player.Open", "Player.PlayPause", "Player.Seek", "Player.Stop",
                          "Player.SetAudioStream", "Player.SetSubtitle"}


def _norm(text: str) -> str:
    text = text.casefold().strip()
    text = re.sub(r"^(the|a|an)\s+", "", text)
    text = re.sub(r"[^\w\s]", " ", text)
    return re.sub(r"\s+", " ", text).strip()


def _split_release_year(query: str) -> tuple[str, int | None]:
    match = re.fullmatch(r"\s*(.+?)\s+(?:\(((?:19|20)\d{2})\)|((?:19|20)\d{2}))\s*", query)
    if not match:
        return query.strip(), None
    return match[1], int(match[2] or match[3])


@dataclass
class MediaRouterConfig:
    kodi_url: str = ""
    kodi_user: str = ""
    kodi_password: str = ""
    kodi_timeout: float = 10.0
    jellyfin_url: str = ""
    jellyfin_api_key: str = ""
    jellyfin_user_id: str = ""
    ha_url: str = "http://127.0.0.1:8123"
    ha_token: str = ""
    tv_entity: str = "media_player.lounge_tv"
    default_target: str = "lounge"
    receiver_content_origin: str = ""
    picture_preference: str = 'reference'

    @classmethod
    def from_env(cls) -> "MediaRouterConfig":
        return cls(
            kodi_url=os.environ.get("OZMA_KODI_URL", "").rstrip("/"),
            kodi_user=os.environ.get("OZMA_KODI_USER", ""),
            kodi_password=os.environ.get("OZMA_KODI_PASSWORD", ""),
            kodi_timeout=float(os.environ.get("OZMA_KODI_TIMEOUT", "10")),
            jellyfin_url=os.environ.get("OZMA_JELLYFIN_URL", "").rstrip("/"),
            jellyfin_api_key=os.environ.get("OZMA_JELLYFIN_API_KEY", ""),
            jellyfin_user_id=os.environ.get("OZMA_JELLYFIN_USER_ID", ""),
            ha_url=os.environ.get("OZMA_HA_URL", "http://127.0.0.1:8123").rstrip("/"),
            ha_token=os.environ.get("OZMA_HA_TOKEN", ""),
            tv_entity=os.environ.get("OZMA_TV_ENTITY", "media_player.lounge_tv"),
            default_target=os.environ.get("OZMA_MEDIA_TARGET_DEFAULT", "lounge"),
            picture_preference=os.environ.get('OZMA_PICTURE_PREFERENCE', 'reference'),
            receiver_content_origin=os.environ.get(
                "OZMA_MEDIA_RECEIVER_CONTENT_ORIGIN", ""
            ).rstrip("/"),
        )

    @property
    def kodi_enabled(self) -> bool:
        return bool(self.kodi_url and self.kodi_user and self.kodi_password)

    @property
    def jellyfin_enabled(self) -> bool:
        return bool(self.jellyfin_url and self.jellyfin_api_key)

    @property
    def enabled(self) -> bool:
        return self.kodi_enabled or self.jellyfin_enabled


@dataclass
class MediaItem:
    id: str
    title: str
    year: int | None
    kind: str                    # movie | series
    source: str
    playcount: int = 0
    resume_position: float = 0.0
    show_title: str = ""
    season: int = 0
    episode: int = 0
    raw: dict[str, Any] = field(default_factory=dict)
    match_evidence: dict[str, Any] | None = None
    selection_evidence: dict[str, Any] | None = None
    playback_evidence: dict[str, Any] | None = None
    series_identity: MediaId | None = None

    def ozma_media(self, *, associations=()) -> OzmaMedia:
        """Build catalogue facts separately from the legacy playback response."""
        year = self.raw.get('year') if self.source == 'kodi' and self.kind == 'episode' else self.year
        return OzmaMedia.from_provider(MediaId(self.source, self.kind, self.id), self.title,
                                       year, self.raw, series=self.series_identity,
                                       associations=associations)

    def to_dict(self) -> dict[str, Any]:
        item = {
            "id": self.id,
            "title": self.title,
            "year": self.year,
            "kind": self.kind,
            "source": self.source,
            "show_title": self.show_title or None,
            "season": self.season or None,
            "episode": self.episode or None,
        }
        evidence: dict[str, Any] = {
            "identity": {
                "level": "provider_reported",
                "provider": self.source,
                "provider_item_id": self.id,
            },
        }
        if self.match_evidence is not None:
            evidence["query_match"] = dict(self.match_evidence)
        if self.selection_evidence is not None:
            evidence["selection"] = dict(self.selection_evidence)
        if self.playback_evidence is not None:
            evidence["playback"] = dict(self.playback_evidence)
        item["evidence"] = evidence
        return item


class MediaRouterError(RuntimeError):
    pass


class KodiRpcError(MediaRouterError):
    """Kodi returned an explicit JSON-RPC error response."""

    def __init__(self, message: str, code: int | None = None) -> None:
        super().__init__(message)
        self.code = code


class KodiCommandOutcomeUnknown(MediaRouterError):
    """A Kodi effect may have happened, but its reply was not observed."""


class MediaRouter:
    def __init__(self, config: MediaRouterConfig, *, picture_session=None, picture_context=None) -> None:
        self.config = config
        self._picture_session = picture_session
        self._picture_context = picture_context
        self._picture_monitor = None

    async def close_picture(self):
        """Release the previous display lease on replacement, stop or shutdown."""
        monitor, self._picture_monitor = self._picture_monitor, None
        if monitor is not None and monitor is not asyncio.current_task():
            monitor.cancel()
            await asyncio.gather(monitor, return_exceptions=True)
        if self._picture_session is not None:
            return await self._picture_session.stop()

    async def _watch_picture(self, player_id, item_id, kind):
        try:
            while True:
                await asyncio.sleep(2)
                observed = (await self._kodi('Player.GetItem', {'playerid':player_id})).get('item') or {}
                if str(observed.get('id')) != item_id or observed.get('type') != kind:
                    break
        except asyncio.CancelledError:
            raise
        except Exception:
            log.warning('Picture session lost playback readback')
        if self._picture_monitor is asyncio.current_task():
            try:
                await self.close_picture()
            except Exception:
                log.warning('Picture restoration outcome unknown')

    async def _prepare_picture(self, item, details):
        try:
            options = self._picture_context(item) if self._picture_context else {}
            display = dict(options.get('display', {}))
            # Kodi owns this video plane. Never apply the Ozma SDR shader here.
            display['owns_pixels'] = False
            return picture_plan({**item.raw, **details, 'type':item.kind}, display,
                                preference=options.get('preference',self.config.picture_preference),
                                lux=options.get('lux'))
        except Exception:
            log.warning('Picture evidence unavailable; keeping original playback')
            return None

    # ── Kodi JSON-RPC ─────────────────────────────────────────────────────

    async def _kodi(self, method: str, params: dict | None = None) -> dict:
        if not self.config.kodi_enabled:
            raise MediaRouterError("Kodi is not configured")
        payload = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}
        try:
            async with httpx.AsyncClient(timeout=self.config.kodi_timeout) as client:
                r = await client.post(
                    f"{self.config.kodi_url}/jsonrpc",
                    json=payload,
                    auth=(self.config.kodi_user, self.config.kodi_password),
                )
        except httpx.HTTPError as exc:
            if method in KODI_EFFECTFUL_METHODS:
                if method != "Player.Open":
                    raise KodiCommandOutcomeUnknown(
                        f"Kodi may have applied {method}; check the receiver before retrying."
                    ) from None
                raise KodiCommandOutcomeUnknown(
                    "Kodi may have started playback, but its reply was lost. Check the player before retrying."
                ) from None
            raise MediaRouterError("Kodi is unreachable") from None
        if r.status_code == 401:
            raise MediaRouterError("Kodi rejected the configured credentials")
        if r.status_code >= 400:
            if method in KODI_EFFECTFUL_METHODS and r.status_code >= 500:
                if method != "Player.Open":
                    raise KodiCommandOutcomeUnknown(
                        f"Kodi returned a server error after {method}; check the receiver before retrying."
                    )
                raise KodiCommandOutcomeUnknown(
                    "Kodi returned a server error after the playback command. Check the player before retrying."
                )
            raise MediaRouterError(f"Kodi HTTP {r.status_code}")
        try:
            data = r.json()
        except ValueError:
            if method in KODI_EFFECTFUL_METHODS:
                if method != "Player.Open":
                    raise KodiCommandOutcomeUnknown(
                        f"Kodi returned an unreadable reply after {method}; check the receiver before retrying."
                    ) from None
                raise KodiCommandOutcomeUnknown(
                    "Kodi returned an unreadable playback reply. Check the player before retrying."
                ) from None
            raise MediaRouterError("Kodi returned invalid JSON") from None
        if not isinstance(data, dict):
            if method in KODI_EFFECTFUL_METHODS:
                if method != "Player.Open":
                    raise KodiCommandOutcomeUnknown(
                        f"Kodi returned an invalid reply after {method}; check the receiver before retrying."
                    )
                raise KodiCommandOutcomeUnknown(
                    "Kodi returned an invalid playback reply. Check the player before retrying."
                )
            raise MediaRouterError("Kodi returned an invalid JSON-RPC response")
        if (
            data.get("jsonrpc") != "2.0"
            or type(data.get("id")) is not int
            or data["id"] != payload["id"]
        ):
            if method in KODI_EFFECTFUL_METHODS:
                if method == "Player.Open":
                    raise KodiCommandOutcomeUnknown(
                        "Kodi returned an uncorrelated playback reply. Check the player before retrying."
                    )
                raise KodiCommandOutcomeUnknown(
                    f"Kodi returned an uncorrelated reply after {method}; check the receiver before retrying."
                )
            raise MediaRouterError("Kodi returned an uncorrelated JSON-RPC response")
        has_error = "error" in data
        if has_error == ("result" in data):
            if method in KODI_EFFECTFUL_METHODS:
                if method == "Player.Open":
                    raise KodiCommandOutcomeUnknown(
                        "Kodi returned an invalid playback response envelope. Check the player before retrying."
                    )
                raise KodiCommandOutcomeUnknown(
                    f"Kodi returned an invalid response envelope after {method}; check the receiver before retrying."
                )
            raise MediaRouterError("Kodi returned an invalid JSON-RPC response envelope")
        if has_error:
            error = data["error"]
            if (
                not isinstance(error, dict)
                or type(error.get("code")) is not int
                or not isinstance(error.get("message"), str)
            ):
                if method in KODI_EFFECTFUL_METHODS:
                    if method == "Player.Open":
                        raise KodiCommandOutcomeUnknown(
                            "Kodi returned an invalid playback error response. Check the player before retrying."
                        )
                    raise KodiCommandOutcomeUnknown(
                        f"Kodi returned an invalid error response after {method}; check the receiver before retrying."
                    )
                raise MediaRouterError("Kodi returned an invalid JSON-RPC error")
            raise KodiRpcError(error["message"], error["code"])
        return data.get("result") or {}

    async def _ensure_tv_on(self) -> None:
        if not self.config.ha_token or not self.config.tv_entity:
            return
        headers = {"Authorization": f"Bearer {self.config.ha_token}"}
        try:
            async with httpx.AsyncClient(timeout=4.0) as client:
                r = await client.get(
                    f"{self.config.ha_url}/api/states/{self.config.tv_entity}",
                    headers=headers,
                )
                if r.status_code != 200:
                    return
                state = (r.json() or {}).get("state")
                if state in ("off", "standby", "unavailable", "unknown"):
                    try:
                        await client.post(
                            f"{self.config.ha_url}/api/services/media_player/turn_on",
                            headers=headers,
                            json={"entity_id": self.config.tv_entity},
                        )
                    except httpx.HTTPError:
                        # The TV may have accepted the request before its reply
                        # was lost; read state before treating wake as failed.
                        log.debug("TV wake acknowledgement failed")
                    for _ in range(3):
                        await asyncio.sleep(1.0)
                        r = await client.get(
                            f"{self.config.ha_url}/api/states/{self.config.tv_entity}",
                            headers=headers,
                        )
                        if r.status_code == 200 and (r.json() or {}).get("state") == "on":
                            break
        except httpx.HTTPError:
            log.debug("TV wake failed", exc_info=True)

    async def _ensure_kodi_ready(self) -> None:
        for _ in range(3):
            players = await self._kodi("Player.GetActivePlayers")
            if players:
                return
            try:
                gui = await self._kodi(
                    "GUI.GetProperties", {"properties": ["currentwindow"]}
                )
                window_id = (gui.get("currentwindow") or {}).get("id")
            except MediaRouterError:
                window_id = None
            if window_id == 10000:
                return
            await self._kodi("Input.Back")
            await asyncio.sleep(0.4)
        try:
            await self._kodi("Input.Home")
            await asyncio.sleep(0.4)
        except MediaRouterError:
            pass

    async def _stop_playback(self) -> None:
        try:
            players = await self._kodi("Player.GetActivePlayers")
            for player in players:
                await self._kodi("Player.Stop", {"playerid": player["playerid"]})
            if players:
                await asyncio.sleep(0.5)
        except MediaRouterError:
            pass

    async def _wait_for_playback(self, expected: MediaItem, timeout: float = 5.0) -> dict[str, Any]:
        deadline = asyncio.get_running_loop().time() + timeout
        while asyncio.get_running_loop().time() < deadline:
            try:
                players = await self._kodi("Player.GetActivePlayers")
            except MediaRouterError:
                # Player.Open may already have taken effect. A lost or failed
                # readback must remain an unknown outcome, never a safe retry.
                await asyncio.sleep(0.5)
                continue
            for player in players:
                try:
                    current = await self._kodi("Player.GetItem", {
                        "playerid": player["playerid"], "properties": ["title"],
                    })
                except MediaRouterError:
                    continue
                observed = current.get("item") or {}
                expected_type = "movie" if expected.kind == "movie" else "episode"
                try:
                    matches_id = int(observed.get("id")) == int(expected.id)
                except (TypeError, ValueError):
                    matches_id = False
                if matches_id and observed.get("type") == expected_type:
                    return {
                        "level": "provider_readback",
                        "provider": "kodi",
                        "method": "Player.GetItem",
                        "player_id": player.get("playerid"),
                        "provider_item_id": str(observed["id"]),
                        "media_type": observed["type"],
                        "title": observed.get("label") or observed.get("title"),
                        "criteria": ["provider_item_id", "media_type"],
                    }
            await asyncio.sleep(0.5)
        raise KodiCommandOutcomeUnknown(
            f"Kodi did not confirm playback of the selected {expected.kind}; "
            "check the active item and receiver before retrying"
        )

    async def play_granted_content(
        self, content_url: str, ticket: str, offer_id: str,
        target: str | None = None,
        *, before_open=None,
    ) -> dict[str, Any]:
        """Open one controller content URL using its short-lived viewer cookie."""
        if not self.config.kodi_enabled:
            raise MediaRouterError("Playback requires Kodi to be configured")
        origin = self.config.receiver_content_origin
        parsed_origin = urlsplit(origin)
        parsed_content = urlsplit(content_url)
        from urllib.parse import quote
        expected_offer_path = f"/api/v1/media/offers/{quote(offer_id, safe='')}/content"
        if (
            not origin or parsed_origin.scheme not in {"http", "https"}
            or not parsed_origin.netloc or parsed_origin.username or parsed_origin.password
            or parsed_origin.path not in {"", "/"} or parsed_origin.query or parsed_origin.fragment
            or parsed_content.scheme != parsed_origin.scheme
            or parsed_content.netloc != parsed_origin.netloc
            or re.fullmatch(r"/api/v1/media/offers/[^/]+/content", parsed_content.path) is None
            or parsed_content.path != expected_offer_path
            or parsed_content.query or parsed_content.fragment
            or not ticket or not offer_id
        ):
            raise MediaRouterError("Receiver content origin is not configured safely")
        supported, target_reason = self.resolve_target(target)
        if not supported:
            return {"ok": False, "reply": target_reason, "intent": "media.play"}

        cookie = quote(f"ozma_media_content={ticket}", safe=".-_")
        file_url = f"{content_url}|Cookie={cookie}"
        # A session-bound edition change must never wake a display, start an
        # application or tear down the picture before checking its binding.
        if before_open is None:
            await self._ensure_tv_on()
            await self._ensure_kodi_ready()
            await self.close_picture()
        elif await before_open() is not True:
            raise MediaRouterError("Playback binding changed")
        try:
            await self._kodi("Player.Open", {"item": {"file": file_url}})
        except KodiRpcError as exc:
            raise MediaRouterError("Kodi rejected the granted media URL") from exc

        deadline = asyncio.get_running_loop().time() + 8.0
        expected_endpoint = (parsed_content.scheme, parsed_content.netloc, expected_offer_path)
        while asyncio.get_running_loop().time() < deadline:
            try:
                players = await self._kodi("Player.GetActivePlayers")
                for player in players:
                    if player.get("type") != "video":
                        continue
                    current = await self._kodi("Player.GetItem", {
                        "playerid": player["playerid"], "properties": ["file"],
                    })
                    observed_url = urlsplit(
                        str((current.get("item") or {}).get("file") or "").split("|", 1)[0]
                    )
                    observed_endpoint = (
                        observed_url.scheme, observed_url.netloc, observed_url.path,
                    )
                    if observed_endpoint == expected_endpoint:
                        return {
                            "ok": True,
                            "reply": "Playing the selected Ozma media offer on the lounge TV.",
                            "intent": "media.play",
                            "status": "playing",
                            "evidence": {
                                "level": "provider_readback",
                                "provider": "kodi",
                                "method": "Player.GetItem",
                                "offer_id": offer_id,
                                "player_id": player.get("playerid"),
                                "criteria": ["content_endpoint_path", "video_player"],
                            },
                        }
            except MediaRouterError:
                pass
            await asyncio.sleep(0.4)
        raise KodiCommandOutcomeUnknown(
            "Kodi did not confirm the granted content URL. Check the receiver before retrying."
        )

    # ── Jellyfin ──────────────────────────────────────────────────────────

    async def _jellyfin(self, path: str, params: dict | None = None) -> Any:
        if not self.config.jellyfin_enabled:
            raise MediaRouterError("Jellyfin is not configured")
        headers = {"Authorization": jellyfin_authorization_header(self.config.jellyfin_api_key)}
        try:
            async with httpx.AsyncClient(timeout=10.0) as client:
                r = await client.get(
                    f"{self.config.jellyfin_url}{path}", params=params, headers=headers
                )
        except httpx.HTTPError as exc:
            raise MediaRouterError(f"Jellyfin is unreachable: {exc}") from exc
        if r.status_code >= 400:
            raise MediaRouterError(f"Jellyfin HTTP {r.status_code}: {r.text[:200]}")
        return r.json()

    async def moonfin_sessions(self, device_id: str) -> list[dict]:
        """Internal input to the advisory observer. Never publish raw sessions."""
        if not isinstance(device_id, str) or not device_id.strip():
            raise ValueError('Missing Moonfin device')
        try:
            rows = await self._jellyfin('/Sessions', {'DeviceId': device_id})
        except (MediaRouterError, ValueError):
            raise MediaRouterError('Moonfin session read unavailable') from None
        if not isinstance(rows, list) or not all(isinstance(row, dict) for row in rows):
            raise MediaRouterError('Invalid Moonfin session response')
        return [row for row in rows if row.get('DeviceId') == device_id]

    async def search_jellyfin(
        self, query: str, kind: str = "auto", limit: int = 10, *, descriptions: bool = False
    ) -> list[MediaItem]:
        include = {
            "movie": "Movie",
            "series": "Series",
            "episode": "Episode",
            "auto": "Movie,Series",
        }.get(kind, "Movie,Series")
        params = {
            "searchTerm": query,
            "IncludeItemTypes": include,
            "Recursive": "true",
            "Limit": limit,
            "Fields": "ProductionYear,UserData,Overview,Tags,Genres,ProviderIds" if descriptions else "ProductionYear,UserData",
        }
        if self.config.jellyfin_user_id:
            params["UserId"] = self.config.jellyfin_user_id
        data = await self._jellyfin("/Items", params)
        return [
            MediaItem(
                id=item.get("Id", ""),
                title=item.get("Name", ""),
                year=item.get("ProductionYear"),
                kind={"Series":"series", "Episode":"episode"}.get(item.get("Type"), "movie"),
                source="jellyfin",
                raw=item,
            )
            for item in data.get("Items", [])
        ]

    async def search(self, query: str, kind: str = "auto", limit: int = 10) -> list[MediaItem]:
        """Search configured providers, retaining the historical list result."""
        return await self._search(query, kind, limit, unavailable_providers=None)

    async def search_with_status(
        self, query: str, kind: str = "auto", limit: int = 10,
    ) -> tuple[list[MediaItem], list[str]]:
        """Return partial results with provider availability evidence."""
        unavailable: list[str] = []
        items = await self._search(query, kind, limit, unavailable_providers=unavailable)
        return items, sorted(set(unavailable))

    @staticmethod
    def _with_search_status(result: dict[str, Any], unavailable: list[str]) -> dict[str, Any]:
        result["search_complete"] = not unavailable
        result["unavailable_providers"] = unavailable
        return result

    async def _search(
        self, query: str, kind: str, limit: int,
        *, unavailable_providers: list[str] | None,
    ) -> list[MediaItem]:
        query = query.strip()
        if not query:
            return []
        items: list[MediaItem] = []

        # Jellyfin is the authoritative library when configured.
        if self.config.jellyfin_enabled:
            try:
                items.extend(await self.search_jellyfin(query, kind, limit))
            except MediaRouterError:
                if unavailable_providers is not None:
                    unavailable_providers.append("jellyfin")
                log.warning("Jellyfin search failed")

        # Kodi supplements/validates; it is also the playback source.
        if self.config.kodi_enabled:
            try:
                if kind in ("auto", "movie"):
                    data = await self._kodi(
                        "VideoLibrary.GetMovies",
                        {
                            "filter": {
                                "field": "title",
                                "operator": "contains",
                                "value": query,
                            },
                            "properties": ["title", "year", "playcount", "file"],
                            "limits": {"start": 0, "end": limit},
                        },
                    )
                    for m in data.get("movies", []):
                        items.append(
                            MediaItem(
                                id=str(m["movieid"]),
                                title=m.get("title") or m.get("label", ""),
                                year=m.get("year"),
                                kind="movie",
                                source="kodi",
                                playcount=int(m.get("playcount") or 0),
                                raw=m,
                            )
                        )
                if kind in ("auto", "series", "episode"):
                    data = await self._kodi(
                        "VideoLibrary.GetTVShows",
                        {
                            "filter": {
                                "field": "title",
                                "operator": "contains",
                                "value": query,
                            },
                            "properties": ["title", "year", "playcount"],
                            "limits": {"start": 0, "end": limit},
                        },
                    )
                    for s in data.get("tvshows", []):
                        items.append(
                            MediaItem(
                                id=str(s["tvshowid"]),
                                title=s.get("title") or s.get("label", ""),
                                year=s.get("year"),
                                kind="series",
                                source="kodi",
                                playcount=int(s.get("playcount") or 0),
                                raw=s,
                            )
                        )
            except MediaRouterError:
                if unavailable_providers is not None:
                    unavailable_providers.append("kodi")
                log.warning("Kodi search failed")

        # If the exact multi-word query missed Kodi (e.g. "Dune Part Two" vs
        # "Dune: Part Two"), retry Kodi with the first significant word.
        if (
            self.config.kodi_enabled
            and not any(x.source == "kodi" for x in items)
            and " " in query
        ):
            for word in query.split():
                w = word.strip(" .,!?:;-")
                if len(w) > 2 and w.casefold() not in {"the", "and", "of", "part"}:
                    try:
                        items.extend(await self._search(
                            w, kind, limit, unavailable_providers=unavailable_providers,
                        ))
                    except MediaRouterError:
                        if unavailable_providers is not None:
                            unavailable_providers.append("kodi")
                    break

        # De-duplicate by kind + normalized title + year. Prefer the Kodi copy:
        # Kodi is currently the playback API, so its ids are the actionable ones.
        out: list[MediaItem] = []
        index: dict[tuple[str, str, int | None], list[int]] = {}
        for item in items:
            key = (item.kind, _norm(item.title), item.year)
            matching_positions = index.get(key, [])
            same_source = [position for position in matching_positions if out[position].source == item.source]
            if any(out[position].id == item.id for position in same_source):
                continue
            if same_source:
                # Same-provider rows with separate IDs can be separate editions.
                index[key].append(len(out))
            elif matching_positions:
                # Collapse a single cross-provider duplicate, retaining Kodi's
                # actionable ID. Multiple same-title items stay ambiguous.
                if len(matching_positions) == 1 and item.source == "kodi":
                    out[matching_positions[0]] = item
                    continue
                else:
                    continue
            else:
                index[key] = [len(out)]
            out.append(item)
        for item in out[:limit]:
            similarity = difflib.SequenceMatcher(
                None, _norm(query), _norm(item.title),
            ).ratio()
            item.match_evidence = {
                "basis": "normalized_title_similarity",
                "score": round(similarity, 4),
                "score_semantics": "SequenceMatcher ratio, not a calibrated probability",
            }
        return out[:limit]

    # ── Selection ─────────────────────────────────────────────────────────

    def _pick(self, query: str, items: list[MediaItem], kind: str) -> MediaItem | None:
        def selected(
            item: MediaItem, basis: str, score: float,
            *, runner_up_score: float | None = None,
        ) -> MediaItem:
            item.selection_evidence = {
                "basis": basis,
                "score": round(score, 4),
                "score_semantics": "normalized-title SequenceMatcher ratio, not a calibrated probability",
                "requested_year": year,
            }
            if runner_up_score is not None:
                item.selection_evidence["runner_up_score"] = round(runner_up_score, 4)
            return item

        if not items:
            return None
        title, year = _split_release_year(query)
        q = _norm(title)
        exact = [x for x in items if _norm(x.title) == q and (kind == "auto" or x.kind == kind)
                 and (year is None or x.year == year)]
        if exact:
            if len(exact) != 1:
                return None
            return selected(
                exact[0], "exact_title_and_year" if year is not None else "exact_title",
                1.0,
            )
        candidates = [x for x in items if kind == "auto" or x.kind == kind]
        if year is not None:
            candidates = [x for x in candidates if x.year == year]
        if not candidates:
            return None
        if len(candidates) == 1:
            only = candidates[0]
            ratio = difflib.SequenceMatcher(None, q, _norm(only.title)).ratio()
            return selected(only, "unique_fuzzy_title", ratio) if ratio >= 0.5 else None
        ranked = sorted(
            candidates,
            key=lambda x: (
                x.source == "kodi",
                difflib.SequenceMatcher(None, q, _norm(x.title)).ratio(),
                x.year or 0,
            ),
            reverse=True,
        )
        best = ranked[0]
        score = difflib.SequenceMatcher(None, q, _norm(best.title)).ratio()
        runner_up_score = difflib.SequenceMatcher(None, q, _norm(ranked[1].title)).ratio()
        return (
            selected(best, "ranked_fuzzy_title", score, runner_up_score=runner_up_score)
            if score >= 0.7 else None
        )

    async def _episodes(self, series: MediaItem) -> list[MediaItem]:
        data = await self._kodi(
            "VideoLibrary.GetEpisodes",
            {
                "tvshowid": int(series.id),
                "properties": ["title", "season", "episode", "playcount", "resume", "showtitle"],
                "limits": {"start": 0, "end": 5000},
            },
        )
        episodes = []
        for e in data.get("episodes", []):
            episodes.append(
                MediaItem(
                    id=str(e["episodeid"]),
                    title=e.get("title") or e.get("label", ""),
                    year=series.year,
                    kind="episode",
                    source="kodi",
                    playcount=int(e.get("playcount") or 0),
                    resume_position=float((e.get("resume") or {}).get("position") or 0.0),
                    show_title=e.get("showtitle") or series.title,
                    series_identity=MediaId(series.source, 'series', series.id),
                    season=int(e.get("season") or 0),
                    episode=int(e.get("episode") or 0),
                    raw=e,
                )
            )
        normal = [x for x in episodes if x.season > 0]
        if normal:
            episodes = normal
        return sorted(episodes, key=lambda x: (x.season, x.episode))

    def _next_episode(self, episodes: list[MediaItem]) -> tuple[MediaItem | None, bool]:
        if not episodes:
            return None, False
        for e in episodes:
            if e.resume_position > 0 and e.playcount == 0:
                return e, False
        for e in episodes:
            if e.playcount == 0:
                return e, False
        return episodes[0], True

    async def _play_kodi_item(self, item: MediaItem) -> bool:
        if item.source != "kodi":
            raise MediaRouterError(
                "The item was found in Jellyfin but not in Kodi; "
                "add it to the Kodi/Jellyfin library or use a Jellyfin receiver"
            )
        await self._ensure_tv_on()
        await self.close_picture()
        await self._stop_playback()
        await self._ensure_kodi_ready()

        if item.kind == "movie":
            params: dict[str, Any] = {"item": {"movieid": int(item.id)}}
        elif item.kind == "episode":
            params = {"item": {"episodeid": int(item.id)}}
        else:
            raise MediaRouterError("Only movies and episodes can be played on Kodi")

        detail = {}
        try:
            details = await self._kodi(
                "VideoLibrary.GetMovieDetails" if item.kind == "movie" else "VideoLibrary.GetEpisodeDetails",
                {
                    ("movieid" if item.kind == "movie" else "episodeid"): int(item.id),
                    "properties": ["resume", "streamdetails"] + (["genre"] if item.kind == 'movie' else []),
                },
            )
            detail = details.get("moviedetails" if item.kind == "movie" else "episodedetails", {})
            resume = float(
                (detail.get("resume") or {}).get("position")
                or 0.0
            )
        except MediaRouterError:
            resume = 0.0
        if resume > 0:
            params["options"] = {"resume": True}
        picture = await self._prepare_picture(item, detail)

        try:
            await self._kodi("Player.Open", params)
        except KodiCommandOutcomeUnknown:
            # Do not replay a possibly applied open; exact-item readback below
            # can reconcile the lost reply without starting playback twice.
            pass
        except KodiRpcError:
            if "options" in params:
                await self._kodi("Player.Open", {"item": params["item"]})
            else:
                raise
        item.playback_evidence = await self._wait_for_playback(item)
        if picture is not None and isinstance(item.playback_evidence,dict):
            evidence = item.playback_evidence['picture'] = {'plan':picture, 'status':'advisory'}
            if picture['settings'] and self._picture_session is not None:
                try:
                    evidence['result'] = await self._picture_session.start(picture)
                    evidence['status'] = 'evaluated'
                    self._picture_monitor = asyncio.create_task(self._watch_picture(
                        item.playback_evidence['player_id'], str(item.id), item.kind))
                except Exception:
                    # Never turn successful Player.Open into a retry of the video.
                    evidence['status'] = 'unavailable'
                    log.warning('Picture adjustment unavailable; retaining playback')
        return resume > 0

    # ── Public API ────────────────────────────────────────────────────────

    def resolve_target(self, target: str | None) -> tuple[bool, str]:
        t = (target or "").casefold().strip()
        if not t:
            return True, self.config.default_target
        if any(w in t for w in UNSUPPORTED_ROOM_WORDS):
            return False, f"I can only start video on the lounge TV/Kodi right now; not on the {target}."
        if any(w in t for w in TV_WORDS):
            return True, "lounge"
        return False, f"I don't know how to play video on '{target}' yet."

    async def play(
        self,
        query: str,
        kind: str = "auto",
        target: str | None = None,
        profile: str | None = None,
        mode: str = "play",
    ) -> dict[str, Any]:
        if not self.config.kodi_enabled:
            raise MediaRouterError("Playback requires Kodi to be configured")
        if any(w in query.casefold() for w in MUSIC_WORDS):
            raise MediaRouterError("Music playback is owned by Music Assistant; this router handles video")

        supported, target_reason = self.resolve_target(target)
        if not supported:
            return {"ok": False, "reply": target_reason, "intent": "media.play"}

        if kind in ("episode", "series"):
            search_kind = "series"
        elif kind == "movie":
            search_kind = "movie"
        else:
            search_kind = "auto"
        search_query, release_year = _split_release_year(query)
        items, unavailable = await self.search_with_status(search_query, kind=search_kind)
        with_search_status = lambda result: self._with_search_status(result, unavailable)
        exact_title = _norm(search_query)
        ambiguous_movies = [x for x in items if x.kind == "movie" and _norm(x.title) == exact_title
                            and (release_year is None or x.year == release_year)]
        ambiguous_series = [x for x in items if x.kind == "series" and _norm(x.title) == exact_title
                            and (release_year is None or x.year == release_year)]
        if kind == "auto" and ambiguous_movies and ambiguous_series:
            return with_search_status({
                "ok": False,
                "reply": f"I found both a movie and a show called {search_query}. Which one do you mean?",
                "intent": "media.play",
                "ambiguous": True,
                "candidates": [item.to_dict() for item in (*ambiguous_movies, *ambiguous_series)],
            })
        if len(ambiguous_movies) > 1 or len(ambiguous_series) > 1:
            if len(ambiguous_movies) > 1 and len({x.year for x in ambiguous_movies}) > 1:
                reply = f"I found more than one movie called {search_query}. Which release year do you mean?"
            else:
                reply = f"I found more than one match for {search_query}. Please specify the movie or show."
            return with_search_status({
                "ok": False, "reply": reply, "intent": "media.play", "ambiguous": True,
                "candidates": [item.to_dict() for item in (*ambiguous_movies, *ambiguous_series)],
            })
        # Prefer a series when the query looks like a series or the user asks for next.
        movie = self._pick(query, items, "movie")
        series = self._pick(query, items, "series")
        prefer_series = bool(series) and (
            kind in ("series", "episode")
            or mode == "next"
            or not movie
            or _norm(series.title) == _norm(query) and (not movie or _norm(movie.title) != _norm(query))
        )

        if prefer_series and series:
            episodes = await self._episodes(series)
            episode, restart = self._next_episode(episodes)
            if not episode:
                return with_search_status({
                    "ok": False,
                    "reply": f"I couldn't find any episodes for {series.title}.",
                    "intent": "media.play",
                })
            episode.selection_evidence = {
                "basis": (
                    "resume_unwatched_episode" if episode.resume_position > 0 and episode.playcount == 0
                    else "first_unwatched_episode" if not restart
                    else "first_episode_replay_all_watched"
                ),
                "series_provider": series.source,
                "series_provider_item_id": series.id,
                "episode_id": episode.id,
                "season": episode.season,
                "episode_number": episode.episode,
                "resume_position_seconds": episode.resume_position,
                "playcount": episode.playcount,
            }
            resumed = await self._play_kodi_item(episode)
            if restart:
                reply = (
                    f"Every {series.title} episode is marked watched; starting from "
                    f"S{episode.season:02d}E{episode.episode:02d} on the lounge TV."
                )
            else:
                reply = (
                    f"{'Resuming' if resumed else 'Playing'} {series.title} "
                    f"S{episode.season:02d}E{episode.episode:02d} — {episode.title} "
                    f"on the lounge TV."
                )
            return with_search_status({
                "ok": True,
                "reply": reply,
                "intent": "media.play",
                "item": episode.to_dict(),
                "series": series.to_dict(),
                "resumed": resumed,
            })

        movie = movie or self._pick(query, items, "movie")
        if not movie:
            if unavailable:
                return with_search_status({
                    "ok": False,
                    "reply": "I couldn't complete the library search because a media provider is unavailable. Check provider health and try again.",
                    "intent": "media.play",
                    "status": "search_incomplete",
                })
            return with_search_status({
                "ok": False,
                "reply": f"I couldn't find a movie or show called '{query}' in the library.",
                "intent": "media.play",
            })
        resumed = await self._play_kodi_item(movie)
        title = f"{movie.title} ({movie.year})" if movie.year else movie.title
        return with_search_status({
            "ok": True,
            "reply": f"{'Resuming' if resumed else 'Playing'} {title} on the lounge TV.",
            "intent": "media.play",
            "item": movie.to_dict(),
            "resumed": resumed,
        })

    @staticmethod
    def _seconds_from_kodi_time(value: Any) -> float | None:
        if not isinstance(value, dict):
            return None
        parts = [value.get("hours", 0), value.get("minutes", 0), value.get("seconds", 0)]
        if any(isinstance(part, bool) or not isinstance(part, (int, float)) for part in parts):
            return None
        milliseconds = value.get("milliseconds", 0)
        if isinstance(milliseconds, bool) or not isinstance(milliseconds, (int, float)):
            return None
        return float(parts[0]) * 3600 + float(parts[1]) * 60 + float(parts[2]) + float(milliseconds) / 1000

    async def set_audio_stream(self, player: int, stream: int) -> None:
        """Send once. The caller must independently observe the selected track."""
        if any(type(n) is not int or n < 0 for n in (player, stream)):
            raise MediaRouterError("Invalid audio binding")
        await self._kodi('Player.SetAudioStream', {'playerid': player, 'stream': stream})

    async def set_subtitle(self, player: int, stream: int | None) -> None:
        """None disables subtitles. Acknowledgement alone cannot confirm state."""
        if type(player) is not int or player < 0 or (stream is not None and (type(stream) is not int or stream < 0)):
            raise MediaRouterError("Invalid subtitle binding")
        await self._kodi('Player.SetSubtitle', {'playerid': player, 'subtitle': 'off' if stream is None else stream,
                                               'enable': stream is not None})

    async def control(
        self,
        action: str,
        *,
        target: str | None = None,
        position_seconds: int | None = None,
        offer_id: str | None = None,
        expected_content_url: str | None = None,
        before_seek=None,
    ) -> dict[str, Any]:
        """Control one active Kodi video player and confirm the resulting state."""
        if not self.config.kodi_enabled:
            raise MediaRouterError("Kodi is not configured")
        if action not in {"pause", "resume", "seek", "stop"}:
            raise MediaRouterError("Kodi control action is unsupported")
        if action == "seek":
            if (
                isinstance(position_seconds, bool)
                or not isinstance(position_seconds, int)
                or position_seconds < 0
            ):
                raise MediaRouterError("Seek position must be a non-negative whole number of seconds")
        elif position_seconds is not None:
            raise MediaRouterError("Seek position is only valid for the seek action")

        supported, target_reason = self.resolve_target(target)
        if not supported:
            return {"ok": False, "status": "unsupported_target", "reply": target_reason}

        players = await self._kodi("Player.GetActivePlayers")
        video_players = [player for player in players if player.get("type") == "video"]
        if not video_players:
            await self.close_picture()
            return {"ok": False, "status": "no_active_video", "action": action}
        if len(video_players) != 1:
            return {"ok": False, "status": "ambiguous_active_video", "action": action}
        player_id = video_players[0].get("playerid")
        if isinstance(player_id, bool) or not isinstance(player_id, int):
            raise MediaRouterError("Kodi active player identity is malformed")

        item_result = await self._kodi(
            "Player.GetItem", {
                "playerid": player_id, "properties": ["title", "file"],
            },
        )
        item = item_result.get("item") if isinstance(item_result, dict) else None
        if not isinstance(item, dict):
            raise MediaRouterError("Kodi active video item identity is unavailable")
        if expected_content_url is not None:
            expected = urlsplit(expected_content_url)
            observed = urlsplit(str(item.get("file") or "").split("|", 1)[0])
            if (
                not offer_id or expected.query or expected.fragment
                or (observed.scheme, observed.netloc, observed.path)
                != (expected.scheme, expected.netloc, expected.path)
            ):
                raise MediaRouterError("Active Kodi video does not match the granted offer")
        elif item.get("type") not in {"movie", "episode"}:
            raise MediaRouterError("Kodi active video item identity is unavailable")
        media_type = item.get("type") if item.get("type") in {"movie", "episode"} else "granted_offer"
        initial = await self._kodi(
            "Player.GetProperties", {"playerid": player_id, "properties": ["time", "totaltime", "speed"]},
        )
        initial_position = self._seconds_from_kodi_time(initial.get("time"))
        total = self._seconds_from_kodi_time(initial.get("totaltime"))
        speed = initial.get("speed")

        effect_outcome_unknown = False
        if action == "seek":
            if total is not None and position_seconds is not None and position_seconds > total:
                raise MediaRouterError("Seek position exceeds the active item's duration")
            assert position_seconds is not None
            if before_seek is not None and await before_seek(player_id) is not True:
                raise MediaRouterError("Seek binding changed")
            try:
                await self._kodi(
                    "Player.Seek", {
                        "playerid": player_id,
                        "value": {"time": {
                            "hours": position_seconds // 3600,
                            "minutes": (position_seconds % 3600) // 60,
                            "seconds": position_seconds % 60,
                        }},
                    },
                )
            except KodiCommandOutcomeUnknown:
                effect_outcome_unknown = True
        elif action in {"pause", "resume"}:
            should_pause = action == "pause"
            is_paused = speed == 0
            if should_pause != is_paused:
                try:
                    await self._kodi(
                        "Player.PlayPause", {"playerid": player_id, "play": not should_pause},
                    )
                except KodiCommandOutcomeUnknown:
                    effect_outcome_unknown = True
        else:
            try:
                await self._kodi("Player.Stop", {"playerid": player_id})
            except KodiCommandOutcomeUnknown:
                effect_outcome_unknown = True

        deadline = asyncio.get_running_loop().time() + 4.0
        if action == "stop":
            while asyncio.get_running_loop().time() < deadline:
                try:
                    active = await self._kodi("Player.GetActivePlayers")
                except MediaRouterError:
                    raise KodiCommandOutcomeUnknown(
                        "Kodi may have stopped playback, but active-player readback failed; check before retrying."
                    ) from None
                if not active:
                    await self.close_picture()
                    return {
                        "ok": True, "status": "stopped", "action": action,
                        "evidence": {
                            "level": "provider_readback", "provider": "kodi",
                            "method": "Player.GetActivePlayers", "active_players": 0,
                            "provider_item_id": str(item.get("id", "")),
                            "media_type": media_type,
                            **({"offer_id": offer_id} if offer_id else {}),
                        },
                    }
                if effect_outcome_unknown:
                    raise KodiCommandOutcomeUnknown(
                        "Kodi may have stopped playback, but it remains active; check before retrying."
                    )
                await asyncio.sleep(0.25)
        else:
            while asyncio.get_running_loop().time() < deadline:
                try:
                    observed = await self._kodi(
                        "Player.GetProperties",
                        {"playerid": player_id, "properties": ["time", "totaltime", "speed"]},
                    )
                except MediaRouterError:
                    raise KodiCommandOutcomeUnknown(
                        f"Kodi may have applied {action}, but player readback failed; check before retrying."
                    ) from None
                observed_position = self._seconds_from_kodi_time(observed.get("time"))
                observed_speed = observed.get("speed")
                matches = (
                    observed_speed == 0 if action == "pause" else
                    observed_speed > 0 if action == "resume" and isinstance(observed_speed, (int, float)) else
                    observed_position is not None and position_seconds is not None
                    and abs(observed_position - position_seconds) <= 2.0
                )
                if matches:
                    return {
                        "ok": True, "status": "confirmed", "action": action,
                        "evidence": {
                            "level": "provider_readback", "provider": "kodi",
                            "method": "Player.GetProperties",
                            "provider_item_id": str(item.get("id", "")),
                            "media_type": media_type,
                            **({"offer_id": offer_id} if offer_id else {}),
                            "position_seconds": observed_position,
                            "speed": observed_speed,
                            "previous_position_seconds": initial_position,
                        },
                    }
                if effect_outcome_unknown:
                    raise KodiCommandOutcomeUnknown(
                        f"Kodi may have applied {action}, but one state readback did not confirm it; check before retrying."
                    )
                await asyncio.sleep(0.25)
        raise KodiCommandOutcomeUnknown(
            f"Kodi did not confirm {action}; check the active player before retrying."
        )

    async def health(self) -> dict[str, Any]:
        result: dict[str, Any] = {
            "enabled": self.config.enabled,
            "kodi_enabled": self.config.kodi_enabled,
            "jellyfin_enabled": self.config.jellyfin_enabled,
            "kodi": {"ok": None},
            "jellyfin": {"ok": None},
        }
        if self.config.kodi_enabled:
            try:
                await self._kodi("Application.GetProperties", {"properties": ["volume"]})
                result["kodi"] = {"ok": True, "url": self.config.kodi_url}
            except MediaRouterError as exc:
                result["kodi"] = {"ok": False, "error": str(exc), "url": self.config.kodi_url}
        if self.config.jellyfin_enabled:
            try:
                await self._jellyfin("/System/Info")
                result["jellyfin"] = {"ok": True, "url": self.config.jellyfin_url}
            except MediaRouterError as exc:
                result["jellyfin"] = {"ok": False, "error": str(exc), "url": self.config.jellyfin_url}
        return result
