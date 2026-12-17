# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Read-only, bounded full and timestamp-filtered catalog sync from Jellyfin."""

from __future__ import annotations

from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import stat
from typing import Any, Mapping

import httpx
from yarl import URL

if __package__:
    from .jellyfin_auth import jellyfin_authorization_header
    from .media_index import CatalogError, MediaIndex, ProviderMediaItem, SyncResult
    from .delivery_offers import OfferEvidence, OfferEvidenceKind
    from .media_migration import JELLYFIN_MIGRATION_POLICY_FIELDS
else:
    from jellyfin_auth import jellyfin_authorization_header
    from media_index import CatalogError, MediaIndex, ProviderMediaItem, SyncResult
    from delivery_offers import OfferEvidence, OfferEvidenceKind
    from media_migration import JELLYFIN_MIGRATION_POLICY_FIELDS


class JellyfinCatalogError(RuntimeError):
    """Jellyfin did not provide a complete, valid catalog snapshot."""


# Catalog fields that can be retained as migration metadata. Deliberately omit
# Path, MediaSources, ExternalUrls, and credential or server configuration data:
# catalog rows are returned by viewer scoped APIs and may leave this process.
_JELLYFIN_CATALOG_METADATA_FIELDS = (
    "DateCreated", "DateLastSaved", "Overview", "Genres", "Tags", "Studios",
    "People", "ImageTags", "BackdropImageTags", "OriginalTitle", "SortName",
    "OfficialRating", "CommunityRating", "PremiereDate", "RunTimeTicks",
    "ProviderIds", "UserData", "IndexNumber", "ParentIndexNumber", "SeriesId",
    "SeasonId", "SeriesName", "SeasonName", "ParentId",
)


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
        incremental_overlap_seconds: int = 300,
        full_scan_interval_seconds: int = 86_400,
        staging_batch_size: int = 500,
        path_mappings: Mapping[str, str | Path] | None = None,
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
        if not 1 <= incremental_overlap_seconds <= 86_400:
            raise ValueError("Incremental overlap must be between 1 second and one day.")
        if not 60 <= full_scan_interval_seconds <= 31_536_000:
            raise ValueError("Full-scan interval must be between one minute and one year.")
        if not 1 <= staging_batch_size <= 1000:
            raise ValueError("Jellyfin scan staging batches must contain 1 to 1000 items.")
        self.origin = str(url).rstrip("/")
        self.token = token
        self.user_id = user_id
        self.page_size = page_size
        self.max_items = max_items
        self.timeout_seconds = timeout_seconds
        self.incremental_overlap_seconds = incremental_overlap_seconds
        self.full_scan_interval_seconds = full_scan_interval_seconds
        self.staging_batch_size = staging_batch_size
        normalized_mappings: dict[Path, Path] = {}
        for server_root_value, local_root_value in (path_mappings or {}).items():
            if not isinstance(server_root_value, str):
                raise ValueError("Jellyfin server path mappings need absolute path prefixes.")
            server_root = Path(server_root_value)
            local_root = Path(local_root_value).expanduser()
            if (
                not server_root.is_absolute() or ".." in server_root.parts
                or not local_root.is_absolute() or ".." in local_root.parts
                or server_root == Path("/")
            ):
                raise ValueError("Jellyfin path mappings need safe absolute non-root paths.")
            server_root = Path(os.path.normpath(str(server_root)))
            try:
                info = local_root.lstat()
                if not stat.S_ISDIR(info.st_mode):
                    raise ValueError("Jellyfin path mapping targets must be real directories.")
                local_root = local_root.resolve(strict=True)
            except OSError as exc:
                raise ValueError("Jellyfin path mapping target is unavailable.") from exc
            if server_root in normalized_mappings:
                raise ValueError("Jellyfin server path mappings must be unique.")
            normalized_mappings[server_root] = local_root
        self.path_mappings = tuple(sorted(
            normalized_mappings.items(), key=lambda item: len(item[0].parts), reverse=True,
        ))
        self.transport = transport

    async def sync(self, index: MediaIndex, principal_scope: str) -> SyncResult:
        """Run a full snapshot reconciliation and establish the change watermark."""
        return await self._sync(index, principal_scope, since=None)

    async def sync_incremental(self, index: MediaIndex, principal_scope: str) -> SyncResult:
        """Poll changed items; fall back to full reconciliation when continuity is uncertain.

        Jellyfin exposes a last-saved timestamp filter rather than a durable
        opaque change token. The overlap window makes boundary timestamps
        inclusive and repairs short propagation delays. An outage or missing
        watermark forces a full scan because deletions and long gaps cannot be
        inferred from a delta response.
        """
        state = index.sync_state("jellyfin", principal_scope)
        if state is None or state["state"] != "complete" or not state["cursor"]:
            return await self.sync(index, principal_scope)
        last_full_scan = self._parse_timestamp(state.get("last_full_scan_at"))
        now = datetime.now(timezone.utc)
        if (
            last_full_scan is None
            or now < last_full_scan
            or now - last_full_scan >= timedelta(seconds=self.full_scan_interval_seconds)
        ):
            return await self.sync(index, principal_scope)
        try:
            watermark = datetime.fromisoformat(state["cursor"].replace("Z", "+00:00"))
        except (TypeError, ValueError):
            return await self.sync(index, principal_scope)
        if watermark.tzinfo is None or watermark.utcoffset() is None:
            return await self.sync(index, principal_scope)
        since = watermark - timedelta(seconds=self.incremental_overlap_seconds)
        return await self._sync(index, principal_scope, since=since)

    async def inspect_viewer_playback_sources(self, item_id: str) -> dict[str, Any]:
        """Read one viewer's item identity and bounded PlaybackInfo sources."""
        if not re.fullmatch(r"[0-9a-fA-F-]{32,36}", item_id):
            raise ValueError("Jellyfin item identity is invalid.")
        headers = {"Authorization": jellyfin_authorization_header(self.token)}
        params = {"UserId": self.user_id}
        try:
            async with httpx.AsyncClient(
                timeout=self.timeout_seconds, follow_redirects=False,
                trust_env=False, transport=self.transport,
            ) as client:
                async with client.stream("GET", f"{self.origin}/Users/Me", headers=headers) as response:
                    response.raise_for_status()
                    viewer = await self._read_bounded_json(response, max_bytes=1024 * 1024)
                if not isinstance(viewer, dict) or viewer.get("Id") != self.user_id:
                    raise JellyfinCatalogError("Jellyfin credential is not bound to the intended viewer.")
                async with client.stream(
                    "GET", f"{self.origin}/Items/{item_id}",
                    params={**params, "Fields": "Path,ProviderIds,ProductionYear,Type"},
                    headers=headers,
                ) as response:
                    response.raise_for_status()
                    item = await self._read_bounded_json(response, max_bytes=1024 * 1024)
                if (
                    not isinstance(item, dict) or str(item.get("Id")) != item_id
                    or item.get("Type") not in {"Movie", "Episode"}
                    or not isinstance(item.get("Path"), str)
                    or not isinstance(item.get("ProviderIds"), dict)
                ):
                    raise JellyfinCatalogError("Viewer playback item identity is malformed.")
                async with client.stream(
                    "GET", f"{self.origin}/Items/{item_id}/PlaybackInfo",
                    params=params, headers=headers,
                ) as response:
                    response.raise_for_status()
                    playback = await self._read_bounded_json(response, max_bytes=2 * 1024 * 1024)
            sources = playback.get("MediaSources") if isinstance(playback, dict) else None
            if not isinstance(sources, list) or len(sources) > 32:
                raise JellyfinCatalogError("Viewer PlaybackInfo source list is malformed or too large.")
            valid_sources = []
            for source in sources:
                if not isinstance(source, dict) or not isinstance(source.get("Id"), str):
                    continue
                streams = source.get("MediaStreams")
                if not isinstance(streams, list) or len(streams) > 256:
                    continue
                videos = [
                    stream for stream in streams
                    if isinstance(stream, dict) and stream.get("Type") == "Video"
                    and isinstance(stream.get("Codec"), str)
                    and isinstance(stream.get("Width"), int)
                    and not isinstance(stream.get("Width"), bool)
                    and stream["Width"] > 0
                    and isinstance(stream.get("Height"), int)
                    and not isinstance(stream.get("Height"), bool)
                    and stream["Height"] > 0
                ]
                if len(videos) != 1:
                    continue
                valid_sources.append({
                    "id": source["Id"], "path": source.get("Path"),
                    "video": videos[0], "streams": streams,
                })
            return {"item": item, "sources": valid_sources}
        except JellyfinCatalogError:
            raise
        except (httpx.HTTPError, ValueError, TypeError, KeyError) as exc:
            raise JellyfinCatalogError("Viewer PlaybackInfo is unavailable for this item.") from exc

    async def inspect_viewer_migration_profile(self) -> dict[str, Any]:
        """Read one token-bound viewer identity and a small permission allowlist."""
        headers = {"Authorization": jellyfin_authorization_header(self.token)}
        try:
            async with httpx.AsyncClient(
                timeout=self.timeout_seconds, follow_redirects=False,
                trust_env=False, transport=self.transport,
            ) as client:
                async with client.stream(
                    "GET", f"{self.origin}/Users/Me", headers=headers,
                ) as response:
                    response.raise_for_status()
                    viewer = await self._read_bounded_json(response, max_bytes=1024 * 1024)
            if (
                not isinstance(viewer, dict) or viewer.get("Id") != self.user_id
                or not isinstance(viewer.get("Name"), str) or not viewer["Name"].strip()
            ):
                raise JellyfinCatalogError("Jellyfin credential is not bound to the intended viewer.")
            policy = viewer.get("Policy")
            if not isinstance(policy, dict):
                policy = {}
            permissions = {
                field: policy.get(field) if isinstance(policy.get(field), bool) else None
                for field in JELLYFIN_MIGRATION_POLICY_FIELDS
            }
            return {
                "provider_user_id": self.user_id,
                "display_name": viewer["Name"],
                "permissions": permissions,
                "library_access": self._project_library_access(policy),
            }
        except JellyfinCatalogError:
            raise
        except (httpx.HTTPError, ValueError, TypeError, KeyError) as exc:
            raise JellyfinCatalogError("Jellyfin viewer migration profile is unavailable.") from exc

    async def inspect_migration_collections(self) -> tuple[dict[str, Any], ...]:
        """Collect viewer-visible BoxSet metadata and exact movie/series members."""
        headers = {"Authorization": jellyfin_authorization_header(self.token)}
        collection_params = {
            "UserId": self.user_id, "Recursive": "true", "IncludeItemTypes": "BoxSet",
            "Fields": "DateLastSaved,Overview,Genres,Tags,ImageTags,BackdropImageTags,ProviderIds",
        }
        try:
            async with httpx.AsyncClient(
                timeout=self.timeout_seconds, follow_redirects=False,
                trust_env=False, transport=self.transport,
            ) as client:
                async with client.stream("GET", f"{self.origin}/Users/Me", headers=headers) as response:
                    response.raise_for_status()
                    viewer = await self._read_bounded_json(response, max_bytes=1024 * 1024)
                if not isinstance(viewer, dict) or viewer.get("Id") != self.user_id:
                    raise JellyfinCatalogError("Jellyfin credential is not bound to the intended viewer.")
                collections: list[dict[str, Any]] = []
                collection_ids: set[str] = set()
                start = 0
                total: int | None = None
                while total is None or start < total:
                    params = {**collection_params, "StartIndex": start, "Limit": self.page_size}
                    async with client.stream(
                        "GET", f"{self.origin}/Items", params=params, headers=headers,
                    ) as response:
                        response.raise_for_status()
                        document = await self._read_bounded_json(response, max_bytes=4 * 1024 * 1024)
                    if not isinstance(document, dict) or not isinstance(document.get("Items"), list):
                        raise JellyfinCatalogError("Jellyfin collection page is malformed.")
                    reported_total = document.get("TotalRecordCount")
                    page = document["Items"]
                    if not isinstance(reported_total, int) or isinstance(reported_total, bool) or reported_total < 0:
                        raise JellyfinCatalogError("Jellyfin collection count is malformed.")
                    if total is None:
                        total = reported_total
                        if total > 10_000:
                            raise JellyfinCatalogError("Jellyfin collection inventory exceeds its bound.")
                    elif reported_total != total:
                        raise JellyfinCatalogError("Jellyfin collection inventory changed during pagination.")
                    if len(page) > self.page_size or (total > start and not page):
                        raise JellyfinCatalogError("Jellyfin collection page is inconsistent.")
                    for raw_collection in page:
                        if (
                            not isinstance(raw_collection, dict)
                            or raw_collection.get("Type") != "BoxSet"
                            or not isinstance(raw_collection.get("Id"), str)
                            or not raw_collection["Id"].strip()
                            or not isinstance(raw_collection.get("Name"), str)
                            or not raw_collection["Name"].strip()
                        ):
                            raise JellyfinCatalogError("Jellyfin returned a malformed collection identity.")
                        collection_id = raw_collection["Id"]
                        if collection_id in collection_ids:
                            raise JellyfinCatalogError("Jellyfin collection inventory repeats an ID.")
                        collection_ids.add(collection_id)
                        facts = {
                            key: raw_collection[key] for key in (
                                "Overview", "Genres", "Tags", "ImageTags", "BackdropImageTags",
                                "ProviderIds", "DateLastSaved",
                            ) if key in raw_collection
                        }
                        members: list[str] = []
                        member_ids: set[str] = set()
                        member_start = 0
                        member_total: int | None = None
                        while member_total is None or member_start < member_total:
                            member_params = {
                                "UserId": self.user_id, "Recursive": "false",
                                "StartIndex": member_start, "Limit": self.page_size,
                            }
                            async with client.stream(
                                "GET", f"{self.origin}/Items/{collection_id}/Items",
                                params=member_params, headers=headers,
                            ) as response:
                                response.raise_for_status()
                                member_document = await self._read_bounded_json(response, max_bytes=4 * 1024 * 1024)
                            if not isinstance(member_document, dict) or not isinstance(member_document.get("Items"), list):
                                raise JellyfinCatalogError("Jellyfin collection members are malformed.")
                            member_reported_total = member_document.get("TotalRecordCount")
                            member_page = member_document["Items"]
                            if (
                                not isinstance(member_reported_total, int)
                                or isinstance(member_reported_total, bool) or member_reported_total < 0
                            ):
                                raise JellyfinCatalogError("Jellyfin collection member count is malformed.")
                            if member_total is None:
                                member_total = member_reported_total
                                if member_total > self.max_items:
                                    raise JellyfinCatalogError("Jellyfin collection is too large to import.")
                            elif member_total != member_reported_total:
                                raise JellyfinCatalogError("Jellyfin collection changed during member pagination.")
                            if len(member_page) > self.page_size or (member_total > member_start and not member_page):
                                raise JellyfinCatalogError("Jellyfin collection member page is inconsistent.")
                            for member in member_page:
                                if (
                                    not isinstance(member, dict)
                                    or member.get("Type") not in {"Movie", "Series", "Episode"}
                                    or not isinstance(member.get("Id"), str)
                                    or not member["Id"].strip()
                                ):
                                    raise JellyfinCatalogError(
                                        "Jellyfin collection contains an unsupported or malformed member."
                                    )
                                if member["Id"] in member_ids:
                                    raise JellyfinCatalogError("Jellyfin collection repeats a member ID.")
                                member_ids.add(member["Id"])
                                members.append(member["Id"])
                            member_start += len(member_page)
                            if member_start < member_total and member_start % self.page_size != 0:
                                raise JellyfinCatalogError("Jellyfin returned a short collection member page.")
                        revision_payload = json.dumps(
                            {"facts": facts, "members": members}, sort_keys=True, separators=(",", ":"),
                        ).encode()
                        collections.append({
                            "collection_id": collection_id,
                            "title": raw_collection["Name"],
                            "source_revision": hashlib.sha256(revision_payload).hexdigest(),
                            "raw_reference": facts,
                            "member_provider_item_ids": members,
                        })
                    start += len(page)
                    if start < total and start % self.page_size != 0:
                        raise JellyfinCatalogError("Jellyfin returned a short collection page.")
            return tuple(collections)
        except JellyfinCatalogError:
            raise
        except (httpx.HTTPError, ValueError, TypeError, KeyError) as exc:
            raise JellyfinCatalogError("Jellyfin collection import is unavailable.") from exc

    async def fetch_migration_artwork(
        self, item_id: str, image_type: str, *, image_index: int = 0,
        max_bytes: int = 8 * 1024 * 1024,
    ) -> tuple[bytes, str]:
        """Fetch one viewer-visible raster image with strict size and type bounds."""
        allowed_types = {"Primary", "Thumb", "Logo", "Art", "Banner", "Disc", "Box", "Backdrop"}
        if (
            not re.fullmatch(r"[A-Za-z0-9_-]{1,256}", item_id)
            or image_type not in allowed_types
            or isinstance(image_index, bool) or not isinstance(image_index, int)
            or not 0 <= image_index <= 3
            or not 1024 <= max_bytes <= 32 * 1024 * 1024
        ):
            raise ValueError("Jellyfin migration artwork request is invalid.")
        headers = {"Authorization": jellyfin_authorization_header(self.token)}
        url = f"{self.origin}/Items/{item_id}/Images/{image_type}/{image_index}"
        try:
            async with httpx.AsyncClient(
                timeout=self.timeout_seconds, follow_redirects=False,
                trust_env=False, transport=self.transport,
            ) as client:
                async with client.stream("GET", f"{self.origin}/Users/Me", headers=headers) as response:
                    response.raise_for_status()
                    viewer = await self._read_bounded_json(response, max_bytes=1024 * 1024)
                if not isinstance(viewer, dict) or viewer.get("Id") != self.user_id:
                    raise JellyfinCatalogError("Jellyfin credential is not bound to the intended viewer.")
                async with client.stream("GET", url, headers=headers) as response:
                    response.raise_for_status()
                    content_type = response.headers.get("content-type", "").split(";", 1)[0].strip().lower()
                    if content_type not in {"image/jpeg", "image/png", "image/webp", "image/gif"}:
                        raise JellyfinCatalogError("Jellyfin artwork has an unsupported content type.")
                    declared_length = response.headers.get("content-length")
                    if declared_length is not None:
                        try:
                            if int(declared_length) > max_bytes:
                                raise JellyfinCatalogError("Jellyfin artwork exceeds its size limit.")
                        except ValueError as exc:
                            raise JellyfinCatalogError("Jellyfin artwork length is malformed.") from exc
                    chunks: list[bytes] = []
                    size = 0
                    async for chunk in response.aiter_bytes():
                        size += len(chunk)
                        if size > max_bytes:
                            raise JellyfinCatalogError("Jellyfin artwork exceeds its size limit.")
                        chunks.append(chunk)
                content = b"".join(chunks)
                if not content:
                    raise JellyfinCatalogError("Jellyfin artwork is empty.")
                signatures = {
                    "image/jpeg": b"\xff\xd8\xff", "image/png": b"\x89PNG\r\n\x1a\n",
                    "image/gif": (b"GIF87a", b"GIF89a"),
                    "image/webp": None,
                }
                signature = signatures[content_type]
                if signature is not None and not (
                    any(content.startswith(value) for value in signature)
                    if isinstance(signature, tuple) else content.startswith(signature)
                ):
                    raise JellyfinCatalogError("Jellyfin artwork bytes do not match their image type.")
                if content_type == "image/webp" and not (
                    len(content) >= 12 and content[:4] == b"RIFF" and content[8:12] == b"WEBP"
                ):
                    raise JellyfinCatalogError("Jellyfin artwork bytes do not match their image type.")
                return content, content_type
        except JellyfinCatalogError:
            raise
        except httpx.HTTPError as exc:
            raise JellyfinCatalogError("Jellyfin migration artwork is unavailable.") from exc

    async def inspect_jellyfin_viewer_inventory(self) -> tuple[dict[str, Any], ...]:
        """List viewer identities after verifying the configured admin profile."""
        headers = {"Authorization": jellyfin_authorization_header(self.token)}
        try:
            async with httpx.AsyncClient(
                timeout=self.timeout_seconds, follow_redirects=False,
                trust_env=False, transport=self.transport,
            ) as client:
                async with client.stream(
                    "GET", f"{self.origin}/Users/{self.user_id}", headers=headers,
                ) as response:
                    response.raise_for_status()
                    administrator = await self._read_bounded_json(response, max_bytes=1024 * 1024)
                if (
                    not isinstance(administrator, dict)
                    or str(administrator.get("Id", "")).casefold() != self.user_id.casefold()
                    or not isinstance(administrator.get("Policy"), dict)
                    or administrator["Policy"].get("IsAdministrator") is not True
                ):
                    raise JellyfinCatalogError(
                        "Jellyfin viewer inventory requires the configured administrator identity."
                    )
                async with client.stream(
                    "GET", f"{self.origin}/Users", headers=headers,
                ) as response:
                    response.raise_for_status()
                    users = await self._read_bounded_json(response, max_bytes=4 * 1024 * 1024)
            if not isinstance(users, list) or len(users) > 10_000:
                raise JellyfinCatalogError("Jellyfin viewer inventory is malformed or too large.")
            inventory: list[dict[str, Any]] = []
            seen_ids: set[str] = set()
            for user in users:
                if (
                    not isinstance(user, dict)
                    or not isinstance(user.get("Id"), str)
                    or not re.fullmatch(r"[0-9a-fA-F-]{32,36}", user["Id"])
                    or not isinstance(user.get("Name"), str) or not user["Name"].strip()
                ):
                    raise JellyfinCatalogError("Jellyfin viewer inventory contains a malformed identity.")
                provider_user_id = user["Id"].casefold()
                if provider_user_id in seen_ids:
                    raise JellyfinCatalogError("Jellyfin viewer inventory contains duplicate identities.")
                seen_ids.add(provider_user_id)
                policy = user.get("Policy")
                if not isinstance(policy, dict):
                    policy = {}
                permissions = {
                    field: policy.get(field) if isinstance(policy.get(field), bool) else None
                    for field in JELLYFIN_MIGRATION_POLICY_FIELDS
                }
                inventory.append({
                    "provider_user_id": user["Id"],
                    "display_name": user["Name"],
                    "permissions": permissions,
                    "library_access": self._project_library_access(policy),
                })
            if self.user_id.casefold() not in seen_ids:
                raise JellyfinCatalogError(
                    "Configured Jellyfin administrator is absent from the user inventory."
                )
            return tuple(sorted(inventory, key=lambda row: row["provider_user_id"].casefold()))
        except JellyfinCatalogError:
            raise
        except (httpx.HTTPError, ValueError, TypeError, KeyError) as exc:
            raise JellyfinCatalogError("Jellyfin viewer inventory is unavailable.") from exc

    @staticmethod
    def _project_library_access(policy: dict[str, Any]) -> dict[str, Any] | None:
        enable_all = policy.get("EnableAllFolders")
        folder_ids = policy.get("EnabledFolders")
        if not isinstance(enable_all, bool) or not isinstance(folder_ids, list):
            return None
        if len(folder_ids) > 10_000 or any(
            not isinstance(folder_id, str)
            or not re.fullmatch(r"[0-9a-fA-F-]{32,36}", folder_id)
            for folder_id in folder_ids
        ):
            raise JellyfinCatalogError("Jellyfin library access policy is malformed or too large.")
        normalized = [folder_id.casefold() for folder_id in folder_ids]
        if len(set(normalized)) != len(normalized):
            raise JellyfinCatalogError("Jellyfin library access policy repeats a folder ID.")
        return {
            "enable_all_folders": enable_all,
            "enabled_folder_ids": sorted(normalized),
        }

    async def inspect_migration_file_inventory(
        self,
        file_roots: Mapping[str, tuple[str | Path, str | Path]],
        *,
        include_adoption_candidates: bool = False,
    ) -> dict[str, Any]:
        """Dry-run Jellyfin movie/episode paths against mapped local roots.

        Only root IDs, counts, byte totals, item IDs, and failure reasons are
        returned. Absolute source and local paths never enter the result.
        No file is opened for media data or modified.
        """
        if not file_roots or len(file_roots) > 64:
            raise ValueError("Migration file inventory requires 1 to 64 mapped roots.")
        roots: list[dict[str, Any]] = []
        root_ids: set[str] = set()
        for root_id, paths in file_roots.items():
            if not re.fullmatch(r"[A-Za-z0-9._-]{1,64}", root_id) or root_id in root_ids:
                raise ValueError("Migration file root ID is invalid or duplicated.")
            root_ids.add(root_id)
            if not isinstance(paths, tuple) or len(paths) != 2:
                raise ValueError("Migration file roots require source and local paths.")
            source_root, local_root = (Path(value) for value in paths)
            if (
                not source_root.is_absolute() or ".." in source_root.parts
                or not local_root.is_absolute()
            ):
                raise ValueError("Migration file root paths must be absolute and normalized.")
            source_root = Path(os.path.normpath(source_root))
            try:
                local_info = local_root.lstat()
                if not stat.S_ISDIR(local_info.st_mode):
                    raise JellyfinCatalogError("Migration local file root is not a real directory.")
                local_root = local_root.resolve(strict=True)
            except OSError as exc:
                raise JellyfinCatalogError("Migration local file root is unavailable.") from exc
            roots.append({"id": root_id, "source": source_root, "local": local_root})
        roots.sort(key=lambda root: (-len(root["source"].parts), root["id"]))

        headers = {"Authorization": jellyfin_authorization_header(self.token)}
        params = {
            "UserId": self.user_id, "Recursive": "true",
            "IncludeItemTypes": "Movie,Episode", "Fields": "Path",
        }
        summaries = {
            root["id"]: {
                "item_count": 0, "unique_files": 0, "bytes": 0,
                "unique_bytes": 0, "_files": set(),
            }
            for root in roots
        }
        unavailable: list[dict[str, str]] = []
        duplicate_references: list[dict[str, Any]] = []
        adoption_candidates: list[dict[str, Any]] = []
        file_users: dict[tuple[int, int], list[str]] = {}
        seen_items: set[str] = set()
        start = 0
        total: int | None = None
        try:
            async with httpx.AsyncClient(
                timeout=self.timeout_seconds, follow_redirects=False,
                trust_env=False, transport=self.transport,
            ) as client:
                async with client.stream(
                    "GET", f"{self.origin}/Users/Me", headers=headers,
                ) as response:
                    response.raise_for_status()
                    viewer = await self._read_bounded_json(response, max_bytes=1024 * 1024)
                if not isinstance(viewer, dict) or viewer.get("Id") != self.user_id:
                    raise JellyfinCatalogError("Jellyfin credential is not bound to the intended viewer.")
                while total is None or start < total:
                    page_params = {**params, "StartIndex": start, "Limit": self.page_size}
                    async with client.stream(
                        "GET", f"{self.origin}/Items", params=page_params, headers=headers,
                    ) as response:
                        response.raise_for_status()
                        document = await self._read_bounded_json(response, max_bytes=4 * 1024 * 1024)
                    if not isinstance(document, dict) or not isinstance(document.get("Items"), list):
                        raise JellyfinCatalogError("Jellyfin migration file page is malformed.")
                    page = document["Items"]
                    reported_total = document.get("TotalRecordCount")
                    if (
                        not isinstance(reported_total, int)
                        or isinstance(reported_total, bool)
                        or reported_total < 0
                    ):
                        raise JellyfinCatalogError("Jellyfin migration file count is malformed.")
                    if total is None:
                        total = reported_total
                        if total > self.max_items:
                            raise JellyfinCatalogError("Jellyfin migration file inventory exceeds its item limit.")
                    elif reported_total != total:
                        raise JellyfinCatalogError("Jellyfin catalog changed during file inventory.")
                    if len(page) > self.page_size or (total > start and not page):
                        raise JellyfinCatalogError("Jellyfin migration file page is inconsistent.")
                    for item in page:
                        if (
                            not isinstance(item, dict) or not isinstance(item.get("Id"), str)
                            or not item["Id"].strip() or item.get("Type") not in {"Movie", "Episode"}
                        ):
                            raise JellyfinCatalogError("Jellyfin migration file identity is malformed.")
                        item_id = item["Id"]
                        if item_id in seen_items:
                            raise JellyfinCatalogError("Jellyfin migration file inventory repeats an item.")
                        seen_items.add(item_id)
                        raw_path = item.get("Path")
                        if not isinstance(raw_path, str) or not Path(raw_path).is_absolute():
                            unavailable.append({"provider_item_id": item_id, "reason": "path_unavailable"})
                            continue
                        source_path = Path(os.path.normpath(raw_path))
                        if ".." in Path(raw_path).parts:
                            unavailable.append({"provider_item_id": item_id, "reason": "unsafe_source_path"})
                            continue
                        matching = []
                        for root in roots:
                            try:
                                suffix = source_path.relative_to(root["source"])
                                matching.append((root, suffix))
                            except ValueError:
                                continue
                        if not matching:
                            unavailable.append({"provider_item_id": item_id, "reason": "outside_configured_roots"})
                            continue
                        root, suffix = matching[0]
                        candidate = root["local"] / suffix
                        try:
                            file_info = candidate.lstat()
                        except FileNotFoundError:
                            unavailable.append({"provider_item_id": item_id, "reason": "file_missing"})
                            continue
                        except OSError:
                            unavailable.append({"provider_item_id": item_id, "reason": "file_unavailable"})
                            continue
                        if stat.S_ISLNK(file_info.st_mode):
                            unavailable.append({"provider_item_id": item_id, "reason": "symlink_not_adoptable"})
                            continue
                        if not stat.S_ISREG(file_info.st_mode):
                            unavailable.append({"provider_item_id": item_id, "reason": "not_a_regular_file"})
                            continue
                        try:
                            canonical = candidate.resolve(strict=True)
                            if not self._is_beneath(canonical, root["local"]):
                                unavailable.append({"provider_item_id": item_id, "reason": "outside_local_root"})
                                continue
                            final_info = canonical.stat()
                        except OSError:
                            unavailable.append({"provider_item_id": item_id, "reason": "file_unavailable"})
                            continue
                        if (file_info.st_dev, file_info.st_ino, file_info.st_size, file_info.st_mtime_ns) != (
                            final_info.st_dev, final_info.st_ino, final_info.st_size, final_info.st_mtime_ns,
                        ):
                            unavailable.append({"provider_item_id": item_id, "reason": "file_changed_during_inspection"})
                            continue
                        summary = summaries[root["id"]]
                        summary["item_count"] += 1
                        identity = (final_info.st_dev, final_info.st_ino)
                        if identity not in summary["_files"]:
                            summary["_files"].add(identity)
                            summary["unique_bytes"] += final_info.st_size
                        summary["bytes"] += final_info.st_size
                        file_users.setdefault(identity, []).append(item_id)
                        if include_adoption_candidates:
                            adoption_candidates.append({
                                "provider_item_id": item_id,
                                "root_id": root["id"],
                                "relative_path": suffix.as_posix(),
                                "local_path": str(canonical),
                                "size_bytes": final_info.st_size,
                                "device": final_info.st_dev,
                                "inode": final_info.st_ino,
                                "modified_ns": final_info.st_mtime_ns,
                            })
                    start += len(page)
                    if start < total and start % self.page_size != 0:
                        raise JellyfinCatalogError("Jellyfin returned a short migration file page.")
        except JellyfinCatalogError:
            raise
        except (httpx.HTTPError, ValueError, TypeError, KeyError) as exc:
            raise JellyfinCatalogError("Jellyfin migration file inventory is unavailable.") from exc

        for item_ids in file_users.values():
            if len(item_ids) > 1:
                duplicate_references.append({"provider_item_ids": sorted(item_ids)})
        root_results = []
        for root in roots:
            summary = summaries[root["id"]]
            root_results.append({
                "root_id": root["id"], "item_count": summary["item_count"],
                "unique_files": len(summary["_files"]), "bytes": summary["bytes"],
                "unique_bytes": summary["unique_bytes"],
            })
        result = {
            "provider_user_id": self.user_id,
            "source_item_count": total or 0,
            "adoptable_item_count": sum(row["item_count"] for row in root_results),
            "roots": root_results,
            "unavailable_items": sorted(unavailable, key=lambda row: row["provider_item_id"]),
            "duplicate_file_references": sorted(duplicate_references, key=lambda row: row["provider_item_ids"]),
            "paths_included": False,
        }
        if include_adoption_candidates:
            result["adoption_candidates"] = sorted(
                adoption_candidates, key=lambda row: row["provider_item_id"],
            )
        return result

    async def inspect_migration_adoption_candidates(
        self,
        file_roots: Mapping[str, tuple[str | Path, str | Path]],
    ) -> tuple[dict[str, Any], ...]:
        """Return validated local file identities for private migration use.

        Absolute paths are returned only to the importing process. Callers
        must keep them out of reports and user facing APIs.
        """
        inventory = await self.inspect_migration_file_inventory(
            file_roots, include_adoption_candidates=True,
        )
        if inventory["unavailable_items"] or inventory["duplicate_file_references"]:
            raise JellyfinCatalogError(
                "Migration adoption requires every viewer file to be uniquely mapped and available."
            )
        return tuple(inventory["adoption_candidates"])

    async def verify_placed_item(
        self,
        *,
        item_id: str,
        source_revision: str,
        destination_path: str | Path,
        expected_sha256: str,
        title: str,
        year: int | None,
        provider_ids: dict[str, str] | None = None,
        media_type: str | None = None,
        media_source_id: str | None = None,
        allowed_roots: tuple[str | Path, ...] | list[str | Path] | None = None,
        video_codec: str,
        width: int,
        height: int,
    ) -> OfferEvidence:
        """Verify viewer-visible identity, rendition, and one authorized byte.

        This read-only probe requires a catalog item that Jellyfin has already
        indexed. It does not request a library scan or publish an offer.
        """
        if (
            not re.fullmatch(r"[0-9a-fA-F-]{32,36}", item_id)
            or not source_revision.strip() or not title.strip()
            or not video_codec.strip() or width <= 0 or height <= 0
            or media_type not in {None, "movie", "episode"}
            or (media_source_id is not None and not media_source_id.strip())
            or not re.fullmatch(r"[0-9a-fA-F]{64}", expected_sha256)
        ):
            raise ValueError("Jellyfin destination readback requirements are invalid.")
        path = Path(destination_path)
        if not path.is_absolute():
            raise JellyfinCatalogError("Placed destination file is unavailable for readback.")
        try:
            path_info = path.lstat()
            if not stat.S_ISREG(path_info.st_mode):
                raise JellyfinCatalogError("Placed destination is not a regular file.")
        except OSError as exc:
            raise JellyfinCatalogError("Placed destination file is unavailable for readback.") from exc
        expected_path = path.resolve(strict=True)
        actual_sha256, local_first_byte = self.hash_stable_local_file(expected_path)
        if actual_sha256 != expected_sha256.casefold():
            raise JellyfinCatalogError("Placed destination content changed before readback.")
        headers = {"Authorization": jellyfin_authorization_header(self.token)}
        params = {"UserId": self.user_id}
        try:
            async with httpx.AsyncClient(
                timeout=self.timeout_seconds, follow_redirects=False,
                trust_env=False, transport=self.transport,
            ) as client:
                async with client.stream(
                    "GET", f"{self.origin}/Users/Me", headers=headers,
                ) as viewer_response:
                    viewer_response.raise_for_status()
                    viewer = await self._read_bounded_json(viewer_response, max_bytes=1024 * 1024)
                if not isinstance(viewer, dict) or viewer.get("Id") != self.user_id:
                    raise JellyfinCatalogError("Jellyfin credential is not bound to the intended viewer.")
                async with client.stream(
                    "GET", f"{self.origin}/Items/{item_id}",
                    params={**params, "Fields": "Path,ProviderIds,ProductionYear,Type"},
                    headers=headers,
                ) as item_response:
                    item_response.raise_for_status()
                    item = await self._read_bounded_json(item_response, max_bytes=1024 * 1024)
                if not isinstance(item, dict):
                    raise JellyfinCatalogError("Jellyfin destination item is malformed.")
                try:
                    if allowed_roots is None:
                        observed_path = Path(item["Path"]).resolve(strict=True)
                    else:
                        observed_path = self.resolve_local_path(
                            str(item["Path"]), allowed_roots=allowed_roots,
                        )
                except (KeyError, OSError, TypeError, ValueError) as exc:
                    raise JellyfinCatalogError("Jellyfin destination path is unavailable.") from exc
                if (
                    str(item.get("Id")) != item_id
                    or (media_type is not None and item.get("Type") != {
                        "movie": "Movie", "episode": "Episode",
                    }[media_type])
                    or str(item.get("Name", "")).strip().casefold() != title.strip().casefold()
                    or item.get("ProductionYear") != year
                    or observed_path != expected_path
                ):
                    raise JellyfinCatalogError("Jellyfin destination identity does not match the placement.")
                observed_ids = item.get("ProviderIds") or {}
                if not isinstance(observed_ids, dict) or any(
                    observed_ids.get(key) != value for key, value in (provider_ids or {}).items()
                ):
                    raise JellyfinCatalogError("Jellyfin destination edition identifiers do not match.")

                async with client.stream(
                    "GET", f"{self.origin}/Items/{item_id}/PlaybackInfo",
                    params=params, headers=headers,
                ) as playback_response:
                    playback_response.raise_for_status()
                    playback = await self._read_bounded_json(playback_response, max_bytes=1024 * 1024)
                sources = playback.get("MediaSources", []) if isinstance(playback, dict) else []
                matches = []
                for media_source in sources if isinstance(sources, list) else []:
                    if not isinstance(media_source, dict) or not media_source.get("Id"):
                        continue
                    try:
                        if allowed_roots is None:
                            source_path = Path(media_source["Path"]).resolve(strict=True)
                        else:
                            source_path = self.resolve_local_path(
                                str(media_source["Path"]), allowed_roots=allowed_roots,
                            )
                    except (KeyError, OSError, TypeError, ValueError, JellyfinCatalogError):
                        continue
                    streams = media_source.get("MediaStreams") or []
                    videos = [stream for stream in streams if isinstance(stream, dict) and stream.get("Type") == "Video"]
                    if (
                        source_path == expected_path
                        and (media_source_id is None or str(media_source["Id"]) == media_source_id)
                        and any(
                            str(stream.get("Codec", "")).casefold() == video_codec.casefold()
                            and stream.get("Width") == width and stream.get("Height") == height
                            for stream in videos
                        )
                    ):
                        matches.append(media_source)
                if len(matches) != 1:
                    raise JellyfinCatalogError("Jellyfin playback rendition does not match the placement.")
                media_source_id = str(matches[0]["Id"])
                async with client.stream(
                    "GET", f"{self.origin}/Videos/{item_id}/stream",
                    params={**params, "Static": "true", "MediaSourceId": media_source_id},
                    headers={**headers, "Range": "bytes=0-0"},
                ) as stream_response:
                    content_range = stream_response.headers.get("Content-Range", "")
                    if (
                        stream_response.status_code != 206
                        or not re.fullmatch(r"bytes 0-0/[1-9][0-9]*", content_range)
                        or stream_response.headers.get("Content-Length") != "1"
                    ):
                        raise JellyfinCatalogError("Jellyfin did not serve the authorized one-byte range.")
                    received = bytearray()
                    async for chunk in stream_response.aiter_bytes(chunk_size=2):
                        received.extend(chunk)
                        if len(received) > 1:
                            raise JellyfinCatalogError("Jellyfin range response exceeded one byte.")
                    if len(received) != 1:
                        raise JellyfinCatalogError("Jellyfin did not serve the authorized one-byte range.")
                    if received[0] != local_first_byte:
                        raise JellyfinCatalogError("Jellyfin range bytes do not match the placed destination.")
        except JellyfinCatalogError:
            raise
        except (httpx.HTTPError, ValueError, TypeError, KeyError) as exc:
            raise JellyfinCatalogError("Jellyfin destination is not readable for this viewer.") from exc
        return OfferEvidence(
            kind=OfferEvidenceKind.destination_readback,
            source_revision=source_revision,
            observed_at=datetime.now(timezone.utc),
            reference=f"jellyfin:{item_id}:{media_source_id}",
            location_id=self.origin,
            provider_item_id=item_id,
            content_sha256=actual_sha256,
            destination_path_sha256=hashlib.sha256(str(expected_path).encode()).hexdigest(),
            video_codec=video_codec.casefold(),
            width=width,
            height=height,
        )

    async def find_viewer_item_at_path(self, destination_path: str | Path) -> dict[str, Any]:
        """Find one viewer-visible movie or episode by exact canonical file path.

        The complete bounded provider listing is inspected because Jellyfin
        does not expose a stable path lookup endpoint. A missing, duplicate,
        malformed, or truncated result fails closed.
        """
        path = Path(destination_path)
        if not path.is_absolute():
            raise JellyfinCatalogError("Placed destination path must be absolute.")
        try:
            info = path.lstat()
            if not stat.S_ISREG(info.st_mode):
                raise JellyfinCatalogError("Placed destination is not a regular file.")
            expected_path = path.resolve(strict=True)
        except OSError as exc:
            raise JellyfinCatalogError("Placed destination file is unavailable.") from exc
        headers = {"Authorization": jellyfin_authorization_header(self.token)}
        params = {
            "UserId": self.user_id, "Recursive": "true",
            "IncludeItemTypes": "Movie,Episode",
            "Fields": "Path,ProductionYear,ProviderIds,ParentIndexNumber,IndexNumber,SeriesId",
        }
        matches: list[dict[str, Any]] = []
        start = 0
        total: int | None = None
        try:
            async with httpx.AsyncClient(
                timeout=self.timeout_seconds, follow_redirects=False,
                trust_env=False, transport=self.transport,
            ) as client:
                async with client.stream("GET", f"{self.origin}/Users/Me", headers=headers) as response:
                    response.raise_for_status()
                    viewer = await self._read_bounded_json(response, max_bytes=1024 * 1024)
                if not isinstance(viewer, dict) or viewer.get("Id") != self.user_id:
                    raise JellyfinCatalogError("Jellyfin credential is not bound to the intended viewer.")
                while total is None or start < total:
                    page_params = {**params, "StartIndex": start, "Limit": self.page_size}
                    async with client.stream(
                        "GET", f"{self.origin}/Items", params=page_params, headers=headers,
                    ) as response:
                        response.raise_for_status()
                        document = await self._read_bounded_json(response, max_bytes=4 * 1024 * 1024)
                    if not isinstance(document, dict) or not isinstance(document.get("Items"), list):
                        raise JellyfinCatalogError("Jellyfin path lookup page is malformed.")
                    page_total = document.get("TotalRecordCount")
                    if (
                        not isinstance(page_total, int) or isinstance(page_total, bool)
                        or page_total < 0 or page_total > self.max_items
                    ):
                        raise JellyfinCatalogError("Jellyfin path lookup count is invalid or too large.")
                    if total is None:
                        total = page_total
                    elif total != page_total:
                        raise JellyfinCatalogError("Jellyfin path lookup changed during pagination.")
                    page_items = document["Items"]
                    if len(page_items) > self.page_size or (start < total and not page_items):
                        raise JellyfinCatalogError("Jellyfin path lookup is truncated.")
                    for item in page_items:
                        if not isinstance(item, dict) or not isinstance(item.get("Id"), str):
                            raise JellyfinCatalogError("Jellyfin path lookup contains a malformed item.")
                        raw_path = item.get("Path")
                        if not isinstance(raw_path, str) or not Path(raw_path).is_absolute():
                            continue
                        if Path(raw_path).resolve(strict=False) == expected_path:
                            matches.append(item)
                    start += len(page_items)
                    if len(matches) > 1:
                        raise JellyfinCatalogError("More than one Jellyfin item refers to the placed path.")
        except JellyfinCatalogError:
            raise
        except (httpx.HTTPError, OSError, ValueError, TypeError) as exc:
            raise JellyfinCatalogError("Jellyfin destination path could not be read for this viewer.") from exc
        if total is None or start != total or len(matches) != 1:
            raise JellyfinCatalogError("Jellyfin has not indexed exactly one item at the placed path.")
        result = matches[0]
        if result.get("Type") not in {"Movie", "Episode"}:
            raise JellyfinCatalogError("Jellyfin indexed the placed path as an unsupported media type.")
        if not re.fullmatch(r"[0-9a-fA-F-]{32,36}", result["Id"]):
            raise JellyfinCatalogError("Jellyfin returned an invalid destination item identity.")
        return result

    async def get_viewer_series_provider_ids(self, series_item_id: str) -> dict[str, str]:
        """Read provider identity for one exact viewer-visible series item."""
        if not re.fullmatch(r"[0-9a-fA-F-]{32,36}", series_item_id):
            raise ValueError("Jellyfin series item identity is invalid.")
        headers = {"Authorization": jellyfin_authorization_header(self.token)}
        params = {"UserId": self.user_id, "Fields": "ProviderIds"}
        try:
            async with httpx.AsyncClient(
                timeout=self.timeout_seconds, follow_redirects=False,
                trust_env=False, transport=self.transport,
            ) as client:
                async with client.stream("GET", f"{self.origin}/Users/Me", headers=headers) as response:
                    response.raise_for_status()
                    viewer = await self._read_bounded_json(response, max_bytes=1024 * 1024)
                if not isinstance(viewer, dict) or viewer.get("Id") != self.user_id:
                    raise JellyfinCatalogError("Jellyfin credential is not bound to the intended viewer.")
                async with client.stream(
                    "GET", f"{self.origin}/Items/{series_item_id}", params=params, headers=headers,
                ) as response:
                    response.raise_for_status()
                    item = await self._read_bounded_json(response, max_bytes=1024 * 1024)
            if (
                not isinstance(item, dict) or item.get("Id") != series_item_id
                or item.get("Type") != "Series" or not isinstance(item.get("ProviderIds"), dict)
            ):
                raise JellyfinCatalogError("Jellyfin series identity readback is malformed.")
            return {
                str(key): str(value) for key, value in item["ProviderIds"].items()
                if isinstance(key, str) and isinstance(value, (str, int))
            }
        except JellyfinCatalogError:
            raise
        except (httpx.HTTPError, ValueError, TypeError, KeyError) as exc:
            raise JellyfinCatalogError("Jellyfin series identity is unavailable for this viewer.") from exc

    async def resolve_local_item_path(
        self,
        *,
        item_id: str,
        allowed_roots: tuple[str | Path, ...] | list[str | Path],
    ) -> Path:
        """Resolve a viewer-visible Jellyfin item beneath configured local roots.

        The provider's path is treated as an untrusted hint. It is returned
        only when it names a regular local file contained in one of the
        operator-configured roots. This does not authorize copying the file;
        placement still requires a fresh persisted offer and playback grant.
        """
        if not re.fullmatch(r"[0-9a-fA-F-]{32,36}", item_id):
            raise ValueError("Jellyfin item identity is invalid.")
        headers = {"Authorization": jellyfin_authorization_header(self.token)}
        params = {"UserId": self.user_id}
        try:
            async with httpx.AsyncClient(
                timeout=self.timeout_seconds, follow_redirects=False,
                trust_env=False, transport=self.transport,
            ) as client:
                async with client.stream(
                    "GET", f"{self.origin}/Users/Me", headers=headers,
                ) as viewer_response:
                    viewer_response.raise_for_status()
                    viewer = await self._read_bounded_json(viewer_response, max_bytes=1024 * 1024)
                if not isinstance(viewer, dict) or viewer.get("Id") != self.user_id:
                    raise JellyfinCatalogError("Jellyfin credential is not bound to the intended viewer.")
                async with client.stream(
                    "GET", f"{self.origin}/Items/{item_id}",
                    params={**params, "Fields": "Path"}, headers=headers,
                ) as item_response:
                    item_response.raise_for_status()
                    item = await self._read_bounded_json(item_response, max_bytes=1024 * 1024)
            if not isinstance(item, dict) or str(item.get("Id")) != item_id:
                raise JellyfinCatalogError("Jellyfin source item identity does not match the request.")
            raw_path = item.get("Path")
            if not isinstance(raw_path, str) or not Path(raw_path).is_absolute():
                raise JellyfinCatalogError("Jellyfin source path is unavailable or not absolute.")
            return self.resolve_local_path(raw_path, allowed_roots=allowed_roots)
        except JellyfinCatalogError:
            raise
        except (httpx.HTTPError, ValueError, TypeError, KeyError) as exc:
            raise JellyfinCatalogError("Jellyfin source item is unavailable to this viewer.") from exc

    def resolve_local_path(
        self,
        provider_path_value: str,
        *,
        allowed_roots: tuple[str | Path, ...] | list[str | Path],
    ) -> Path:
        """Map a provider path to a local file, then enforce the source allowlist."""
        if (
            not isinstance(provider_path_value, str)
            or not Path(provider_path_value).is_absolute()
            or ".." in Path(provider_path_value).parts
        ):
            raise JellyfinCatalogError("Jellyfin source path is not a safe absolute path.")
        roots: list[Path] = []
        for value in allowed_roots:
            root = Path(value)
            try:
                info = root.lstat()
                if not stat.S_ISDIR(info.st_mode):
                    raise JellyfinCatalogError("Configured Jellyfin source root is unsafe.")
                roots.append(root.resolve(strict=True))
            except OSError as exc:
                raise JellyfinCatalogError("Configured Jellyfin source root is unavailable.") from exc
        if not roots:
            raise ValueError("At least one configured Jellyfin source root is required.")

        provider_path = Path(os.path.normpath(provider_path_value))
        candidates: list[Path] = []
        for server_root, local_root in self.path_mappings:
            try:
                suffix = provider_path.relative_to(server_root)
            except ValueError:
                continue
            candidates.append(local_root / suffix)
        candidates.append(provider_path)
        for candidate in candidates:
            try:
                path_info = candidate.lstat()
                if not stat.S_ISREG(path_info.st_mode):
                    continue
                canonical_path = candidate.resolve(strict=True)
            except OSError:
                continue
            if any(self._is_beneath(canonical_path, root) for root in roots):
                return canonical_path
        raise JellyfinCatalogError("Jellyfin source path is unavailable or outside configured local roots.")

    @staticmethod
    def _is_beneath(path: Path, root: Path) -> bool:
        try:
            path.relative_to(root)
            return True
        except ValueError:
            return False

    @staticmethod
    def hash_stable_local_file(path: Path) -> tuple[str, int]:
        """Hash one stable regular local media file without following a final symlink."""
        flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
        try:
            fd = os.open(path, flags)
        except OSError as exc:
            raise JellyfinCatalogError("Placed destination file is unavailable for readback.") from exc
        digest = hashlib.sha256()
        first_byte = -1
        try:
            before = os.fstat(fd)
            if not stat.S_ISREG(before.st_mode):
                raise JellyfinCatalogError("Placed destination is not a regular file.")
            with os.fdopen(fd, "rb", closefd=False) as source:
                while chunk := source.read(1024 * 1024):
                    if first_byte < 0:
                        first_byte = chunk[0]
                    digest.update(chunk)
            after = os.fstat(fd)
            if (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns) != (
                after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns,
            ):
                raise JellyfinCatalogError("Placed destination changed during readback verification.")
            return digest.hexdigest(), first_byte
        finally:
            os.close(fd)

    @staticmethod
    async def _read_bounded_json(response: httpx.Response, *, max_bytes: int) -> Any:
        content_length = response.headers.get("Content-Length")
        if content_length is not None:
            try:
                if int(content_length) > max_bytes:
                    raise JellyfinCatalogError("Jellyfin readback response exceeds its size limit.")
            except ValueError as exc:
                raise JellyfinCatalogError("Jellyfin readback has an invalid content length.") from exc
        body = bytearray()
        async for chunk in response.aiter_bytes():
            body.extend(chunk)
            if len(body) > max_bytes:
                raise JellyfinCatalogError("Jellyfin readback response exceeds its size limit.")
        try:
            return json.loads(body)
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise JellyfinCatalogError("Jellyfin readback response is not valid JSON.") from exc

    async def _sync(
        self, index: MediaIndex, principal_scope: str, *, since: datetime | None,
    ) -> SyncResult:
        """Commit after every page succeeds; only full scans reconcile removals."""
        seen: list[ProviderMediaItem] = []
        staging_buffer: list[ProviderMediaItem] = []
        generation_id: str | None = None
        latest_observation: datetime | None = None
        start = 0
        total: int | None = None
        checked_at = datetime.now(timezone.utc)
        revoked = False
        if since is None:
            index.cleanup_abandoned_scans(older_than=checked_at - timedelta(days=1))
        headers = {"Authorization": jellyfin_authorization_header(self.token)}
        params = {
            "UserId": self.user_id,
            "Recursive": "true",
            "IncludeItemTypes": "Movie,Series,Episode",
            "Fields": "ProductionYear," + ",".join(_JELLYFIN_CATALOG_METADATA_FIELDS),
        }
        if since is not None:
            params["MinDateLastSaved"] = since.astimezone(timezone.utc).isoformat()
        try:
            async with httpx.AsyncClient(
                timeout=self.timeout_seconds,
                follow_redirects=False,
                trust_env=False,
                transport=self.transport,
            ) as client:
                async with client.stream(
                    "GET", f"{self.origin}/Users/Me", headers=headers,
                ) as response:
                    if response.status_code in {401, 403}:
                        revoked = True
                        raise JellyfinCatalogError("Jellyfin catalog credential is rejected.")
                    if response.status_code >= 400:
                        raise JellyfinCatalogError(
                            f"Jellyfin catalog returned HTTP {response.status_code}."
                        )
                    viewer = await self._read_bounded_json(response, max_bytes=1024 * 1024)
                if not isinstance(viewer, dict) or viewer.get("Id") != self.user_id:
                    raise JellyfinCatalogError(
                        "Jellyfin credential is not bound to the intended viewer."
                    )
                while total is None or start < total:
                    page_params = {**params, "StartIndex": start, "Limit": self.page_size}
                    async with client.stream(
                        "GET", f"{self.origin}/Items", params=page_params, headers=headers,
                    ) as response:
                        if response.status_code in {401, 403}:
                            revoked = True
                            raise JellyfinCatalogError("Jellyfin catalog credential is rejected.")
                        if response.status_code >= 400:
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
                    if (
                        not isinstance(reported_total, int)
                        or isinstance(reported_total, bool)
                        or reported_total < 0
                    ):
                        raise JellyfinCatalogError("Jellyfin catalog page has no valid total count.")
                    if total is None:
                        total = reported_total
                        if total > self.max_items:
                            raise JellyfinCatalogError("Jellyfin catalog exceeds the configured item limit.")
                        if since is None:
                            generation_id = secrets.token_urlsafe(24)
                            index.begin_scan(
                                "jellyfin", principal_scope, generation_id, total,
                                started_at=checked_at,
                            )
                    elif reported_total != total:
                        raise JellyfinCatalogError("Jellyfin catalog changed during the paged snapshot.")
                    if len(page) > self.page_size or (total > start and not page):
                        raise JellyfinCatalogError("Jellyfin returned an inconsistent catalog page.")
                    converted = tuple(self._convert(item, principal_scope) for item in page)
                    for observed in converted:
                        saved_at = self._parse_timestamp(observed.raw_reference.get("DateLastSaved"))
                        if saved_at is not None and (latest_observation is None or saved_at > latest_observation):
                            latest_observation = saved_at
                    if generation_id is not None:
                        staging_buffer.extend(converted)
                        while len(staging_buffer) >= self.staging_batch_size:
                            batch = staging_buffer[:self.staging_batch_size]
                            del staging_buffer[:self.staging_batch_size]
                            index.stage_scan_page("jellyfin", principal_scope, generation_id, batch)
                    else:
                        seen.extend(converted)
                    start += len(page)
                    if start < total and start % self.page_size != 0:
                        raise JellyfinCatalogError("Jellyfin returned a short page before the catalog end.")
        except JellyfinCatalogError:
            if generation_id is not None:
                try:
                    index.discard_scan("jellyfin", principal_scope, generation_id)
                except CatalogError:
                    pass
            index.record_unavailable("jellyfin", principal_scope,
                                     revoked=revoked, checked_at=checked_at)
            raise
        except CatalogError:
            if generation_id is not None:
                try:
                    index.discard_scan("jellyfin", principal_scope, generation_id)
                except CatalogError:
                    pass
            raise
        except (httpx.HTTPError, ValueError, TypeError) as exc:
            if generation_id is not None:
                try:
                    index.discard_scan("jellyfin", principal_scope, generation_id)
                except CatalogError:
                    pass
            index.record_unavailable("jellyfin", principal_scope, checked_at=checked_at)
            raise JellyfinCatalogError("Jellyfin catalog is unavailable.") from exc

        watermark = max(checked_at, latest_observation or checked_at)
        if since is None:
            assert generation_id is not None
            try:
                if staging_buffer:
                    index.stage_scan_page("jellyfin", principal_scope, generation_id, staging_buffer)
                return index.publish_scan(
                    "jellyfin", principal_scope, generation_id,
                    cursor=watermark.isoformat(), checked_at=checked_at,
                )
            except CatalogError as exc:
                try:
                    index.discard_scan("jellyfin", principal_scope, generation_id)
                except CatalogError:
                    pass
                index.record_unavailable("jellyfin", principal_scope, checked_at=checked_at)
                raise JellyfinCatalogError("Jellyfin catalog generation could not be published.") from exc
        return index.sync(
            "jellyfin", principal_scope, seen,
            cursor=watermark.isoformat(), completed=True, full_scan=False,
            checked_at=checked_at,
        )

    @staticmethod
    def _parse_timestamp(value: Any) -> datetime | None:
        if not isinstance(value, str) or not value:
            return None
        try:
            parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
        except ValueError:
            return None
        if parsed.tzinfo is None or parsed.utcoffset() is None:
            return None
        return parsed.astimezone(timezone.utc)

    def _convert(self, item: Any, principal_scope: str) -> ProviderMediaItem:
        if not isinstance(item, dict):
            raise JellyfinCatalogError("Jellyfin returned a malformed catalog item.")
        provider_id, title, kind = item.get("Id"), item.get("Name"), item.get("Type")
        if not all(isinstance(value, str) and value.strip() for value in (provider_id, title, kind)):
            raise JellyfinCatalogError("Jellyfin item is missing its ID, title, or type.")
        if kind not in {"Movie", "Series", "Episode"}:
            raise JellyfinCatalogError("Jellyfin returned an unsupported catalog item type.")
        year = item.get("ProductionYear")
        if year is not None and (
            not isinstance(year, int) or isinstance(year, bool) or not 1800 <= year <= 3000
        ):
            year = None
        raw_provider_ids = item.get("ProviderIds") or {}
        if not isinstance(raw_provider_ids, dict):
            raise JellyfinCatalogError("Jellyfin provider IDs are malformed.")
        provider_ids = {
            key: value for key, value in raw_provider_ids.items()
            if isinstance(key, str) and key and key == key.strip()
            and isinstance(value, str) and value and value == value.strip()
        }
        raw = {
            key: item[key] for key in (
                "Id", "Type", "Name", "ProductionYear", *_JELLYFIN_CATALOG_METADATA_FIELDS,
            ) if key in item
        }
        revision_source = item.get("DateLastSaved")
        if isinstance(revision_source, str) and revision_source:
            revision = revision_source
        else:
            # DateCreated does not change when Jellyfin metadata is edited, and
            # some servers omit DateLastSaved entirely. In that case use a
            # deterministic fingerprint of the projected item metadata. User
            # playback progress is per-viewer state, not a source revision.
            revision_payload = {key: value for key, value in raw.items() if key != "UserData"}
            revision = hashlib.sha256(
                json.dumps(
                    revision_payload, sort_keys=True, separators=(",", ":"),
                ).encode(),
            ).hexdigest()
        return ProviderMediaItem(
            provider="jellyfin", provider_item_id=provider_id,
            principal_scope=principal_scope, title=title,
            media_type={"Movie": "movie", "Series": "series", "Episode": "episode"}[kind],
            release_year=year, provider_ids=provider_ids, raw_reference=raw,
            source_revision=revision,
        )
