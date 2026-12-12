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

import httpx

log = logging.getLogger("ozma.media_router")

UNSUPPORTED_ROOM_WORDS = (
    "office", "bedroom", "kitchen", "study", "shed", "workshop",
    "bathroom", "ensuite", "hallway", "laundry",
)
TV_WORDS = ("tv", "television", "telly", "lounge", "living room", "living", "kodi", "here")
MUSIC_WORDS = ("spotify", "music", "song", "album", "playlist", "radio", "podcast")


def _norm(text: str) -> str:
    text = text.casefold().strip()
    text = re.sub(r"^(the|a|an)\s+", "", text)
    text = re.sub(r"[^\w\s]", " ", text)
    return re.sub(r"\s+", " ", text).strip()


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

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "title": self.title,
            "year": self.year,
            "kind": self.kind,
            "source": self.source,
            "show_title": self.show_title or None,
            "season": self.season or None,
            "episode": self.episode or None,
        }


class MediaRouterError(RuntimeError):
    pass


class MediaRouter:
    def __init__(self, config: MediaRouterConfig) -> None:
        self.config = config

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
            raise MediaRouterError(f"Kodi is unreachable: {exc}") from exc
        if r.status_code == 401:
            raise MediaRouterError("Kodi rejected the configured credentials")
        if r.status_code >= 400:
            raise MediaRouterError(f"Kodi HTTP {r.status_code}")
        data = r.json()
        if "error" in data:
            raise MediaRouterError(str(data["error"].get("message", data["error"])))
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
                    await client.post(
                        f"{self.config.ha_url}/api/services/media_player/turn_on",
                        headers=headers,
                        json={"entity_id": self.config.tv_entity},
                    )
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

    async def _wait_for_playback(self, timeout: float = 5.0) -> None:
        deadline = asyncio.get_running_loop().time() + timeout
        while asyncio.get_running_loop().time() < deadline:
            players = await self._kodi("Player.GetActivePlayers")
            if players:
                return
            await asyncio.sleep(0.5)
        raise MediaRouterError(
            "Kodi accepted the command but no player started; check that the "
            "TV is on, no dialog is open, or a Jellyfin playback error is showing"
        )

    # ── Jellyfin ──────────────────────────────────────────────────────────

    async def _jellyfin(self, path: str, params: dict | None = None) -> Any:
        if not self.config.jellyfin_enabled:
            raise MediaRouterError("Jellyfin is not configured")
        headers = {"Authorization": f'MediaBrowser Token="{self.config.jellyfin_api_key}"'}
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
                kind="series" if item.get("Type") == "Series" else "movie",
                source="jellyfin",
                raw=item,
            )
            for item in data.get("Items", [])
        ]

    async def search(self, query: str, kind: str = "auto", limit: int = 10) -> list[MediaItem]:
        query = query.strip()
        if not query:
            return []
        items: list[MediaItem] = []

        # Jellyfin is the authoritative library when configured.
        if self.config.jellyfin_enabled:
            try:
                items.extend(await self.search_jellyfin(query, kind, limit))
            except MediaRouterError as exc:
                log.warning("Jellyfin search failed: %s", exc)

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
            except MediaRouterError as exc:
                log.warning("Kodi search failed: %s", exc)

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
                        items.extend(await self.search(w, kind=kind, limit=limit))
                    except MediaRouterError:
                        pass
                    break

        # De-duplicate by kind + normalized title + year. Prefer the Kodi copy:
        # Kodi is currently the playback API, so its ids are the actionable ones.
        out: list[MediaItem] = []
        index: dict[tuple[str, str, int | None], int] = {}
        for item in items:
            key = (item.kind, _norm(item.title), item.year)
            if key in index:
                if item.source == "kodi" and out[index[key]].source != "kodi":
                    out[index[key]] = item
                continue
            index[key] = len(out)
            out.append(item)
        return out[:limit]

    # ── Selection ─────────────────────────────────────────────────────────

    def _pick(self, query: str, items: list[MediaItem], kind: str) -> MediaItem | None:
        if not items:
            return None
        q = _norm(query)
        exact = [x for x in items if _norm(x.title) == q and (kind == "auto" or x.kind == kind)]
        if exact:
            return max(exact, key=lambda x: (x.source == "kodi", x.year or 0))
        candidates = [x for x in items if kind == "auto" or x.kind == kind]
        if not candidates:
            return None
        if len(candidates) == 1:
            only = candidates[0]
            ratio = difflib.SequenceMatcher(None, q, _norm(only.title)).ratio()
            return only if ratio >= 0.5 else None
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
        return best if difflib.SequenceMatcher(None, q, _norm(best.title)).ratio() >= 0.7 else None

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
        await self._stop_playback()
        await self._ensure_kodi_ready()

        if item.kind == "movie":
            params: dict[str, Any] = {"item": {"movieid": int(item.id)}}
        elif item.kind == "episode":
            params = {"item": {"episodeid": int(item.id)}}
        else:
            raise MediaRouterError("Only movies and episodes can be played on Kodi")

        try:
            details = await self._kodi(
                "VideoLibrary.GetMovieDetails" if item.kind == "movie" else "VideoLibrary.GetEpisodeDetails",
                {
                    ("movieid" if item.kind == "movie" else "episodeid"): int(item.id),
                    "properties": ["resume"],
                },
            )
            resume = float(
                (details.get("moviedetails" if item.kind == "movie" else "episodedetails", {}).get("resume") or {}).get("position")
                or 0.0
            )
        except MediaRouterError:
            resume = 0.0
        if resume > 0:
            params["options"] = {"resume": True}

        try:
            await self._kodi("Player.Open", params)
        except MediaRouterError:
            if "options" in params:
                await self._kodi("Player.Open", {"item": params["item"]})
            else:
                raise
        await self._wait_for_playback()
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
        items = await self.search(query, kind=search_kind)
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
                return {
                    "ok": False,
                    "reply": f"I couldn't find any episodes for {series.title}.",
                    "intent": "media.play",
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
            return {
                "ok": True,
                "reply": reply,
                "intent": "media.play",
                "item": episode.to_dict(),
                "series": series.to_dict(),
                "resumed": resumed,
            }

        movie = movie or self._pick(query, items, "movie")
        if not movie:
            return {
                "ok": False,
                "reply": f"I couldn't find a movie or show called '{query}' in the library.",
                "intent": "media.play",
            }
        resumed = await self._play_kodi_item(movie)
        title = f"{movie.title} ({movie.year})" if movie.year else movie.title
        return {
            "ok": True,
            "reply": f"{'Resuming' if resumed else 'Playing'} {title} on the lounge TV.",
            "intent": "media.play",
            "item": movie.to_dict(),
            "resumed": resumed,
        }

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
