#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Verify Ozma viewer-progress reconciliation across a Jellyfin file move."""

from __future__ import annotations

from datetime import datetime
import hashlib
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
import uuid

import requests

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from scripts.qualify_jellyfin_delta_selectivity import (
    AUTH_SCHEME,
    LIBRARY_ROOT,
    auth_viewer,
    refresh_library,
    remove_exact_item,
)
from scripts.qualify_live_seerr_continuation import (
    MEDIA_BYTES, MEDIA_NAME, TMDB_ID, TITLE, stage_blender_sample,
)
from controller.media_index import MediaIndex


def save_evidence(report: dict[str, object]) -> Path:
    directory = Path.home() / ".config/ozma/media-qualification/evidence/jellyfin-migration-move-2026-12-15"
    directory.mkdir(parents=True, exist_ok=True, mode=0o700)
    path = directory / "report-progress-reconciliation.json"
    path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    path.chmod(0o600)
    return path


def query_items(
    origin: str, user_id: str | None, headers: dict[str, str], title: str,
) -> list[dict]:
    path = f"/Users/{user_id}/Items" if user_id else "/Items"
    response = requests.get(
        origin + path,
        headers=headers,
        params={
            "Recursive": "true", "SearchTerm": title,
            "IncludeItemTypes": "Movie", "Limit": 20,
            "Fields": "Path,ProviderIds,UserData,RunTimeTicks,ProductionYear,Overview,Genres,Tags",
        },
        timeout=20,
    )
    response.raise_for_status()
    return response.json().get("Items", [])


def local_provider_path(value: str | None) -> Path | None:
    if not value:
        return None
    mappings = json.loads(os.environ.get("OZMA_JELLYFIN_PATH_MAPPINGS", "{}"))
    provider_path = Path(value)
    for server_root, local_root in sorted(
        mappings.items(), key=lambda pair: len(pair[0]), reverse=True,
    ):
        server = Path(server_root)
        try:
            relative = provider_path.relative_to(server)
        except ValueError:
            continue
        return Path(local_root) / relative
    return provider_path


def record_live_migration_import(
    index: MediaIndex, row: dict, media_path: Path, viewer_id: str,
    ozma_user_id: str, scope: str,
) -> dict:
    provider_item_id = str(row["Id"])
    provider_ids = row.get("ProviderIds") or {}
    raw = {
        key: row[key] for key in (
            "Id", "Name", "Type", "ProductionYear", "Overview", "Genres", "Tags",
            "ProviderIds", "RunTimeTicks", "UserData",
        ) if key in row
    }
    source_revision = hashlib.sha256(
        json.dumps(raw, sort_keys=True, separators=(",", ":")).encode(),
    ).hexdigest()
    digest = hashlib.sha256()
    with media_path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    content_sha256 = digest.hexdigest()
    item = {
        "principal_scope": scope,
        "provider_item_id": provider_item_id,
        "title": row["Name"],
        "media_type": "movie",
        "release_year": row.get("ProductionYear"),
        "provider_ids": provider_ids,
        "raw_reference": raw,
        "source_revision": source_revision,
        "observed_at": datetime.now().astimezone().isoformat(),
    }
    asset = {
        "principal_scope": scope,
        "provider_item_id": provider_item_id,
        "root_id": "movies",
        "relative_path": media_path.relative_to(LIBRARY_ROOT).as_posix(),
        "size_bytes": media_path.stat().st_size,
        "source_revision": source_revision,
        "content_sha256": content_sha256,
    }
    mapping = {
        "provider_user_id": viewer_id,
        "ozma_user_id": ozma_user_id,
        "principal_scope": scope,
    }
    roots = [{
        "principal_scope": scope, "root_id": "movies", "local_root": str(LIBRARY_ROOT),
    }]
    manifest_hash = hashlib.sha256(
        json.dumps({"mapping": mapping, "item": item, "asset": asset}, sort_keys=True).encode(),
    ).hexdigest()
    return index.record_migration_import(
        str(uuid.uuid4()), manifest_hash, [mapping], [asset], [item], roots, [],
    )


def main() -> None:
    required = (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_ADMIN_API_KEY", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD",
    )
    if any(not os.environ.get(name) for name in required):
        raise SystemExit("Load the private media qualification credentials first.")
    fixture = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if fixture.stat().st_mode & 0o777 != 0o600:
        raise RuntimeError("Credential fixture permissions are not 0600")
    if not LIBRARY_ROOT.is_dir() or any(LIBRARY_ROOT.iterdir()):
        raise RuntimeError("The isolated qualification library must be empty")

    origin = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    viewer_id = os.environ["OZMA_JELLYFIN_USER_ID"]
    admin_auth = AUTH_SCHEME + f', Token="{os.environ["OZMA_JELLYFIN_ADMIN_API_KEY"]}"'
    viewer_token = auth_viewer(
        origin,
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
    )
    viewer_auth = {"Authorization": AUTH_SCHEME + f', Token="{viewer_token}"'}
    run_id = datetime.now().astimezone().strftime("%Y%m%d%H%M%S")
    title = TITLE
    source_dir = LIBRARY_ROOT / f"Ozma Migration Move {run_id}"
    moved_dir = LIBRARY_ROOT / f"Ozma Migration Move {run_id} Moved"
    source_path = source_dir / MEDIA_NAME
    moved_path = moved_dir / source_path.name
    item_id: str | None = None
    original_userdata: dict = {}
    report: dict[str, object] = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": "live Jellyfin file move and Ozma viewer-progress reconciliation",
        "title": title,
        "tmdb_id": TMDB_ID,
        "sample_bytes_expected": MEDIA_BYTES,
        "progress_test_seconds": 8,
        "cleanup": {},
    }
    work_id = f"movie:tmdb:{TMDB_ID}"
    scope = f"migration-qualification:{viewer_id}"
    ozma_user_id = os.environ["OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID"]
    index_dir = Path(tempfile.mkdtemp(prefix="ozma-jellyfin-migration-index-"))
    index_path = index_dir / "media.sqlite"
    index = MediaIndex(index_path)
    error: str | None = None
    try:
        server_info = requests.get(origin + "/System/Info/Public", timeout=20)
        server_info.raise_for_status()
        report["jellyfin_version"] = server_info.json().get("Version")
        if not report["jellyfin_version"]:
            raise RuntimeError("Jellyfin did not report its server version")
        existing_rows = (
            query_items(origin, viewer_id, viewer_auth, title)
            + query_items(origin, None, {"Authorization": admin_auth}, title)
        )
        if any(row.get("Name") == title
               or str((row.get("ProviderIds") or {}).get("Tmdb")) == str(TMDB_ID)
               for row in existing_rows):
            raise RuntimeError("Big Buck Bunny or its TMDB identity already exists")
        report["sample_download"] = stage_blender_sample(source_path)
        report["sample_bytes"] = source_path.stat().st_size
        report["library_refresh_status"] = refresh_library(origin, admin_auth)
        deadline = time.monotonic() + 90
        indexed: dict | None = None
        while time.monotonic() < deadline:
            rows = query_items(origin, viewer_id, viewer_auth, title)
            exact = [row for row in rows if row.get("Name") == title
                     and str((row.get("ProviderIds") or {}).get("Tmdb")) == str(TMDB_ID)]
            if len(exact) == 1:
                indexed = exact[0]
                break
            if len(exact) > 1:
                raise RuntimeError("Jellyfin indexed duplicate qualification movies")
            time.sleep(1)
        if indexed is None:
            raise RuntimeError("Jellyfin did not index the viewer-scoped qualification item")
        item_id = str(indexed["Id"])
        report["item_id_before"] = item_id
        report["path_before_matches"] = local_provider_path(indexed.get("Path")) == source_path
        report["provider_ids_before"] = indexed.get("ProviderIds") or {}
        original_userdata = indexed.get("UserData") or {}
        report["userdata_before"] = {
            key: original_userdata.get(key)
            for key in ("PlaybackPositionTicks", "Played", "PlayCount", "IsFavorite", "Likes")
            if key in original_userdata
        }

        imported_before = record_live_migration_import(
            index, indexed, source_path, viewer_id, ozma_user_id, scope,
        )
        report["ozma_import_before"] = imported_before
        report["ozma_progress_seed"] = index.save_playback_progress(
            scope, work_id, f"jellyfin:{item_id}", 8_000,
            max(8_000, int(indexed.get("RunTimeTicks") or 0) // 10_000),
        )

        progress_ticks = 80_000_000
        progress = requests.post(
            origin + f"/UserItems/{item_id}/UserData",
            headers={**viewer_auth, "Content-Type": "application/json"},
            params={"userId": viewer_id},
            json={
                "ItemId": item_id,
                "PlaybackPositionTicks": progress_ticks,
                "Played": False,
                "PlayCount": int(original_userdata.get("PlayCount") or 0),
                "IsFavorite": bool(original_userdata.get("IsFavorite") or False),
            },
            timeout=20,
        )
        progress.raise_for_status()
        report["progress_write_status"] = progress.status_code
        readback = requests.get(
            origin + f"/Users/{viewer_id}/Items/{item_id}",
            headers=viewer_auth,
            params={"Fields": "Path,ProviderIds,UserData,RunTimeTicks,ProductionYear,Overview,Genres,Tags"},
            timeout=20,
        )
        readback.raise_for_status()
        before_move = readback.json()
        report["progress_ticks_before_move"] = (
            before_move.get("UserData") or {}
        ).get("PlaybackPositionTicks")
        if report["progress_ticks_before_move"] != progress_ticks:
            raise RuntimeError("Jellyfin did not read back the seeded viewer progress")

        source_dir.rename(moved_dir)
        report["filesystem_move_completed"] = moved_path.is_file()
        report["move_refresh_status"] = refresh_library(origin, admin_auth)
        deadline = time.monotonic() + 90
        after_move: dict | None = None
        while time.monotonic() < deadline:
            candidates = [row for row in query_items(origin, viewer_id, viewer_auth, title)
                          if row.get("Name") == title]
            moved = [row for row in candidates
                     if local_provider_path(row.get("Path")) == moved_path]
            old = [row for row in candidates
                   if local_provider_path(row.get("Path")) == source_path]
            if len(moved) == 1 and not old:
                after_move = moved[0]
                break
            if len(candidates) > 1:
                raise RuntimeError("Jellyfin exposed duplicate old/new items after the move")
            time.sleep(1)
        if after_move is None:
            raise RuntimeError("Jellyfin did not reconcile the moved file to its new path")
        report["item_id_after"] = after_move.get("Id")
        report["item_id_preserved"] = str(after_move.get("Id")) == item_id
        userdata_after = after_move.get("UserData") or {}
        report["progress_ticks_after"] = userdata_after.get("PlaybackPositionTicks")
        report["progress_preserved"] = userdata_after.get("PlaybackPositionTicks") == progress_ticks
        report["played_state_preserved"] = userdata_after.get("Played") is False
        report["provider_ids_after"] = after_move.get("ProviderIds") or {}
        report["provider_progress_reset"] = userdata_after.get("PlaybackPositionTicks", 0) == 0
        report["provider_ids_preserved"] = report["provider_ids_before"] == report["provider_ids_after"]
        imported_after = record_live_migration_import(
            index, after_move, moved_path, viewer_id, ozma_user_id, scope,
        )
        report["ozma_import_after"] = imported_after
        reconciled = index.get_playback_progress(
            scope, work_id, f"jellyfin:{after_move['Id']}",
        )
        report["ozma_progress_after"] = reconciled
        report["ozma_progress_reconciled"] = (
            imported_after.get("progress_items_reconciled") == 1
            and reconciled is not None and reconciled.get("position_ms") == 8_000
        )
        if (
            report["item_id_preserved"] or not report["provider_progress_reset"]
            or not report["provider_ids_preserved"]
            or imported_after.get("progress_items_reconciled") != 1
            or not report["ozma_progress_reconciled"]
        ):
            raise RuntimeError("Ozma did not reconcile progress onto Jellyfin's replacement item")
    except Exception as exc:
        error = type(exc).__name__ + ": " + str(exc)
        report["error"] = error
    finally:
        # Restore temporary progress when the original Jellyfin item still exists.
        if item_id is not None:
            try:
                current = requests.get(
                    origin + f"/Users/{viewer_id}/Items/{item_id}",
                    headers=viewer_auth, params={"Fields": "UserData"}, timeout=20,
                )
                if current.status_code == 200:
                    user_data = current.json().get("UserData") or {}
                    restore_body = {
                        "ItemId": item_id,
                        "PlaybackPositionTicks": int(original_userdata.get("PlaybackPositionTicks") or 0),
                        "Played": bool(original_userdata.get("Played") or False),
                        "PlayCount": int(original_userdata.get("PlayCount") or 0),
                        "IsFavorite": bool(original_userdata.get("IsFavorite") or False),
                    }
                    if any(user_data.get(key) != value for key, value in restore_body.items()
                           if key != "ItemId"):
                        restored = requests.post(
                            origin + f"/UserItems/{item_id}/UserData",
                            headers={**viewer_auth, "Content-Type": "application/json"},
                            params={"userId": viewer_id}, json=restore_body, timeout=20,
                        )
                        restored.raise_for_status()
                        report.setdefault("cleanup", {})["viewer_progress_restored"] = True
            except Exception as exc:
                report.setdefault("cleanup", {})["progress_restore_error"] = type(exc).__name__
        for candidate in (source_dir, moved_dir):
            if candidate.exists():
                shutil.rmtree(candidate)
        for suffix in ("", "-wal", "-shm"):
            candidate = Path(str(index_path) + suffix)
            if candidate.exists():
                candidate.unlink()
        if index_dir.exists():
            index_dir.rmdir()
        report.setdefault("cleanup", {})["temporary_index_removed"] = not index_dir.exists()
        try:
            cleanup = report.setdefault("cleanup", {})
            cleanup_headers = {"Authorization": admin_auth}
            delete_statuses: list[int] = []
            for attempt in range(6):
                admin_rows = query_items(origin, None, cleanup_headers, title)
                viewer_rows = query_items(origin, viewer_id, viewer_auth, title)
                rows_by_id = {str(row.get("Id")): row for row in (*admin_rows, *viewer_rows)}
                exact = [row for row in rows_by_id.values()
                         if row.get("Name") == title
                         and local_provider_path(row.get("Path")) in {source_path, moved_path}]
                for row in exact:
                    status = remove_exact_item(origin, admin_auth, str(row["Id"]))
                    delete_statuses.append(status)
                    if status not in {200, 204, 404}:
                        raise RuntimeError("Jellyfin rejected exact qualification-row cleanup")
                cleanup["refresh_status"] = refresh_library(origin, admin_auth)
                time.sleep(1)
                admin_after = query_items(origin, None, cleanup_headers, title)
                viewer_after = query_items(origin, viewer_id, viewer_auth, title)
                cleanup["admin_matches"] = sum(row.get("Name") == title for row in admin_after)
                cleanup["viewer_matches"] = sum(row.get("Name") == title for row in viewer_after)
                if cleanup["admin_matches"] == 0 and cleanup["viewer_matches"] == 0:
                    break
            cleanup["item_delete_statuses"] = delete_statuses
            report["cleanup"]["qualification_root_empty"] = not any(LIBRARY_ROOT.iterdir())
            report["cleanup"]["source_path_removed"] = not source_path.exists()
            report["cleanup"]["moved_path_removed"] = not moved_path.exists()
            report["cleanup"]["clean"] = (
                report["cleanup"]["viewer_matches"] == 0
                and report["cleanup"]["admin_matches"] == 0
                and report["cleanup"]["qualification_root_empty"]
                and report["cleanup"]["source_path_removed"]
                and report["cleanup"]["moved_path_removed"]
                and report["cleanup"]["temporary_index_removed"]
                and "progress_restore_error" not in report["cleanup"]
            )
        except Exception as exc:
            report.setdefault("cleanup", {})["error"] = type(exc).__name__
            report["cleanup"]["clean"] = False
        evidence = save_evidence(report)
        report["protected_evidence"] = str(evidence)

    print(json.dumps(report, indent=2))
    if not report.get("cleanup", {}).get("clean"):
        raise SystemExit("Jellyfin migration move test cleanup did not verify clean")
    if error:
        raise SystemExit("Jellyfin did not preserve item identity and progress across the move")


if __name__ == "__main__":
    main()
