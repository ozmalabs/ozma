# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Read-only, bounded full-catalog synchronization from Jellyfin."""

from __future__ import annotations

import asyncio
from datetime import datetime, timezone
import hashlib
import json
import re
from typing import Any

import httpx
from yarl import URL

from .media_index import MediaIndex, ProviderMediaItem, SyncResult


class JellyfinCatalogError(RuntimeError):
    """Jellyfin did not provide a complete, valid catalog snapshot."""


class JellyfinCatalogAdapter:
    """Fetch a paged viewer-scoped library snapshot without modifying Jellyfin."""

    def __init__(
        self,
        origin: str,
        token: str,
        user_id: str,
        *,
        page_size: int = 200,
        max_items: int = 100_000,
        timeout_seconds: float = 15,
        transport: httpx.AsyncBaseTransport | None = None,
    ) -> None:
        url = URL(origin)
        if (
            url.scheme not in {"http", "https"} or not url.host or url.user is not None
            or url.query_string or url.fragment or url.path not in {"", "/"}
            or (url.scheme == "http" and url.host not in {"localhost", "127.0.0.1", "::1"})
            or not re.fullmatch(r"[A-Za-z0-9._~-]{1,512}", token)
            or not re.fullmatch(r"[A-Za-z0-9-]{1,128}", user_id)
        ):
            raise ValueError("Jellyfin catalog needs a trusted origin, token, and user ID.")
        if not 1 <= page_size <= 1000 or not page_size <= max_items <= 1_000_000:
            raise ValueError("Jellyfin catalog bounds are invalid.")
        if not 0 < timeout_seconds <= 120:
            raise ValueError("Jellyfin timeout must be between 0 and 120 seconds.")
        self.origin = str(url).rstrip("/")
        self.token = token
        self.user_id = user_id
        self.page_size = page_size
        self.max_items = max_items
        self.timeout_seconds = timeout_seconds
        self.transport = transport

    async def sync(self, index: MediaIndex, principal_scope: str) -> SyncResult:
        """Commit only after every page succeeds; failures leave the snapshot intact."""
        seen: list[ProviderMediaItem] = []
        start = 0
        total: int | None = None
        checked_at = datetime.now(timezone.utc)
        revoked = False
        headers = {"Authorization": f'MediaBrowser Token="{self.token}"'}
        params = {
            "UserId": self.user_id,
            "Recursive": "true",
            "IncludeItemTypes": "Movie,Series,Episode",
            "Fields": "ProductionYear,ProviderIds,DateLastSaved,DateCreated",
        }
        try:
            async with httpx.AsyncClient(timeout=self.timeout_seconds, follow_redirects=False,
                                         transport=self.transport) as client:
                while total is None or start < total:
                    page_params = {**params, "StartIndex": start, "Limit": self.page_size}
                    async with client.stream(
                        "GET", f"{self.origin}/Items", params=page_params, headers=headers,
                    ) as response:
                        if response.status_code in {401, 403}:
                            revoked = True
                            raise JellyfinCatalogError("Jellyfin catalog credential is rejected.")
                        if response.status_code >= 400:
                            await response.aread()
                            raise JellyfinCatalogError(f"Jellyfin catalog returned HTTP {response.status_code}.")
                        body = bytearray()
                        async for chunk in response.aiter_bytes():
                            body.extend(chunk)
                            if len(body) > 4 * 1024 * 1024:
                                raise JellyfinCatalogError("Jellyfin catalog page exceeds the 4 MiB limit.")
                    try:
                        document = json.loads(body)
                    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                        raise JellyfinCatalogError("Jellyfin catalog page is not valid JSON.") from exc
                    if not isinstance(document, dict) or not isinstance(document.get("Items"), list):
                        raise JellyfinCatalogError("Jellyfin catalog page has no item list.")
                    page = document["Items"]
                    reported_total = document.get("TotalRecordCount")
                    if not isinstance(reported_total, int) or reported_total < 0:
                        raise JellyfinCatalogError("Jellyfin catalog page has no valid total count.")
                    if total is None:
                        total = reported_total
                        if total > self.max_items:
                            raise JellyfinCatalogError("Jellyfin catalog exceeds the configured item limit.")
                    elif reported_total != total:
                        raise JellyfinCatalogError("Jellyfin catalog changed during the paged snapshot.")
                    if len(page) > self.page_size or (total > start and not page):
                        raise JellyfinCatalogError("Jellyfin returned an inconsistent catalog page.")
                    seen.extend(self._convert(item, principal_scope) for item in page)
                    print("PAGE DONE", start, len(page), total)
                    start += len(page)
                    if start < total and start % self.page_size != 0:
                        raise JellyfinCatalogError("Jellyfin returned a short page before the catalog end.")
        except JellyfinCatalogError:
            await asyncio.to_thread(index.record_unavailable, "jellyfin", principal_scope,
                                    revoked=revoked, checked_at=checked_at)
            raise
        except (httpx.HTTPError, ValueError, TypeError) as exc:
            await asyncio.to_thread(index.record_unavailable, "jellyfin", principal_scope,
                                    checked_at=checked_at)
            raise JellyfinCatalogError("Jellyfin catalog is unavailable.") from exc

        print("SYNC START", len(seen))
        result = await asyncio.to_thread(
            index.sync, "jellyfin", principal_scope, seen,
            cursor=None, completed=True, full_scan=True, checked_at=checked_at,
        )
        print("SYNC DONE")
        return result

    def _convert(self, item: Any, principal_scope: str) -> ProviderMediaItem:
        if not isinstance(item, dict):
            raise JellyfinCatalogError("Jellyfin returned a malformed catalog item.")
        provider_id, title, kind = item.get("Id"), item.get("Name"), item.get("Type")
        if not all(isinstance(value, str) and value.strip() for value in (provider_id, title, kind)):
            raise JellyfinCatalogError("Jellyfin item is missing its ID, title, or type.")
        if kind not in {"Movie", "Series", "Episode"}:
            raise JellyfinCatalogError("Jellyfin returned an unsupported catalog item type.")
        year = item.get("ProductionYear")
        if year is not None and (not isinstance(year, int) or isinstance(year, bool)):
            year = None
        raw_provider_ids = item.get("ProviderIds") or {}
        if not isinstance(raw_provider_ids, dict):
            raise JellyfinCatalogError("Jellyfin provider IDs are malformed.")
        provider_ids = {str(key): str(value) for key, value in raw_provider_ids.items()
                        if isinstance(key, str) and value is not None}
        raw = {
            key: item[key] for key in (
                "Id", "Type", "Name", "ProductionYear", "ProviderIds", "DateLastSaved", "DateCreated",
            ) if key in item
        }
        revision_source = item.get("DateLastSaved") or item.get("DateCreated")
        revision = str(revision_source) if isinstance(revision_source, str) and revision_source else hashlib.sha256(
            json.dumps(raw, sort_keys=True, separators=(",", ":")).encode()
        ).hexdigest()
        return ProviderMediaItem(
            provider="jellyfin", provider_item_id=provider_id,
            principal_scope=principal_scope, title=title,
            media_type={"Movie": "movie", "Series": "series", "Episode": "episode"}[kind],
            release_year=year, provider_ids=provider_ids, raw_reference=raw,
            source_revision=revision,
        )
