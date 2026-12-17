from __future__ import annotations

import asyncio
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys

import httpx
import pytest

from controller.media_index import MediaIndex, ProviderMediaItem
from controller.media_delivery import open_verified_media_file
from controller.jellyfin_auth import jellyfin_authorization_header
from controller.media_migration_runtime import (
    run_jellyfin_migration_import, run_jellyfin_migration_preflight,
)


ADMIN_ID = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
ADMIN_OZMA_ID = "63b87944-8493-43aa-bf4d-dd8923a5bd2e"
ALICE_ID = "0123456789abcdef0123456789abcdef"
BOB_ID = "fedcba9876543210fedcba9876543210"
ALICE_OZMA_ID = "72eb5d3e-2d1e-4a1f-993a-7a3b2e51ce1a"


def test_restore_command_rebinds_verified_adopted_root(tmp_path):
    original_root = tmp_path / "old-library"
    original_file = original_root / "Arrival.mkv"
    original_root.mkdir()
    payload = b"recovered media bytes"
    original_file.write_bytes(payload)
    scope = "media/alice"
    provider_user = "01234567-89ab-cdef-0123-456789abcdef"
    user_id = "72eb5d3e-2d1e-4a1f-993a-7a3b2e51ce1a"
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.record_migration_import(
        "66666666-6666-4666-8666-666666666666", "f" * 64,
        [{"provider_user_id": provider_user, "ozma_user_id": user_id, "principal_scope": scope}],
        [{
            "principal_scope": scope, "provider_item_id": "arrival", "root_id": "movies",
            "relative_path": "Arrival.mkv", "size_bytes": len(payload), "source_revision": "r1",
            "content_sha256": hashlib.sha256(payload).hexdigest(),
        }],
        [{
            "principal_scope": scope, "provider_item_id": "arrival", "title": "Arrival",
            "media_type": "movie", "release_year": 2016, "provider_ids": {"tmdb": "329865"},
            "raw_reference": {"Id": "arrival"}, "source_revision": "r1",
            "observed_at": "2026-12-13T00:00:00+00:00",
        }],
        [{"principal_scope": scope, "root_id": "movies", "local_root": str(original_root)}],
        [],
    )
    backup = index.backup(tmp_path / "backup.sqlite")
    recovered_root = tmp_path / "recovered-library"
    recovered_root.mkdir()
    recovered_file = recovered_root / "Arrival.mkv"
    recovered_file.write_bytes(payload)
    destination = tmp_path / "recovered-index.sqlite"
    bad_root = tmp_path / "bad-library"
    bad_root.mkdir()
    (bad_root / "Arrival.mkv").write_bytes(b"wrong bytes")
    rejected_destination = tmp_path / "rejected-index.sqlite"
    restore_command = [
        sys.executable, str(Path(__file__).parents[3] / "scripts/media_migration_restore.py"),
        str(backup),
    ]
    rejected = subprocess.run(
        [
            *restore_command, str(rejected_destination), "--root-map", scope, "movies", str(bad_root),
        ],
        capture_output=True, text=True,
    )
    assert rejected.returncode == 2
    assert "does not match its adopted identity" in rejected.stderr
    assert not rejected_destination.exists()
    command = subprocess.run(
        [
            *restore_command, str(destination), "--root-map", scope, "movies", str(recovered_root),
        ],
        check=True, capture_output=True, text=True,
    )
    assert "Verified and rebound 1 adopted-media root" in command.stdout
    restored = MediaIndex(destination)
    assert restored.resolve_migration_adoption_path(
        scope, "jellyfin", "arrival", allowed_roots=[recovered_root],
    ) == recovered_file
    assert "OZMA_MEDIA_INDEX_PATH" in command.stdout


def _private_json(path, value):
    path.write_text(json.dumps(value))
    path.chmod(stat.S_IRUSR | stat.S_IWUSR)
    return path


def _fixture(tmp_path, *, include_unconfigured_bob=False, manifest_extra=None):
    library_root = tmp_path / "library"
    library_root.mkdir(exist_ok=True)
    (library_root / "Arrival.mkv").write_bytes(b"adopt-in-place")
    admin_library_root = tmp_path / "admin-library"
    admin_library_root.mkdir(exist_ok=True)
    (admin_library_root / "Arrival.mkv").write_bytes(b"admin-owned-media")
    manifest = {
        "version": 1,
        "viewers": [
            {
                "provider_user_id": ALICE_ID,
                "ozma_user_id": ALICE_OZMA_ID,
                "principal_scope": "media/alice",
                "token_env": "TEST_ALICE_JELLYFIN_TOKEN",
                "file_roots": [{
                    "root_id": "movies",
                    "source_root": "/jf/movies",
                    "local_root": str(library_root),
                }],
            },
            {
                "provider_user_id": ADMIN_ID,
                "ozma_user_id": ADMIN_OZMA_ID,
                "principal_scope": "media/admin",
                "token_env": "TEST_ADMIN_VIEWER_JELLYFIN_TOKEN",
                "file_roots": [{
                    "root_id": "admin-movies",
                    "source_root": "/jf/admin",
                    "local_root": str(admin_library_root),
                }],
            },
        ],
        "required_metadata_fields": ["Overview"],
    }
    if manifest_extra:
        manifest.update(manifest_extra)
    manifest_path = _private_json(tmp_path / "migration.json", manifest)
    users_path = _private_json(tmp_path / "users.json", {
        "users": [
            {"id": ALICE_OZMA_ID, "password_hash": "must-not-be-reported"},
            {"id": ADMIN_OZMA_ID, "password_hash": "must-not-be-reported"},
        ],
    })
    admin_policy = {
        "IsAdministrator": True, "IsDisabled": False, "IsHidden": False,
        "EnableMediaPlayback": True, "EnableContentDeletion": False,
        "EnableContentDownloading": True, "EnableRemoteAccess": False,
        "EnableAllFolders": True, "EnabledFolders": [],
    }
    alice_policy = {
        "IsAdministrator": False, "IsDisabled": False, "IsHidden": False,
        "EnableMediaPlayback": True, "EnableContentDeletion": False,
        "EnableContentDownloading": True, "EnableRemoteAccess": False,
        "EnableAllFolders": False, "EnabledFolders": ["12345678-1234-4234-8234-123456789abc"],
    }
    admin_users = [
        {"Id": ADMIN_ID, "Name": "Admin", "Policy": admin_policy},
        {"Id": ALICE_ID, "Name": "Alice", "Policy": alice_policy},
    ]
    if include_unconfigured_bob:
        admin_users.append({"Id": BOB_ID, "Name": "Bob", "Policy": alice_policy})

    def reply(request):
        token = request.headers.get("Authorization")
        if request.url.path == f"/Users/{ADMIN_ID}" and token == jellyfin_authorization_header("admin-secret"):
            return httpx.Response(200, json={"Id": ADMIN_ID, "Policy": admin_policy})
        if request.url.path == "/Users" and token == jellyfin_authorization_header("admin-secret"):
            return httpx.Response(200, json=admin_users)
        if request.url.path == "/Users/Me" and token == jellyfin_authorization_header("alice-secret"):
            return httpx.Response(200, json={
                "Id": ALICE_ID, "Name": "Alice", "Policy": {
                    "IsAdministrator": False, "IsDisabled": False, "IsHidden": False,
                    "EnableMediaPlayback": True, "EnableContentDeletion": False,
                    "EnableContentDownloading": True, "EnableRemoteAccess": False,
                    "EnableAllFolders": False,
                    "EnabledFolders": ["12345678-1234-4234-8234-123456789abc"],
                },
            })
        if request.url.path == "/Users/Me" and token == jellyfin_authorization_header("admin-viewer-secret"):
            return httpx.Response(200, json={"Id": ADMIN_ID, "Name": "Admin", "Policy": admin_policy})
        if request.url.path == "/Items" and token == jellyfin_authorization_header("alice-secret"):
            if request.url.params.get("IncludeItemTypes") == "BoxSet":
                return httpx.Response(200, json={"Items": [], "TotalRecordCount": 0})
            item = {
                "Id": "arrival-item", "Name": "Arrival", "Type": "Movie",
                "ProductionYear": 2016,
                "DateLastSaved": "2026-12-13T00:00:00Z", "ProviderIds": {"Tmdb": "329865"},
                "ImageTags": {"Primary": "arrival-art-v1"},
                "RunTimeTicks": 120_000_000,
                "UserData": {"Played": False, "PlaybackPositionTicks": 42_000_000},
            }
            if "Path" in request.url.params.get("Fields", "").split(","):
                item["Path"] = "/jf/movies/Arrival.mkv"
            return httpx.Response(200, json={
                "Items": [{**item, "Overview": "A migration fixture."}],
                "TotalRecordCount": 1,
            })
        if request.url.path == "/Items" and token == jellyfin_authorization_header("admin-viewer-secret"):
            if request.url.params.get("IncludeItemTypes") == "BoxSet":
                return httpx.Response(200, json={"Items": [], "TotalRecordCount": 0})
            item = {
                "Id": "admin-arrival-item", "Name": "Admin Arrival", "Type": "Movie",
                "ProductionYear": 2017, "DateLastSaved": "2026-12-13T00:00:00Z",
                "ProviderIds": {"Tmdb": "100001"},
                "ImageTags": {"Primary": "admin-arrival-art-v1"},
                "RunTimeTicks": 120_000_000,
                "UserData": {"Played": False, "PlaybackPositionTicks": 0},
            }
            if "Path" in request.url.params.get("Fields", "").split(","):
                item["Path"] = "/jf/admin/Arrival.mkv"
            return httpx.Response(200, json={
                "Items": [{**item, "Overview": "An administrator migration fixture."}],
                "TotalRecordCount": 1,
            })
        if request.url.path == "/Items/arrival-item/Images/Primary/0" and token == jellyfin_authorization_header("alice-secret"):
            return httpx.Response(
                200, content=b"\x89PNG\r\n\x1a\nfixture-artwork",
                headers={"content-type": "image/png"},
            )
        if request.url.path == "/Items/admin-arrival-item/Images/Primary/0" and token == jellyfin_authorization_header("admin-viewer-secret"):
            return httpx.Response(
                200, content=b"\x89PNG\r\n\x1a\nfixture-admin-artwork",
                headers={"content-type": "image/png"},
            )
        return httpx.Response(403)

    env = {
        "OZMA_JELLYFIN_URL": "http://localhost:8096",
        "OZMA_JELLYFIN_ADMIN_API_KEY": "admin-secret",
        "OZMA_JELLYFIN_ADMIN_USER_ID": ADMIN_ID,
        "OZMA_MEDIA_MIGRATION_MANIFEST": str(manifest_path),
        "OZMA_MEDIA_MIGRATION_INDEX_PATH": str(tmp_path / "migration-index.sqlite"),
        "OZMA_MEDIA_INDEX_PATH": str(tmp_path / "production-index.sqlite"),
        "OZMA_USERS_PATH": str(users_path),
        "TEST_ALICE_JELLYFIN_TOKEN": "alice-secret",
        "TEST_ADMIN_VIEWER_JELLYFIN_TOKEN": "admin-viewer-secret",
    }
    return env, httpx.MockTransport(reply)


def test_runtime_syncs_into_isolated_index_and_prints_only_safe_report(tmp_path):
    env, transport = _fixture(tmp_path)

    report = asyncio.run(run_jellyfin_migration_preflight(env, transport=transport))

    assert report["ready_for_cutover"] is True
    assert report["viewer_count"] == 2
    assert report["mapped_viewer_count"] == 2
    assert report["viewers"][0]["item_counts"] == {"movie": 1}
    assert report["file_inventories"][0]["adoptable_item_count"] == 1
    assert report["file_inventories"][1]["adoptable_item_count"] == 1
    assert report["file_inventories"][0]["paths_included"] is False
    assert "alice-secret" not in repr(report)
    assert "admin-secret" not in repr(report)
    assert "must-not-be-reported" not in repr(report)
    assert str(tmp_path / "library") not in repr(report)
    assert "/jf/movies" not in repr(report)
    assert (tmp_path / "migration-index.sqlite").exists()
    assert not (tmp_path / "production-index.sqlite").exists()


def test_runtime_reports_discovered_viewers_missing_from_manifest(tmp_path):
    env, transport = _fixture(tmp_path, include_unconfigured_bob=True)

    report = asyncio.run(run_jellyfin_migration_preflight(env, transport=transport))

    assert report["ready_for_cutover"] is False
    assert report["issues"]["inventory_viewers_not_observed"] == [BOB_ID]
    assert report["issues"]["unmapped_viewers"] == [BOB_ID]
    bob = next(user for user in report["provider_viewer_inventory"] if user["provider_user_id"] == BOB_ID)
    assert bob["permissions"]["EnableMediaPlayback"] is True


def test_runtime_rejects_secret_fields_and_public_manifest_permissions(tmp_path):
    env, transport = _fixture(tmp_path, manifest_extra={"token": "must-not-be-here"})
    with pytest.raises(ValueError, match="manifest schema"):
        asyncio.run(run_jellyfin_migration_preflight(env, transport=transport))

    env, transport = _fixture(tmp_path)
    manifest = env["OZMA_MEDIA_MIGRATION_MANIFEST"]
    os.chmod(manifest, 0o644)
    with pytest.raises(ValueError, match="private regular file"):
        asyncio.run(run_jellyfin_migration_preflight(env, transport=transport))


def test_runtime_rejects_reusing_the_production_index(tmp_path):
    env, transport = _fixture(tmp_path)
    env["OZMA_MEDIA_MIGRATION_INDEX_PATH"] = env["OZMA_MEDIA_INDEX_PATH"]

    with pytest.raises(ValueError, match="isolated index"):
        asyncio.run(run_jellyfin_migration_preflight(env, transport=transport))


def test_runtime_migration_import_dry_run_and_apply_are_repeatable_and_read_only(tmp_path):
    env, transport = _fixture(tmp_path)
    source_file = tmp_path / "library" / "Arrival.mkv"
    original_bytes = source_file.read_bytes()

    dry_run = asyncio.run(run_jellyfin_migration_import(env, transport=transport))
    assert dry_run["ready_for_cutover"] is True
    assert dry_run["import"]["applied"] is False
    assert dry_run["import"]["adopted_asset_count"] == 2
    assert dry_run["import"]["artwork_count"] == 2
    assert dry_run["import"]["artwork_bytes"] == (
        len(b"\x89PNG\r\n\x1a\nfixture-artwork")
        + len(b"\x89PNG\r\n\x1a\nfixture-admin-artwork")
    )
    assert dry_run["import"]["source_files_modified"] is False
    assert str(source_file) not in repr(dry_run)
    assert not (tmp_path / "production-index.sqlite").exists()
    assert source_file.read_bytes() == original_bytes

    env["OZMA_MEDIA_MIGRATION_BACKUP_PATH"] = str(tmp_path / "production-backup.sqlite")
    artwork_root = tmp_path / "artwork-store"
    artwork_root.mkdir(mode=0o700)
    artwork_root.chmod(0o700)
    env["OZMA_MEDIA_ARTWORK_ROOT"] = str(artwork_root)
    applied = asyncio.run(run_jellyfin_migration_import(
        env, apply=True, transport=transport,
    ))
    assert applied["import"]["applied"] is True
    assert applied["import"]["backup_created"] is True
    assert applied["import"]["catalog_item_count"] == 2
    assert applied["import"]["adopted_asset_count"] == 2
    assert applied["import"]["collection_count"] == 0
    assert applied["import"]["progress_items_imported"] == 1
    assert applied["import"]["artwork_count"] == 2
    assert applied["import"]["library_access_viewer_count"] == 2
    assert source_file.read_bytes() == original_bytes

    production = MediaIndex(env["OZMA_MEDIA_INDEX_PATH"])
    catalog_item = production.get_catalog_item("media/alice", "jellyfin", "arrival-item")
    assert catalog_item is not None and catalog_item["title"] == "Arrival"
    progress = production.get_playback_progress(
        "media/alice", "movie:tmdb:329865", "jellyfin:arrival-item",
    )
    assert progress is not None and progress["position_ms"] == 4_200
    production.save_playback_progress(
        "media/alice", "movie:tmdb:329865", "jellyfin:arrival-item", 5_600, 120_000,
    )
    adoption = production.list_migration_adoptions("media/alice")
    assert len(adoption) == 1
    assert adoption[0]["root_id"] == "movies"
    assert adoption[0]["relative_path"] == "Arrival.mkv"
    assert adoption[0]["ownership"] == "shared"
    assert adoption[0]["retirement_eligible"] is False
    assert len(production.list_migration_viewer_mappings()) == 2
    library_access = production.get_migration_library_access("media/alice")
    assert library_access is not None
    assert library_access["enable_all_folders"] is False
    assert library_access["enabled_folder_ids"] == ["12345678-1234-4234-8234-123456789abc"]
    assert (tmp_path / "production-backup.sqlite").exists()
    artwork = production.get_migration_artwork("media/alice", "item", "arrival-item")
    assert artwork is not None and artwork["content_type"] == "image/png"
    assert (artwork_root / artwork["relative_path"]).read_bytes() == b"\x89PNG\r\n\x1a\nfixture-artwork"
    artwork_backup = tmp_path / "artwork-backup"
    artwork_tool = Path(__file__).parents[3] / "scripts/media_migration_artwork_store.py"
    exported_artwork = subprocess.run(
        [sys.executable, str(artwork_tool), "backup", env["OZMA_MEDIA_INDEX_PATH"],
         str(artwork_root), str(artwork_backup)],
        check=True, capture_output=True, text=True,
    )
    assert "Backed up 2 verified artwork file" in exported_artwork.stdout
    post_cutover_artwork_snapshot = production.backup(tmp_path / "post-cutover-artwork-index.sqlite")
    restored_artwork_index_path = MediaIndex.restore_backup(
        post_cutover_artwork_snapshot, tmp_path / "artwork-restore-index.sqlite",
    )
    restored_artwork_root = tmp_path / "restored-artwork"
    restored_artwork = subprocess.run(
        [sys.executable, str(artwork_tool), "restore", str(restored_artwork_index_path),
         str(artwork_backup), str(restored_artwork_root)],
        check=True, capture_output=True, text=True,
    )
    assert "Restored 2 verified artwork file" in restored_artwork.stdout
    restored_artwork_path = restored_artwork_root / artwork["relative_path"]
    assert restored_artwork_path.read_bytes() == b"\x89PNG\r\n\x1a\nfixture-artwork"
    assert stat.S_IMODE(restored_artwork_path.stat().st_mode) == 0o600
    corrupt_artwork_backup = artwork_backup / artwork["relative_path"]
    corrupt_artwork_backup.write_bytes(b"corrupt backup bytes")
    rejected_artwork_root = tmp_path / "rejected-artwork"
    rejected_artwork = subprocess.run(
        [sys.executable, str(artwork_tool), "restore", str(restored_artwork_index_path),
         str(artwork_backup), str(rejected_artwork_root)],
        capture_output=True, text=True,
    )
    assert rejected_artwork.returncode == 2
    assert "indexed evidence" in rejected_artwork.stderr
    assert not rejected_artwork_root.exists()
    export_path = tmp_path / "post-cutover-progress.json"
    exported = subprocess.run(
        [sys.executable, str(Path(__file__).parents[3] / "scripts/media_migration_export_progress.py"),
         env["OZMA_MEDIA_INDEX_PATH"], str(export_path)],
        check=True, capture_output=True, text=True,
    )
    assert "Exported 1 progress record" in exported.stdout
    assert stat.S_IMODE(export_path.stat().st_mode) == 0o600
    export_document = json.loads(export_path.read_text())
    assert export_document["provider_writeback_performed"] is False
    exported_record = export_document["progress"][0]
    assert exported_record["provider_user_id"] == "01234567-89ab-cdef-0123-456789abcdef"
    assert exported_record["provider_items"] == [{"provider_item_id": "arrival-item", "title": "Arrival"}]
    assert exported_record["position_ms"] == 5_600
    assert exported_record["playback_position_ticks"] == 56_000_000
    rollback_index_path = MediaIndex.restore_backup(
        tmp_path / "production-backup.sqlite", tmp_path / "rollback-index.sqlite",
    )
    rollback_index = MediaIndex(rollback_index_path)
    assert rollback_index.get_catalog_item("media/alice", "jellyfin", "arrival-item") is None
    assert rollback_index.get_playback_progress(
        "media/alice", "movie:tmdb:329865", "jellyfin:arrival-item",
    ) is None
    assert source_file.read_bytes() == original_bytes

    production.sync(
        "jellyfin", "media/bob", [ProviderMediaItem(
            provider="jellyfin", provider_item_id="bob-private-item",
            principal_scope="media/bob", title="Private to Bob", media_type="movie",
            source_revision="bob-r1", provider_ids={"tmdb": "999999"}, raw_reference={},
        )], cursor="bob-r1", completed=True,
    )
    post_cutover_backup = production.backup(tmp_path / "post-cutover-snapshot.sqlite")
    clean_path = MediaIndex.restore_backup(
        post_cutover_backup, tmp_path / "clean-instance.sqlite",
    )
    clean_index = MediaIndex(clean_path)
    restored_item = clean_index.get_catalog_item(
        "media/alice", "jellyfin", "arrival-item",
    )
    assert restored_item is not None and restored_item["title"] == "Arrival"
    assert restored_item["metadata"]["Overview"] == "A migration fixture."
    assert clean_index.get_playback_progress(
        "media/alice", "movie:tmdb:329865", "jellyfin:arrival-item",
    )["position_ms"] == 5_600
    assert clean_index.get_catalog_item(
        "media/alice", "jellyfin", "bob-private-item",
    ) is None
    assert clean_index.get_catalog_item(
        "media/bob", "jellyfin", "bob-private-item",
    )["title"] == "Private to Bob"
    assert len(clean_index.list_migration_viewer_mappings()) == 2
    assert clean_index.get_migration_library_access("media/alice")["enabled_folder_ids"] == [
        "12345678-1234-4234-8234-123456789abc",
    ]
    clean_adoption = clean_index.list_migration_adoptions("media/alice")[0]
    assert clean_adoption["ownership"] == "shared"
    assert clean_adoption["retirement_eligible"] is False
    clean_media_path = clean_index.resolve_migration_adoption_path(
        "media/alice", "jellyfin", "arrival-item",
        allowed_roots=[tmp_path / "library"],
    )
    clean_media_fd, clean_media_size, clean_media_hash, _ = open_verified_media_file(
        clean_media_path,
        expected_sha256=clean_adoption["content_sha256"],
        expected_path_sha256=hashlib.sha256(
            str(clean_media_path.resolve()).encode(),
        ).hexdigest(),
    )
    try:
        assert clean_media_size == len(original_bytes)
        assert clean_media_hash == clean_adoption["content_sha256"]
        assert os.pread(clean_media_fd, clean_media_size, 0) == original_bytes
    finally:
        os.close(clean_media_fd)
