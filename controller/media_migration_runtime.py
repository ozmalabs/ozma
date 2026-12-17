# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Operator-run, read-only Jellyfin media migration preflight."""

from __future__ import annotations

import asyncio
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
from typing import Any
import uuid

import httpx

if __package__:
    from .jellyfin_catalog import JellyfinCatalogAdapter
    from .media_index import MediaIndex
    from .media_migration import ViewerPrincipalMapping, collect_jellyfin_migration_preflight
else:
    from jellyfin_catalog import JellyfinCatalogAdapter
    from media_index import MediaIndex
    from media_migration import ViewerPrincipalMapping, collect_jellyfin_migration_preflight


_TOKEN_ENV_NAME = re.compile(r"[A-Z][A-Z0-9_]{1,127}\Z")
_MANIFEST_KEYS = {"version", "viewers", "required_metadata_fields"}
_VIEWER_KEYS = {"provider_user_id", "ozma_user_id", "principal_scope", "token_env", "file_roots"}
_FILE_ROOT_KEYS = {"root_id", "source_root", "local_root"}
_ARTWORK_TYPES = ("Primary", "Thumb", "Logo", "Art", "Banner", "Disc", "Box")
_ARTWORK_EXTENSIONS = {
    "image/jpeg": "jpg", "image/png": "png", "image/webp": "webp", "image/gif": "gif",
}
_MAX_MIGRATION_ARTWORK_BYTES = 256 * 1024 * 1024


def _private_json_file(path_value: str, *, label: str, max_bytes: int) -> Any:
    contents = _private_file_bytes(path_value, label=label, max_bytes=max_bytes)
    try:
        return json.loads(contents)
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ValueError(f"{label} is not valid JSON.") from exc


def _private_file_bytes(path_value: str, *, label: str, max_bytes: int) -> bytes:
    path = Path(path_value).expanduser()
    if not path.is_absolute():
        raise ValueError(f"{label} path must be absolute.")
    fd = None
    try:
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
        metadata = os.fstat(fd)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o077:
            raise ValueError(f"{label} must be a private regular file.")
        if metadata.st_size > max_bytes:
            raise ValueError(f"{label} exceeds its size limit.")
        with os.fdopen(fd, "rb", closefd=False) as stream:
            contents = stream.read(max_bytes + 1)
        if len(contents) > max_bytes:
            raise ValueError(f"{label} exceeds its size limit.")
        after = os.fstat(fd)
        if (metadata.st_dev, metadata.st_ino, metadata.st_size, metadata.st_mtime_ns) != (
            after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns,
        ):
            raise ValueError(f"{label} changed while it was being read.")
    except OSError as exc:
        raise ValueError(f"{label} is unavailable.") from exc
    finally:
        if fd is not None:
            os.close(fd)
    return contents


def _migration_artwork_requests(
    entity_type: str, entity_id: str, principal_scope: str, raw: dict[str, Any],
) -> list[tuple[str, str, str, int, str]]:
    requests: list[tuple[str, str, str, int, str]] = []
    tags = raw.get("ImageTags")
    if isinstance(tags, dict):
        for image_type in _ARTWORK_TYPES:
            tag = tags.get(image_type)
            if isinstance(tag, str) and tag:
                requests.append((entity_type, entity_id, image_type, 0, principal_scope))
    backdrops = raw.get("BackdropImageTags")
    if isinstance(backdrops, list):
        for image_index, tag in enumerate(backdrops[:4]):
            if isinstance(tag, str) and tag:
                requests.append((entity_type, entity_id, "Backdrop", image_index, principal_scope))
    return requests


def _prepare_private_artwork_root(path_value: str) -> Path:
    path = Path(path_value).expanduser()
    if not path.is_absolute():
        raise ValueError("OZMA_MEDIA_ARTWORK_ROOT must be absolute.")
    try:
        path.mkdir(mode=0o700, parents=True, exist_ok=True)
        info = path.lstat()
        if not stat.S_ISDIR(info.st_mode) or stat.S_ISLNK(info.st_mode) or info.st_mode & 0o077:
            raise ValueError("Artwork root must be a private real directory with mode 0700 or stricter.")
        return path.resolve(strict=True)
    except OSError as exc:
        raise ValueError("Artwork root is unavailable.") from exc


def _store_migration_artwork(root: Path, content: bytes, content_type: str, digest: str) -> str:
    extension = _ARTWORK_EXTENSIONS.get(content_type)
    if extension is None or hashlib.sha256(content).hexdigest() != digest:
        raise ValueError("Migration artwork content failed its storage verification.")
    relative = f"{digest[:2]}/{digest}.{extension}"
    directory = root / digest[:2]
    try:
        directory.mkdir(mode=0o700, exist_ok=True)
        info = directory.lstat()
        if not stat.S_ISDIR(info.st_mode) or stat.S_ISLNK(info.st_mode) or info.st_mode & 0o077:
            raise ValueError("Artwork content directory is not private.")
        target = directory / f"{digest}.{extension}"
        try:
            fd = os.open(target, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0), 0o600)
        except FileExistsError:
            target_info = target.lstat()
            if not stat.S_ISREG(target_info.st_mode) or stat.S_ISLNK(target_info.st_mode):
                raise ValueError("Existing artwork content is not a regular file.")
            existing = target.read_bytes()
            if hashlib.sha256(existing).hexdigest() != digest:
                raise ValueError("Existing artwork content failed its digest check.")
            return relative
        try:
            with os.fdopen(fd, "wb") as stream:
                stream.write(content)
                stream.flush()
                os.fsync(stream.fileno())
        except BaseException:
            try:
                target.unlink()
            except OSError:
                pass
            raise
    except OSError as exc:
        raise ValueError("Migration artwork could not be stored safely.") from exc
    return relative


def _load_migration_manifest(path_value: str) -> tuple[
    tuple[dict[str, Any], ...], tuple[str, ...],
]:
    payload = _private_json_file(path_value, label="Media migration manifest", max_bytes=1024 * 1024)
    if not isinstance(payload, dict) or set(payload) != _MANIFEST_KEYS or payload.get("version") != 1:
        raise ValueError("Media migration manifest schema is invalid.")
    viewers = payload.get("viewers")
    required_fields = payload.get("required_metadata_fields")
    if (
        not isinstance(viewers, list) or not 1 <= len(viewers) <= 1000
        or not isinstance(required_fields, list) or not required_fields
        or any(not isinstance(field, str) or not field for field in required_fields)
    ):
        raise ValueError("Media migration manifest requires viewers and metadata fields.")
    normalized: list[dict[str, Any]] = []
    seen_ids: set[str] = set()
    for entry in viewers:
        if not isinstance(entry, dict) or set(entry) != _VIEWER_KEYS:
            raise ValueError("Media migration viewer entry has unsupported fields.")
        if not isinstance(entry["token_env"], str) or not _TOKEN_ENV_NAME.fullmatch(entry["token_env"]):
            raise ValueError("Media migration token_env must name an environment variable.")
        file_roots = entry["file_roots"]
        if not isinstance(file_roots, list) or not 1 <= len(file_roots) <= 64:
            raise ValueError("Each migration viewer needs 1 to 64 file root mappings.")
        normalized_roots: list[dict[str, str]] = []
        seen_root_ids: set[str] = set()
        for root in file_roots:
            if not isinstance(root, dict) or set(root) != _FILE_ROOT_KEYS:
                raise ValueError("Media migration file root entry has unsupported fields.")
            if any(not isinstance(root[key], str) or not root[key].strip()
                   for key in _FILE_ROOT_KEYS):
                raise ValueError("Media migration file root fields must be non-empty strings.")
            root_id = root["root_id"]
            if not re.fullmatch(r"[A-Za-z0-9._-]{1,64}", root_id) or root_id in seen_root_ids:
                raise ValueError("Media migration root ID is invalid or duplicated.")
            seen_root_ids.add(root_id)
            source_root, local_root = Path(root["source_root"]), Path(root["local_root"])
            if (
                not source_root.is_absolute() or ".." in source_root.parts
                or not local_root.is_absolute()
            ):
                raise ValueError("Media migration file root paths must be absolute and normalized.")
            normalized_roots.append({
                "root_id": root_id,
                "source_root": str(source_root),
                "local_root": str(local_root),
            })
        mapping = ViewerPrincipalMapping(
            entry["provider_user_id"], entry["ozma_user_id"], entry["principal_scope"],
        )
        if mapping.provider_user_id.casefold() in seen_ids:
            raise ValueError("Media migration manifest contains duplicate viewer IDs.")
        seen_ids.add(mapping.provider_user_id.casefold())
        normalized.append({
            "provider_user_id": mapping.provider_user_id,
            "ozma_user_id": mapping.ozma_user_id,
            "principal_scope": mapping.principal_scope,
            "token_env": entry["token_env"],
            "file_roots": normalized_roots,
        })
    return tuple(normalized), tuple(sorted(set(required_fields)))


def _load_ozma_user_ids(path_value: str) -> tuple[str, ...]:
    payload = _private_json_file(path_value, label="Ozma user database", max_bytes=4 * 1024 * 1024)
    if not isinstance(payload, dict) or not isinstance(payload.get("users"), list):
        raise ValueError("Ozma user database is malformed.")
    ids: list[str] = []
    for user in payload["users"]:
        if not isinstance(user, dict) or not isinstance(user.get("id"), str):
            raise ValueError("Ozma user database contains a malformed account.")
        ids.append(user["id"])
    return tuple(ids)


async def run_jellyfin_migration_import(
    environ: dict[str, str] | None = None,
    *,
    apply: bool = False,
    controller_dir: str | Path | None = None,
    transport: httpx.AsyncBaseTransport | None = None,
) -> dict[str, Any]:
    """Prepare or persist an in-place Jellyfin catalog and file adoption.

    The read-only preflight must be ready before import. Source files are only
    opened and hashed; the durable index stores root-relative references and
    always marks adopted files shared. Applying requires a separate backup.
    """
    env = os.environ if environ is None else environ
    base_dir = Path(controller_dir) if controller_dir is not None else Path(__file__).resolve().parent
    manifest_path_value = env.get("OZMA_MEDIA_MIGRATION_MANIFEST", "").strip()
    if not manifest_path_value:
        raise ValueError("Migration import requires OZMA_MEDIA_MIGRATION_MANIFEST.")
    users_path = env.get("OZMA_USERS_PATH", str(base_dir / "users.json")).strip()
    manifest_bytes = _private_file_bytes(
        manifest_path_value, label="Media migration manifest", max_bytes=1024 * 1024,
    )
    ozma_user_ids = _load_ozma_user_ids(users_path)
    preflight = await run_jellyfin_migration_preflight(
        env, controller_dir=controller_dir, transport=transport,
    )
    if (
        _private_file_bytes(manifest_path_value, label="Media migration manifest", max_bytes=1024 * 1024)
        != manifest_bytes
        or _load_ozma_user_ids(users_path) != ozma_user_ids
    ):
        raise ValueError("Migration manifest or Ozma account inventory changed during preflight.")
    if not preflight.get("ready_for_cutover"):
        return {**preflight, "import": {"ready": False, "applied": False}}
    index_path_value = env.get("OZMA_MEDIA_MIGRATION_INDEX_PATH", "").strip()
    manifest_path_value = env.get("OZMA_MEDIA_MIGRATION_MANIFEST", "").strip()
    production_path_value = env.get("OZMA_MEDIA_INDEX_PATH", "").strip()
    if not index_path_value or not manifest_path_value:
        raise ValueError("Migration import requires its manifest and staging index settings.")
    staging_path = Path(index_path_value).expanduser().resolve(strict=True)
    if production_path_value:
        production_path = Path(production_path_value).expanduser()
        if not production_path.is_absolute():
            raise ValueError("OZMA_MEDIA_INDEX_PATH must be absolute.")
        if staging_path == production_path.resolve(strict=False):
            raise ValueError("Migration import requires an isolated staging index.")
    manifest, _required_fields = _load_migration_manifest(manifest_path_value)
    origin = env["OZMA_JELLYFIN_URL"].strip()
    staging_index = MediaIndex(staging_path)
    mappings: list[dict[str, Any]] = []
    root_mappings: list[dict[str, str]] = []
    imported_items: list[dict[str, Any]] = []
    adoptions: list[dict[str, Any]] = []
    imported_collections: list[dict[str, Any]] = []
    artwork_payloads: list[tuple[dict[str, Any], bytes]] = []
    artwork_total_bytes = 0
    seen_scopes: set[str] = set()
    for entry in manifest:
        token = env.get(entry["token_env"], "").strip()
        if not token:
            raise ValueError("A viewer credential disappeared during migration import.")
        adapter = JellyfinCatalogAdapter(
            origin, token, entry["provider_user_id"], transport=transport,
        )
        collections = await adapter.inspect_migration_collections()
        scope = entry["principal_scope"]
        if scope in seen_scopes:
            raise ValueError("Migration import contains duplicate viewer scopes.")
        seen_scopes.add(scope)
        mappings.append({
            "provider_user_id": entry["provider_user_id"],
            "ozma_user_id": entry["ozma_user_id"],
            "principal_scope": scope,
        })
        root_mappings.extend({
            "principal_scope": scope,
            "root_id": root["root_id"],
            "local_root": root["local_root"],
        } for root in entry["file_roots"])
        catalog_items: list[dict[str, Any]] = []
        cursor = None
        while True:
            page = staging_index.browse_page(
                scope, provider="jellyfin", include_stale=False, limit=1000, cursor=cursor,
            )
            for row in page.items:
                catalog_items.append({
                    key: row[key] for key in (
                        "principal_scope", "provider_item_id", "title", "media_type", "release_year",
                        "provider_ids", "raw_reference", "source_revision", "observed_at",
                    )
                })
            cursor = page.next_cursor
            if cursor is None:
                break
        candidates = await adapter.inspect_migration_adoption_candidates({
            root["root_id"]: (Path(root["source_root"]), Path(root["local_root"]))
            for root in entry["file_roots"]
        })
        catalog_by_id = {row["provider_item_id"]: row for row in catalog_items}
        file_items = [row for row in catalog_items if row["media_type"] in {"movie", "episode"}]
        if len(candidates) != len(file_items) or len(catalog_by_id) != len(catalog_items):
            raise ValueError("Staging catalog and Jellyfin file inventory changed during import collection.")
        for collection in collections:
            members = collection["member_provider_item_ids"]
            if any(member not in catalog_by_id for member in members):
                raise ValueError("A collection member is missing from the viewer's staged catalog.")
            imported_collections.append({
                "principal_scope": scope,
                **collection,
            })
        for candidate in candidates:
            catalog_item = catalog_by_id.get(candidate["provider_item_id"])
            if catalog_item is None or catalog_item["media_type"] not in {"movie", "episode"}:
                raise ValueError("A mapped file no longer matches a fresh staged catalog item.")
            media_path = Path(candidate["local_path"])
            try:
                before = media_path.lstat()
                if not stat.S_ISREG(before.st_mode) or stat.S_ISLNK(before.st_mode):
                    raise ValueError("An adopted file changed type during import collection.")
                if (
                    before.st_dev != candidate["device"] or before.st_ino != candidate["inode"]
                    or before.st_size != candidate["size_bytes"]
                    or before.st_mtime_ns != candidate["modified_ns"]
                ):
                    raise ValueError("An adopted file changed during import collection.")
                content_sha256, _first_byte = adapter.hash_stable_local_file(media_path)
                after = media_path.lstat()
                if (
                    before.st_dev != after.st_dev or before.st_ino != after.st_ino
                    or before.st_size != after.st_size or before.st_mtime_ns != after.st_mtime_ns
                ):
                    raise ValueError("An adopted file changed while it was hashed.")
            except OSError as exc:
                raise ValueError("An adopted file became unavailable during import collection.") from exc
            adoptions.append({
                "principal_scope": scope,
                "provider_item_id": candidate["provider_item_id"],
                "root_id": candidate["root_id"],
                "relative_path": candidate["relative_path"],
                "size_bytes": candidate["size_bytes"],
                "source_revision": catalog_item["source_revision"],
                "content_sha256": content_sha256,
            })
        verified_candidates = await adapter.inspect_migration_adoption_candidates({
            root["root_id"]: (Path(root["source_root"]), Path(root["local_root"]))
            for root in entry["file_roots"]
        })
        candidate_identity = lambda row: (
            row["provider_item_id"], row["root_id"], row["relative_path"],
            row["size_bytes"], row["device"], row["inode"], row["modified_ns"],
        )
        if [candidate_identity(row) for row in verified_candidates] != [
            candidate_identity(row) for row in candidates
        ]:
            raise ValueError("Jellyfin file inventory changed while migration files were being hashed.")
        verified_collections = await adapter.inspect_migration_collections()
        if verified_collections != collections:
            raise ValueError("Jellyfin collections changed while migration files were being hashed.")
        await adapter.sync(staging_index, scope)
        verified_catalog: list[dict[str, Any]] = []
        cursor = None
        while True:
            page = staging_index.browse_page(
                scope, provider="jellyfin", include_stale=False, limit=1000, cursor=cursor,
            )
            for row in page.items:
                verified_catalog.append({
                    key: row[key] for key in (
                        "principal_scope", "provider_item_id", "title", "media_type", "release_year",
                        "provider_ids", "raw_reference", "source_revision", "observed_at",
                    )
                })
            cursor = page.next_cursor
            if cursor is None:
                break
        comparable = lambda row: {
            key: row[key] for key in (
                "principal_scope", "provider_item_id", "title", "media_type", "release_year",
                "provider_ids", "raw_reference", "source_revision",
            )
        }
        if sorted(map(comparable, catalog_items), key=lambda row: row["provider_item_id"]) != sorted(
            map(comparable, verified_catalog), key=lambda row: row["provider_item_id"],
        ):
            raise ValueError("Jellyfin catalog changed while migration files were being hashed.")
        verified_profile = await adapter.inspect_viewer_migration_profile()
        preflight_profile = next(
            row for row in preflight["viewers"]
            if row["provider_user_id"].casefold() == entry["provider_user_id"].casefold()
        )
        if (
            verified_profile["display_name"] != preflight_profile["display_name"]
            or verified_profile["permissions"] != preflight_profile["permissions"]
            or verified_profile["library_access"] != preflight_profile["library_access"]
        ):
            raise ValueError("Jellyfin viewer identity or permissions changed during migration import collection.")
        if verified_profile["library_access"] is None:
            raise ValueError("Jellyfin viewer library access could not be observed safely.")
        mappings[-1]["library_access"] = verified_profile["library_access"]
        imported_items.extend(verified_catalog)
        artwork_entities = [
            ("item", row["provider_item_id"], row["raw_reference"])
            for row in verified_catalog
        ] + [
            ("collection", row["collection_id"], row["raw_reference"])
            for row in collections
        ]
        for entity_type, entity_id, raw_reference in artwork_entities:
            requests = _migration_artwork_requests(entity_type, entity_id, scope, raw_reference)
            if len(artwork_payloads) + len(requests) > 100_000:
                raise ValueError("Migration artwork inventory exceeds its supported bound.")
            for _kind, requested_id, image_type, image_index, requested_scope in requests:
                content, content_type = await adapter.fetch_migration_artwork(
                    requested_id, image_type, image_index=image_index,
                )
                artwork_total_bytes += len(content)
                if artwork_total_bytes > _MAX_MIGRATION_ARTWORK_BYTES:
                    raise ValueError("Migration artwork exceeds the aggregate transfer limit.")
                digest = hashlib.sha256(content).hexdigest()
                extension = _ARTWORK_EXTENSIONS[content_type]
                artwork_payloads.append(({
                    "principal_scope": requested_scope, "entity_type": entity_type,
                    "entity_id": requested_id, "image_type": image_type,
                    "image_index": image_index, "relative_path": f"{digest[:2]}/{digest}.{extension}",
                    "content_type": content_type, "size_bytes": len(content), "sha256": digest,
                }, content))

    admin = JellyfinCatalogAdapter(
        origin, env["OZMA_JELLYFIN_ADMIN_API_KEY"].strip(),
        env["OZMA_JELLYFIN_ADMIN_USER_ID"].strip(), transport=transport,
    )
    final_inventory = await admin.inspect_jellyfin_viewer_inventory()
    expected_viewers = tuple(sorted(
        row["provider_user_id"].casefold() for row in preflight["provider_viewer_inventory"]
    ))
    if tuple(sorted(row["provider_user_id"].casefold() for row in final_inventory)) != expected_viewers:
        raise ValueError("Jellyfin viewer inventory changed during migration import collection.")
    if (
        _private_file_bytes(manifest_path_value, label="Media migration manifest", max_bytes=1024 * 1024)
        != manifest_bytes
        or _load_ozma_user_ids(users_path) != ozma_user_ids
    ):
        raise ValueError("Migration manifest or Ozma account inventory changed during import collection.")
    migration_id = str(uuid.uuid4())
    manifest_digest = hashlib.sha256(manifest_bytes).hexdigest()
    report = {
        **preflight,
        "import": {
            "ready": True,
            "applied": False,
            "migration_id": migration_id,
            "viewer_count": len(mappings),
            "catalog_item_count": len(imported_items),
            "adopted_asset_count": len(adoptions),
            "collection_count": len(imported_collections),
            "collection_membership_count": sum(
                len(row["member_provider_item_ids"]) for row in imported_collections
            ),
            "artwork_count": len(artwork_payloads),
            "artwork_bytes": artwork_total_bytes,
            "file_bytes_hashed": sum(row["size_bytes"] for row in adoptions),
            "source_files_modified": False,
            "ownership": "shared",
            "retirement_eligible": False,
        },
    }
    if not apply:
        return report
    if not production_path_value:
        raise ValueError("Applying migration import requires OZMA_MEDIA_INDEX_PATH.")
    backup_path_value = env.get("OZMA_MEDIA_MIGRATION_BACKUP_PATH", "").strip()
    if not backup_path_value:
        raise ValueError("Applying migration import requires a new OZMA_MEDIA_MIGRATION_BACKUP_PATH.")
    production_path = Path(production_path_value).expanduser()
    backup_path = Path(backup_path_value).expanduser()
    if not production_path.is_absolute() or not backup_path.is_absolute():
        raise ValueError("Migration production and backup paths must be absolute.")
    if backup_path.resolve(strict=False) in {
        production_path.resolve(strict=False), staging_path,
    }:
        raise ValueError("Migration backup must be distinct from both indexes.")
    production_index = MediaIndex(production_path)
    production_index.backup(backup_path)
    artwork_root_value = env.get("OZMA_MEDIA_ARTWORK_ROOT", "").strip()
    artwork_root = None
    if artwork_payloads:
        if not artwork_root_value:
            raise ValueError("Applying artwork migration requires OZMA_MEDIA_ARTWORK_ROOT.")
        artwork_root = _prepare_private_artwork_root(artwork_root_value)
    imported_artworks = []
    for artwork, content in artwork_payloads:
        if artwork_root is None:
            raise ValueError("Migration artwork root is unavailable.")
        _store_migration_artwork(artwork_root, content, artwork["content_type"], artwork["sha256"])
        imported_artworks.append(artwork)
    applied_counts = production_index.record_migration_import(
        migration_id, manifest_digest, mappings, adoptions, imported_items, root_mappings,
        imported_collections, imported_artworks,
    )
    report["import"].update(applied=True, backup_created=True, **applied_counts)
    return report


async def run_jellyfin_migration_preflight(
    environ: dict[str, str] | None = None,
    *,
    controller_dir: str | Path | None = None,
    transport: httpx.AsyncBaseTransport | None = None,
) -> dict[str, Any]:
    """Sync into an isolated index and return a credential-free cutover report."""
    env = os.environ if environ is None else environ
    base_dir = Path(controller_dir) if controller_dir is not None else Path(__file__).resolve().parent
    required = (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_ADMIN_API_KEY", "OZMA_JELLYFIN_ADMIN_USER_ID",
        "OZMA_MEDIA_MIGRATION_MANIFEST", "OZMA_MEDIA_MIGRATION_INDEX_PATH",
    )
    values = {name: env.get(name, "").strip() for name in required}
    missing = [name for name, value in values.items() if not value]
    if missing:
        raise ValueError("Migration preflight is missing required settings: " + ", ".join(missing))
    index_path = Path(values["OZMA_MEDIA_MIGRATION_INDEX_PATH"]).expanduser()
    if not index_path.is_absolute():
        raise ValueError("OZMA_MEDIA_MIGRATION_INDEX_PATH must be absolute.")
    production_path = env.get("OZMA_MEDIA_INDEX_PATH", "").strip()
    if production_path:
        if not Path(production_path).expanduser().is_absolute():
            raise ValueError("OZMA_MEDIA_INDEX_PATH must be absolute when configured.")
        if index_path.resolve() == Path(production_path).expanduser().resolve():
            raise ValueError("Migration preflight requires an isolated index path.")

    manifest, required_fields = _load_migration_manifest(values["OZMA_MEDIA_MIGRATION_MANIFEST"])
    users_path = env.get("OZMA_USERS_PATH", str(base_dir / "users.json")).strip()
    ozma_user_ids = _load_ozma_user_ids(users_path)
    origin = values["OZMA_JELLYFIN_URL"]
    admin = JellyfinCatalogAdapter(
        origin, values["OZMA_JELLYFIN_ADMIN_API_KEY"],
        values["OZMA_JELLYFIN_ADMIN_USER_ID"], transport=transport,
    )
    bindings = []
    mappings = []
    file_roots_by_viewer: dict[str, dict[str, tuple[Path, Path]]] = {}
    for entry in manifest:
        token = env.get(entry["token_env"], "").strip()
        if not token:
            raise ValueError(f"Migration viewer credential is missing from {entry['token_env']}.")
        adapter = JellyfinCatalogAdapter(
            origin, token, entry["provider_user_id"], transport=transport,
        )
        bindings.append((adapter, entry["principal_scope"]))
        mappings.append(ViewerPrincipalMapping(
            entry["provider_user_id"], entry["ozma_user_id"], entry["principal_scope"],
        ))
        file_roots_by_viewer[entry["provider_user_id"].casefold()] = {
            root["root_id"]: (Path(root["source_root"]), Path(root["local_root"]))
            for root in entry["file_roots"]
        }

    index = MediaIndex(index_path)
    for adapter, scope in bindings:
        await adapter.sync(index, scope)
    return await collect_jellyfin_migration_preflight(
        bindings, mappings, index, ozma_user_ids,
        inventory_adapter=admin,
        file_roots_by_viewer=file_roots_by_viewer,
        required_metadata_fields=required_fields,
    )


def main() -> int:
    argparse.ArgumentParser(description=__doc__).parse_args()
    try:
        report = asyncio.run(run_jellyfin_migration_preflight())
    except Exception as exc:
        # Keep HTTP exception bodies, URLs, and secret values out of CLI output.
        print(f"Migration preflight failed: {type(exc).__name__}: {exc}")
        return 2
    print(json.dumps(report, sort_keys=True, indent=2))
    return 0 if report["ready_for_cutover"] else 1


def import_main() -> int:
    parser = argparse.ArgumentParser(description="Dry-run or apply an in-place Jellyfin media import.")
    parser.add_argument("--apply", action="store_true", help="Back up and persist the ready import into OZMA_MEDIA_INDEX_PATH.")
    args = parser.parse_args()
    try:
        report = asyncio.run(run_jellyfin_migration_import(apply=args.apply))
    except Exception as exc:
        # Provider exceptions and filesystem errors may contain URLs or paths.
        print(f"Migration import failed: {type(exc).__name__}")
        return 2
    print(json.dumps(report, sort_keys=True, indent=2))
    if not report.get("ready_for_cutover"):
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
