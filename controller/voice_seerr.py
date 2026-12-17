"""Seerr movie search and request operations."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
import re
from urllib.parse import quote

import httpx
from yarl import URL

from .media_router import _norm


RADARR_QUEUE_PAGE_SIZE = 100
RADARR_QUEUE_MAX_PAGES = 5


class SeerrError(RuntimeError):
    """A failure safe to report to the local operator."""


class SeerrRequestRejected(SeerrError):
    """Seerr returned a response that definitively rejected the request."""


@dataclass(frozen=True)
class Movie:
    id: int
    title: str
    year: str

    @property
    def label(self) -> str:
        return f"{self.title} ({self.year})" if self.year else self.title


class Seerr:
    def __init__(
        self, origin: str, key: str, user_id: int, *,
        request_server_id: int | None = None,
        request_profile_id: int | None = None,
        request_root_folder: str | None = None,
    ) -> None:
        url = URL(origin)
        if (
            url.scheme not in {"http", "https"} or not url.host or url.user is not None
            or url.query_string or url.fragment or url.path != "/"
            or (url.scheme == "http" and url.host not in {"localhost", "127.0.0.1", "::1"})
            or not re.fullmatch(r"[!-~]+", key) or user_id < 1
        ):
            raise SeerrError("Seerr configuration is invalid.")
        request_target = (request_server_id, request_profile_id, request_root_folder)
        if any(value is not None for value in request_target):
            if (
                isinstance(request_server_id, bool) or not isinstance(request_server_id, int)
                or request_server_id < 0
                or isinstance(request_profile_id, bool) or not isinstance(request_profile_id, int)
                or request_profile_id < 1
                or not isinstance(request_root_folder, str)
                or not request_root_folder.startswith("/")
                or request_root_folder == "/"
                or "\\" in request_root_folder
                or ".." in request_root_folder.split("/")
                or "\x00" in request_root_folder
            ):
                raise SeerrError("Seerr request target must bind a server, profile, and safe absolute library root.")
        self.request_server_id = request_server_id
        self.request_profile_id = request_profile_id
        self.request_root_folder = request_root_folder
        self.origin = str(url).rstrip("/")
        self.headers = {"X-Api-Key": key}
        self.user_id = user_id
        self.last_request_id: str | None = None

    async def call(self, method: str, path: str, **kwargs) -> dict:
        try:
            async with httpx.AsyncClient(timeout=10, headers=self.headers, trust_env=False) as client:
                response = await client.request(method, f"{self.origin}/api/v1{path}", **kwargs)
                response.raise_for_status()
                data = response.json()
                if not isinstance(data, dict):
                    raise ValueError
                return data
        except httpx.HTTPStatusError as exc:
            status = exc.response.status_code
            # Only explicit validation/auth/not-found responses prove rejection.
            # Timeouts, conflicts, rate limits, and server errors can race with
            # request creation and must remain unresolved for reconciliation.
            if method == "POST" and status in {400, 401, 403, 404, 422}:
                raise SeerrRequestRejected(
                    f"Seerr rejected the request (HTTP {status}); it was not accepted."
                ) from None
            if method == "POST":
                raise SeerrError(
                    "I couldn't confirm that Seerr accepted the request. Check Seerr before retrying."
                ) from None
            raise SeerrError("I couldn't read Seerr right now.") from None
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

    async def requested_movies(self, after_id: int | None) -> tuple[int, list[tuple[int, Movie, float]]]:
        """Bootstrap or read a bounded feed of this user's eligible movie requests."""
        if after_id is None:
            page = await self.call("GET", "/request?take=1&skip=0&sort=added")
            entries = page.get("results", [])
            if not isinstance(entries, list):
                raise SeerrError("I couldn't read Seerr right now.")
            newest = max(
                (entry["id"] for entry in entries
                 if isinstance(entry, dict) and type(entry.get("id")) is int),
                default=0,
            )
            return newest, []
        if type(after_id) is not int or after_id < 0:
            raise SeerrError("I couldn't read Seerr right now.")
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

    async def status(self, movie: Movie) -> tuple[int | None, bool]:
        data = await self.call("GET", f"/movie/{movie.id}")
        raw_info = data.get("mediaInfo")
        if raw_info is None:
            info = {}
        elif isinstance(raw_info, dict):
            info = raw_info
        else:
            raise SeerrError("I couldn't read Seerr right now.")
        status = info.get("status")
        if status is not None and (type(status) is not int or status not in {1, 2, 3, 4, 5}):
            raise SeerrError("I couldn't read Seerr right now.")
        raw_requests = info.get("requests", [])
        if not isinstance(raw_requests, list) or any(
            not isinstance(request, dict) for request in raw_requests
        ):
            raise SeerrError("I couldn't read Seerr right now.")
        if any(
            type(request.get("is4k")) is not bool
            or type(request.get("status")) is not int
            or request["status"] not in {1, 2, 3, 4}
            for request in raw_requests
        ):
            raise SeerrError("I couldn't read Seerr right now.")
        matching_ids: list[int | str] = []
        for request in raw_requests:
            if (
                request.get("is4k") is not False or request.get("status") not in {1, 2}
                or not isinstance(request.get("requestedBy"), dict)
                or request["requestedBy"].get("id") != self.user_id
            ):
                continue
            identity = request.get("id")
            if type(identity) is int and identity >= 0:
                matching_ids.append(identity)
            elif isinstance(identity, str) and identity.strip() and len(identity) <= 128:
                matching_ids.append(identity)
        if matching_ids:
            selected_id = (
                max(matching_ids) if all(type(value) is int for value in matching_ids)
                else matching_ids[-1]
            )
            self.last_request_id = str(selected_id)
        # Already available, partially available, processing, pending, or a
        # non-declined regular-quality request are reasons to avoid a new POST.
        existing = status in {2, 3, 4, 5} or any(
            not request.get("is4k") and request.get("status") in {1, 2}
            for request in raw_requests
        )
        return status, existing

    async def request(self, movie: Movie) -> str:
        _, existing = await self.status(movie)
        if existing:
            return "Seerr already has this movie or a request for it. I'll watch for it in Jellyfin."
        payload = {
            "mediaType": "movie", "mediaId": movie.id, "userId": self.user_id, "is4k": False,
        }
        if self.request_server_id is not None:
            payload.update({
                "serverId": self.request_server_id,
                "profileId": self.request_profile_id,
                "rootFolder": self.request_root_folder,
            })
        try:
            result = await self.call("POST", "/request", json=payload)
            request_id = result.get("id")
            if type(request_id) is int and request_id >= 0:
                self.last_request_id = str(request_id)
            elif isinstance(request_id, str) and request_id.strip() and len(request_id) <= 128:
                self.last_request_id = request_id
        except SeerrRequestRejected:
            raise
        except SeerrError as uncertain:
            # A timeout or 5xx can occur after Seerr accepted the write. Read
            # the movie state once; never replay the POST when that read is
            # missing, ambiguous, or unavailable.
            try:
                _, now_exists = await self.status(movie)
            except SeerrError:
                raise uncertain
            if now_exists:
                return "Seerr now reports this movie as requested or available. I won't submit it again."
            raise uncertain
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
            records_seen = 0
            total_records: int | None = None
            complete = False
            for page in range(1, RADARR_QUEUE_MAX_PAGES + 1):
                response = await client.get(
                    str(url.with_path("/api/v3/queue")),
                    params={
                        "includeMovie": "true", "pageSize": RADARR_QUEUE_PAGE_SIZE,
                        "page": page,
                    },
                )
                response.raise_for_status()
                body = response.json()
                records = body.get("records")
                if not isinstance(records, list) or any(not isinstance(item, dict) for item in records):
                    return None
                page_total = body.get("totalRecords")
                if page_total is not None:
                    if type(page_total) is not int or page_total < 0:
                        return None
                    if total_records is not None and page_total != total_records:
                        # A changing queue cannot establish absence from this read.
                        return "incomplete", "Radarr's queue changed during a paginated read; absence is not established."
                    total_records = page_total
                records_seen += len(records)
                for record in records:
                    if (record.get("movie") or {}).get("tmdbId") != tmdb_id:
                        continue
                    if str(record.get("trackedDownloadState", "")).casefold() in {"importfailed", "failedpending", "failed"}:
                        return "blocked", "The download needs attention before it can be added to Jellyfin."
                    if str(record.get("status", "")).casefold() != "downloading":
                        return "queued", "Radarr still lists the matching movie, but has no current download estimate."
                    match = re.fullmatch(r"(?:(\d+)\.)?(\d+):(\d{2}):(\d{2})", str(record.get("timeleft", "")))
                    if match:
                        days, hours, minutes, seconds = (int(value or 0) for value in match.groups())
                        remaining = days * 86400 + hours * 3600 + minutes * 60 + seconds
                        if remaining:
                            bucket = max(1, (remaining + 299) // 300) * 5
                            return f"eta:{bucket}", f"Radarr estimates the download will finish in about {bucket} minutes, plus time for Jellyfin to add it."
                    return "downloading", "The download has started. I don't have a reliable estimate yet."

                if total_records is not None:
                    if records_seen == total_records:
                        complete = True
                        break
                    if records_seen > total_records or len(records) < RADARR_QUEUE_PAGE_SIZE:
                        break
                elif len(records) < RADARR_QUEUE_PAGE_SIZE:
                    complete = True
                    break
            if not complete:
                return "incomplete", "Radarr returned a partial queue read; absence is not established."
            return "not_found", "A complete Radarr queue read did not contain this movie."
    except (httpx.HTTPError, AttributeError, TypeError, ValueError):
        return None

def split_title(query: str) -> tuple[str, str]:
    match = re.fullmatch(r"(.+?)\s+(?:((?:19|20)\d{2})|\(((?:19|20)\d{2})\))", query)
    return (match[1], match[2] or match[3]) if match else (query, "")


