from __future__ import annotations

import asyncio
import uuid

import httpx
import pytest

from controller.jellyfin_catalog import JellyfinCatalogAdapter
from controller.media_migration import (
    MigrationObservationError,
    ViewerObservation,
    ViewerPrincipalMapping,
    build_viewer_migration_preflight,
    collect_jellyfin_viewer_observation,
    collect_jellyfin_migration_preflight,
)
from controller.media_index import MediaIndex, ProviderMediaItem


SOURCE_ALICE = "0123456789abcdef0123456789abcdef"
SOURCE_BOB = "fedcba9876543210fedcba9876543210"
SOURCE_CAROL = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
ALICE = "72eb5d3e-2d1e-4a1f-993a-7a3b2e51ce1a"
BOB = "0a62e5b1-3b5c-4e23-9747-a113adf6c224"
CAROL = "19f43c16-66ac-4f2e-a7c7-369530af7445"
REQUIRED_METADATA = {"Overview", "Genres", "ImageTags", "UserData"}


def _scope_for(user_id):
    return {
        SOURCE_ALICE: "media/alice",
        SOURCE_BOB: "media/bob",
        SOURCE_CAROL: "media/carol",
    }.get(user_id.casefold(), "media/alice")


def observation(user_id=SOURCE_ALICE, name="Alice", *, fields=REQUIRED_METADATA):
    return ViewerObservation(
        provider_user_id=user_id,
        display_name=name,
        principal_scope=_scope_for(user_id),
        permissions={
            "IsAdministrator": False,
            "IsDisabled": False,
            "IsHidden": False,
            "EnableMediaPlayback": True,
            "EnableContentDeletion": False,
            "EnableContentDownloading": True,
            "EnableRemoteAccess": False,
            "EnableAllFolders": True,
        },
        item_counts={"movie": 12, "series": 2, "episode": 36},
        metadata_fields=frozenset(fields),
        library_access={"enable_all_folders": True, "enabled_folder_ids": []},
    )


def mapping(source=SOURCE_ALICE, account=ALICE, scope=None):
    scope = scope or _scope_for(source)
    return ViewerPrincipalMapping(source, account, scope)


def inventory_adapter(user_ids):
    admin_id = "cccccccccccccccccccccccccccccccc"

    def reply(request):
        if request.url.path == f"/Users/{admin_id}":
            return httpx.Response(200, json={
                "Id": admin_id, "Policy": {"IsAdministrator": True},
            })
        return httpx.Response(200, json=[
            {"Id": admin_id, "Name": "Administrator", "Policy": {
                "IsAdministrator": True, "IsDisabled": False, "IsHidden": False,
                "EnableMediaPlayback": True, "EnableContentDeletion": False,
                "EnableContentDownloading": True, "EnableRemoteAccess": False,
                "EnableAllFolders": True, "EnabledFolders": [],
            }}
        ] + [
            {"Id": user_id, "Name": "Viewer", "Policy": {
                "IsAdministrator": False, "IsDisabled": False, "IsHidden": False,
                "EnableMediaPlayback": True, "EnableContentDeletion": False,
                "EnableContentDownloading": True, "EnableRemoteAccess": False,
                "EnableAllFolders": True, "EnabledFolders": [],
            }}
            for user_id in user_ids
        ])

    return JellyfinCatalogAdapter(
        "http://localhost:8096", "inventory-secret", admin_id,
        transport=httpx.MockTransport(reply),
    )


def test_migration_preflight_reports_explicit_mapping_permissions_and_metadata():
    report = build_viewer_migration_preflight(
        [observation()], [mapping()], [ALICE], required_metadata_fields=REQUIRED_METADATA,
    )

    assert report["ready_for_cutover"] is True
    assert report["credentials_included"] is False
    assert report["mapped_viewer_count"] == 1
    assert report["viewers"] == [{
        "provider_user_id": SOURCE_ALICE,
        "display_name": "Alice",
        "observed_principal_scope": "media/alice",
        "ozma_user_id": ALICE,
        "principal_scope": "media/alice",
        "permissions": {
            "EnableContentDeletion": False,
            "EnableContentDownloading": True,
            "EnableMediaPlayback": True,
            "EnableAllFolders": True,
            "EnableRemoteAccess": False,
            "IsAdministrator": False,
            "IsDisabled": False,
            "IsHidden": False,
        },
        "library_access": {"enable_all_folders": True, "enabled_folder_ids": []},
        "item_counts": {"episode": 36, "movie": 12, "series": 2},
        "missing_metadata_fields": [],
    }]
    assert "token" not in repr(report).casefold()


def test_migration_preflight_blocks_unmapped_viewers_and_reports_missing_metadata():
    report = build_viewer_migration_preflight(
        [observation(fields={"Overview"}), observation(SOURCE_BOB, "Bob")],
        [mapping()], [ALICE], required_metadata_fields=REQUIRED_METADATA,
    )

    assert report["ready_for_cutover"] is False
    assert report["issues"]["unmapped_viewers"] == [SOURCE_BOB]
    assert report["issues"]["missing_metadata"] == [{
        "provider_user_id": SOURCE_ALICE,
        "fields": ["Genres", "ImageTags", "UserData"],
    }]


def test_discovered_but_unconfigured_provider_viewers_are_reported_unmapped():
    report = build_viewer_migration_preflight(
        [observation()], [mapping()], [ALICE],
        expected_provider_user_ids=[SOURCE_ALICE, SOURCE_BOB],
    )

    assert report["ready_for_cutover"] is False
    assert report["viewer_count"] == 2
    assert report["observed_viewer_count"] == 1
    assert report["issues"]["inventory_viewers_not_observed"] == [SOURCE_BOB]
    assert report["issues"]["unmapped_viewers"] == [SOURCE_BOB]


def test_migration_preflight_blocks_account_reuse_unknown_accounts_and_orphans():
    report = build_viewer_migration_preflight(
        [observation(), observation(SOURCE_BOB, "Bob"), observation(SOURCE_CAROL, "Carol")],
        [mapping(), mapping(SOURCE_BOB, ALICE), mapping(SOURCE_CAROL, BOB),
         mapping("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", CAROL)],
        [ALICE], required_metadata_fields=REQUIRED_METADATA,
    )

    assert report["ready_for_cutover"] is False
    assert report["issues"]["ozma_accounts_reused_by_multiple_viewers"] == [ALICE]
    assert report["issues"]["unknown_ozma_accounts"] == [
        SOURCE_CAROL, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    ]
    assert report["issues"]["orphan_mappings"] == ["bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"]


def test_migration_preflight_requires_mapping_scope_to_match_observed_scope():
    report = build_viewer_migration_preflight(
        [observation()], [mapping(scope="media/other")], [ALICE],
    )

    assert report["ready_for_cutover"] is False
    assert report["issues"]["principal_scope_mismatches"] == [{
        "provider_user_id": SOURCE_ALICE,
        "observed_principal_scope": "media/alice",
        "mapped_principal_scope": "media/other",
    }]


def test_migration_preflight_requires_unique_principal_scopes():
    report = build_viewer_migration_preflight(
        [observation(), observation(SOURCE_BOB, "Bob")],
        [mapping(), mapping(SOURCE_BOB, BOB, "media/alice")],
        [ALICE, BOB],
    )

    assert report["ready_for_cutover"] is False
    assert report["issues"]["principal_scopes_reused_by_multiple_viewers"] == ["media/alice"]


@pytest.mark.parametrize("source,account,scope", [
    ("not-a-jellyfin-id", ALICE, "media/alice"),
    (SOURCE_ALICE, "not-a-uuid", "media/alice"),
    (SOURCE_ALICE, ALICE, "bad scope"),
])
def test_viewer_mapping_rejects_invalid_identity_or_scope(source, account, scope):
    with pytest.raises(ValueError):
        ViewerPrincipalMapping(source, account, scope)


def test_preflight_rejects_non_uuid_ozma_users():
    with pytest.raises(ValueError, match="Known Ozma account IDs"):
        build_viewer_migration_preflight([], [], [str(uuid.uuid4()), "admin"])


def test_preflight_does_not_treat_empty_or_ambiguous_inventory_as_ready():
    empty = build_viewer_migration_preflight([], [], [ALICE])
    ambiguous = build_viewer_migration_preflight(
        [observation(), observation(SOURCE_ALICE.upper(), "Alice duplicate")],
        [mapping(), mapping(SOURCE_ALICE.upper(), BOB)], [ALICE, BOB],
    )

    assert empty["ready_for_cutover"] is False
    assert empty["issues"]["source_inventory_empty"] is True
    assert ambiguous["ready_for_cutover"] is False
    assert ambiguous["issues"]["duplicate_source_viewers"] == [SOURCE_ALICE]
    assert ambiguous["issues"]["duplicate_mappings"] == [SOURCE_ALICE]


def test_collect_jellyfin_observation_uses_complete_scoped_index_and_profile(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "media/alice", [
        ProviderMediaItem(
            provider="jellyfin", provider_item_id="movie-1", principal_scope="media/alice",
            title="Arrival", media_type="movie", source_revision="r1",
            raw_reference={"Id": "movie-1", "Overview": "summary", "Genres": ["Drama"]},
        ),
        ProviderMediaItem(
            provider="jellyfin", provider_item_id="movie-2", principal_scope="media/alice",
            title="Dune", media_type="movie", source_revision="r2",
            raw_reference={"Id": "movie-2", "Overview": "summary", "Genres": ["Drama"]},
        ),
    ], cursor="2026-12-13T00:00:00+00:00", completed=True, full_scan=True)

    def reply(request):
        assert request.url.path == "/Users/Me"
        return httpx.Response(200, json={
            "Id": SOURCE_ALICE, "Name": "Alice", "Policy": {
                "IsAdministrator": False, "IsDisabled": False, "IsHidden": False,
                "EnableMediaPlayback": True,
                "EnableContentDeletion": False, "EnableContentDownloading": True,
            "EnableRemoteAccess": False, "EnableAllFolders": True, "EnabledFolders": [],
            },
        })

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", SOURCE_ALICE,
        transport=httpx.MockTransport(reply),
    )
    observed = asyncio.run(collect_jellyfin_viewer_observation(adapter, index, "media/alice"))
    report = build_viewer_migration_preflight(
        [observed], [mapping()], [ALICE], required_metadata_fields={"Overview", "Genres"},
    )

    assert observed.item_counts == {"movie": 2}
    assert observed.metadata_fields == {"Id", "Overview", "Genres"}
    assert report["ready_for_cutover"] is True
    assert "secret" not in repr(observed)


def test_collected_unknown_viewer_permissions_block_cutover(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "media/alice", [], cursor="2026-12-13T00:00:00+00:00",
               completed=True, full_scan=True)

    def reply(_request):
        return httpx.Response(200, json={"Id": SOURCE_ALICE, "Name": "Alice", "Policy": {}})

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", SOURCE_ALICE,
        transport=httpx.MockTransport(reply),
    )
    observed = asyncio.run(collect_jellyfin_viewer_observation(adapter, index, "media/alice"))
    report = build_viewer_migration_preflight([observed], [mapping()], [ALICE])

    assert report["ready_for_cutover"] is False
    assert report["issues"]["unknown_permissions"] == [{
        "provider_user_id": SOURCE_ALICE,
        "fields": [
            "EnableAllFolders", "EnableContentDeletion", "EnableContentDownloading",
            "EnableMediaPlayback", "EnableRemoteAccess", "IsAdministrator", "IsDisabled", "IsHidden",
        ],
    }]
    assert report["issues"]["unknown_library_access"] == [SOURCE_ALICE]


def test_household_preflight_reports_unmapped_admin_identity(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    library_root = tmp_path / "library"
    library_root.mkdir()
    item_ids = {}
    for user_id, scope in ((SOURCE_ALICE, "media/alice"), (SOURCE_BOB, "media/bob")):
        item_id = f"movie-{user_id}"
        item_ids[user_id] = item_id
        (library_root / f"{user_id}.mkv").write_bytes(b"media")
        index.sync("jellyfin", scope, [ProviderMediaItem(
            provider="jellyfin", provider_item_id=item_id, principal_scope=scope,
            title="Arrival", media_type="movie", source_revision="r1",
            raw_reference={"Id": item_id, "Overview": "summary", "Genres": ["Drama"]},
        )], cursor="2026-12-13T00:00:00+00:00", completed=True, full_scan=True)

    def adapter(user_id, token):
        def reply(request):
            if request.url.path == "/Users/Me":
                return httpx.Response(200, json={
                    "Id": user_id, "Name": "Viewer", "Policy": {
                    "IsAdministrator": False, "IsDisabled": False, "IsHidden": False,
                    "EnableMediaPlayback": True,
                    "EnableContentDeletion": False, "EnableContentDownloading": True,
                        "EnableRemoteAccess": False, "EnableAllFolders": True, "EnabledFolders": [],
                    },
                })
            assert request.url.path == "/Items"
            item_id = item_ids[user_id]
            return httpx.Response(200, json={
                "Items": [{
                    "Id": item_id, "Type": "Movie",
                    "Path": f"/jf/movies/{user_id}.mkv",
                }],
                "TotalRecordCount": 1,
            })
        return JellyfinCatalogAdapter(
            "http://localhost:8096", token, user_id,
            transport=httpx.MockTransport(reply),
        )

    report = asyncio.run(collect_jellyfin_migration_preflight(
        [(adapter(SOURCE_ALICE, "alice-secret"), "media/alice"),
         (adapter(SOURCE_BOB, "bob-secret"), "media/bob")],
        [mapping(SOURCE_ALICE, ALICE), mapping(SOURCE_BOB, BOB)],
        index, [ALICE, BOB], inventory_adapter=inventory_adapter([SOURCE_ALICE, SOURCE_BOB]),
        file_roots_by_viewer={
            source.casefold(): {"movies": ("/jf/movies", library_root)}
            for source in (SOURCE_ALICE, SOURCE_BOB)
        },
        required_metadata_fields={"Overview", "Genres"},
    ))

    admin_id = "cccccccccccccccccccccccccccccccc"
    assert report["ready_for_cutover"] is False
    assert report["viewer_count"] == 3
    assert report["observed_viewer_count"] == report["mapped_viewer_count"] == 2
    assert len(report["provider_viewer_inventory"]) == 3
    assert report["issues"]["inventory_viewers_not_observed"] == [admin_id]
    assert report["issues"]["unmapped_viewers"] == [admin_id]
    assert all(row["adoptable_item_count"] == 1 for row in report["file_inventories"])
    assert "alice-secret" not in repr(report)
    assert "bob-secret" not in repr(report)


def test_household_preflight_aborts_when_one_viewer_cannot_be_observed(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")

    def wrong_viewer(_request):
        return httpx.Response(200, json={"Id": SOURCE_ALICE, "Name": "Alice", "Policy": {}})

    mismatched_adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "private-token", SOURCE_BOB,
        transport=httpx.MockTransport(wrong_viewer),
    )
    with pytest.raises(MigrationObservationError, match="no cutover report") as error:
        asyncio.run(collect_jellyfin_migration_preflight(
            [(mismatched_adapter, "media/bob")], [mapping(SOURCE_BOB, BOB)],
            index, [BOB], inventory_adapter=inventory_adapter([SOURCE_BOB]),
            file_roots_by_viewer={},
        ))
    assert "private-token" not in str(error.value)


def test_household_preflight_aborts_if_admin_inventory_changes_during_collection():
    class ChangingInventory:
        calls = 0

        async def inspect_jellyfin_viewer_inventory(self):
            self.calls += 1
            users = [{"provider_user_id": SOURCE_ALICE}]
            if self.calls == 2:
                users.append({"provider_user_id": SOURCE_BOB})
            return tuple(users)

    with pytest.raises(MigrationObservationError, match="inventory changed"):
        asyncio.run(collect_jellyfin_migration_preflight(
            [], [], None, [], inventory_adapter=ChangingInventory(),
            file_roots_by_viewer={},
        ))

