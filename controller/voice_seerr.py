"""Seerr movie search and request operations."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
import re
from urllib.parse import quote

import httpx
from yarl import URL

from .media_router import _norm


class SeerrError(RuntimeError):
    """A failure safe to report to the local operator."""


@dataclass(frozen=True)
class Movie:
    id: int
    title: str
    year: str

    @property
    def label(self) -> str:
        return f"{self.title} ({self.year})" if self.year else self.title


class Seerr:
    def __init__(self, origin: str, key: str, user_id: int) -> None:
        url = URL(origin)
        if (
            url.scheme not in {"http", "https"} or not url.host or url.user is not None
            or url.query_string or url.fragment or url.path != "/"
            or (url.scheme == "http" and url.host not in {"localhost", "127.0.0.1", "::1"})
            or not re.fullmatch(r"[!-~]+", key) or user_id < 1
        ):
            raise SeerrError("Seerr configuration is invalid.")
        self.origin = str(url).rstrip("/")
        self.headers = {"X-Api-Key": key}
        self.user_id = user_id

    async def call(self, method: str, path: str, **kwargs) -> dict:
        try:
            async with httpx.AsyncClient(timeout=10, headers=self.headers, trust_env=False) as client:
                response = await client.request(method, f"{self.origin}/api/v1{path}", **kwargs)
                response.raise_for_status()
                data = response.json()
                if not isinstance(data, dict):
                    raise ValueError
                return data
        except (httpx.HTTPError, ValueError):
            if method == "POST":
                raise SeerrError("I couldn't confirm that Seerr accepted the request. Check Seerr before retrying.") from None
            raise SeerrError("I couldn't read Seerr right now.") from None

    async def find(self, query: str) -> list[Movie]:
        title, year = split_title(query)
        result = await self.call("GET", f"/search?query={quote(title, safe='')}")
        movies = {}
        for item in result.get("results", []):
            if item.get("mediaType") != "movie" or not isinstance(item.get("id"), int):
                continue
            name = item.get("title") or ""
            release = (item.get("releaseDate") or "")[:4]
            if _norm(name) == _norm(title) and (not year or release == year):
                movies[item["id"]] = Movie(item["id"], name, release)
        return list(movies.values())

    async def requested_movies(self, after_id: int) -> tuple[int, list[tuple[int, Movie, float]]]:
        """Bounded feed of this user's admitted regular movie requests."""
        cursor = 0
        newest = after_id
        movies = []
        while cursor < 500:
            page = await self.call("GET", f"/request?take=50&skip={cursor}&sort=added")
            entries = page.get("results", [])
            if not entries:
                break
            for entry in entries:
                identity = entry.get("id")
                if type(identity) is int:
                    newest = max(newest, identity)
                media = entry.get("media") or {}
                if (
                    type(identity) is not int or identity <= after_id or entry.get("type") != "movie"
                    or entry.get("is4k") or (entry.get("requestedBy") or {}).get("id") != self.user_id
                    or type(media.get("tmdbId")) is not int or entry.get("status") not in {1, 2}
                ):
                    continue
                found = await self.call("GET", f"/movie/{media['tmdbId']}")
                if title := found.get("title"):
                    try:
                        created = datetime.fromisoformat(entry["createdAt"])
                        if created.tzinfo is None:
                            raise ValueError
                    except (TypeError, KeyError, ValueError):
                        continue  # No trusted time origin for delayed playback.
                    movie = Movie(media["tmdbId"], title, (found.get("releaseDate") or "")[:4])
                    movies.append((identity, movie, created.timestamp()))
            if len(entries) < 50 or any(type(entry.get("id")) is int and entry["id"] <= after_id for entry in entries):
                break
            cursor += 50
        else:
            raise SeerrError("The Seerr request feed exceeded its lookback limit.")
        return newest, sorted(movies, key=lambda item: item[0])

    async def newest_request_id(self) -> int:
        data = await self.call("GET", "/request?take=1&skip=0&sort=added")
        return max((item["id"] for item in data.get("results", []) if type(item.get("id")) is int), default=0)

    async def status(self, movie: Movie) -> tuple[int | None, bool]:
        data = await self.call("GET", f"/movie/{movie.id}")
        info = data.get("mediaInfo") or {}
        # Already available, partially available, processing, pending, or a
        # non-declined regular-quality request are reasons to avoid a new POST.
        existing = info.get("status") in {2, 3, 4, 5} or any(
            not request.get("is4k") and request.get("status") in {1, 2}
            for request in info.get("requests") or []
        )
        return info.get("status"), existing

    async def request(self, movie: Movie) -> str:
        _, existing = await self.status(movie)
        if existing:
            return "Seerr already has this movie or a request for it. I'll watch for it in Jellyfin."
        await self.call("POST", "/request", json={
            "mediaType": "movie", "mediaId": movie.id, "userId": self.user_id, "is4k": False,
        })
        return f"I requested {movie.label} in Seerr. I'll let you know when Jellyfin has it."


async def download_status(origin: str, key: str, tmdb_id: int) -> tuple[str, str] | None:
    """Return a decision-relevant Radarr queue observation, never a playable ETA."""
    try:
        url = URL(origin)
        if (
            url.scheme not in {"http", "https"} or not url.host or url.user is not None
            or url.query_string or url.fragment or url.path != "/"
            or (url.scheme == "http" and url.host not in {"localhost", "127.0.0.1", "::1"})
            or not re.fullmatch(r"[!-~]+", key)
        ):
            return None
        async with httpx.AsyncClient(timeout=5, headers={"X-Api-Key": key}, trust_env=False) as client:
            response = await client.get(
                str(url.with_path("/api/v3/queue")), params={"includeMovie": "true", "pageSize": 100},
            )
            response.raise_for_status()
            for record in response.json().get("records", []):
                if (record.get("movie") or {}).get("tmdbId") != tmdb_id:
                    continue
                if str(record.get("trackedDownloadState", "")).casefold() in {"importfailed", "failedpending", "failed"}:
                    return "blocked", "The download needs attention before it can be added to Jellyfin."
                if str(record.get("status", "")).casefold() != "downloading":
                    continue
                match = re.fullmatch(r"(?:(\d+)\.)?(\d+):(\d{2}):(\d{2})", str(record.get("timeleft", "")))
                if match:
                    days, hours, minutes, seconds = (int(value or 0) for value in match.groups())
                    remaining = days * 86400 + hours * 3600 + minutes * 60 + seconds
                    if remaining:
                        bucket = max(1, (remaining + 299) // 300) * 5
                        return f"eta:{bucket}", f"Radarr estimates the download will finish in about {bucket} minutes, plus time for Jellyfin to add it."
                return "downloading", "The download has started. I don't have a reliable estimate yet."
    except (httpx.HTTPError, AttributeError, TypeError, ValueError):
        return None
    return None

def split_title(query: str) -> tuple[str, str]:
    match = re.fullmatch(r"(.+?)\s+(?:((?:19|20)\d{2})|\(((?:19|20)\d{2})\))", query)
    return (match[1], match[2] or match[3]) if match else (query, "")


