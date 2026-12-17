from __future__ import annotations

import asyncio
from datetime import datetime, timedelta, timezone
import hashlib
import httpx
import pytest

from controller.jellyfin_catalog import JellyfinCatalogAdapter, JellyfinCatalogError
from controller.media_index import MediaIndex, ProviderMediaItem
from controller.delivery_offers import OfferEvidenceKind

def _viewer_scoped_sync_reply(handler, *, user_id="jf-user"):
    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": user_id})
        return handler(request)

    return reply



def _item(item_id, title, *, modified_at="2026-12-11T00:00:00Z"):
    return {
        "Id": item_id, "Name": title, "Type": "Movie", "ProductionYear": 2020,
        "ProviderIds": {"Tmdb": "123"}, "DateLastSaved": modified_at,
        "UserData": {"Played": False, "PlaybackPositionTicks": 42}, "RunTimeTicks": 123_000,
    }


def test_episode_catalog_retains_series_and_season_episode_coordinates():
    adapter = JellyfinCatalogAdapter("http://localhost:8096", "secret", "jf-user")
    payload = {
        "Id": "episode-item", "Name": "The Return", "Type": "Episode",
        "SeriesId": "series-item", "SeasonId": "season-item",
        "ParentIndexNumber": 3, "IndexNumber": 8,
        "ProviderIds": {"Tvdb": "episode-9001"},
    }

    item = adapter._convert(payload, "principal/alice")

    assert item.raw_reference == {
        "Id": "episode-item", "Type": "Episode", "Name": "The Return",
        "SeriesId": "series-item", "SeasonId": "season-item",
        "ParentIndexNumber": 3, "IndexNumber": 8,
        "ProviderIds": {"Tvdb": "episode-9001"},
    }


def test_catalog_projection_retains_migration_metadata_without_local_paths():
    adapter = JellyfinCatalogAdapter("http://localhost:8096", "secret", "jf-user")
    payload = {
        **_item("movie-1", "Arrival"),
        "Overview": "A linguist studies an alien arrival.",
        "Genres": ["Drama", "Science Fiction"],
        "Tags": ["first-contact"],
        "Studios": [{"Name": "Paramount Pictures", "Id": "studio-1"}],
        "People": [{"Name": "Amy Adams", "Type": "Actor", "Role": "Louise Banks"}],
        "ImageTags": {"Primary": "poster-etag"},
        "BackdropImageTags": ["backdrop-etag"],
        "Path": "/srv/jellyfin/Movies/Arrival.mkv",
        "MediaSources": [{"Path": "/srv/jellyfin/Movies/Arrival.mkv"}],
        "ExternalUrls": [{"Url": "https://provider.invalid/item"}],
    }

    item = adapter._convert(payload, "principal/alice")

    assert item.raw_reference["Overview"] == payload["Overview"]
    assert item.raw_reference["Genres"] == payload["Genres"]
    assert item.raw_reference["Studios"] == payload["Studios"]
    assert item.raw_reference["People"] == payload["People"]
    assert item.raw_reference["ImageTags"] == payload["ImageTags"]
    assert "Path" not in item.raw_reference
    assert "MediaSources" not in item.raw_reference
    assert "ExternalUrls" not in item.raw_reference



@pytest.mark.parametrize("year", [1799, 3001, True])
def test_catalog_projection_drops_invalid_normalized_production_year(year):
    adapter = JellyfinCatalogAdapter("http://localhost:8096", "secret", "jf-user")

    item = adapter._convert(
        {**_item("movie-invalid-year", "Unusual record"), "ProductionYear": year},
        "principal/alice",
    )

    assert item.release_year is None
    assert item.raw_reference["ProductionYear"] == year


def test_source_revision_fingerprints_changed_metadata_when_server_omits_saved_date():
    adapter = JellyfinCatalogAdapter("http://localhost:8096", "secret", "jf-user")
    base = {
        "Id": "movie-1", "Name": "Arrival", "Type": "Movie", "ProductionYear": 2016,
        "DateCreated": "2020-01-01T00:00:00Z", "UserData": {"Played": False},
        "Overview": "Original summary.", "Genres": ["Drama"],
    }

    original = adapter._convert(base, "principal/alice")
    changed_metadata = adapter._convert(
        {**base, "Overview": "Corrected summary."}, "principal/alice",
    )
    changed_progress = adapter._convert(
        {**base, "UserData": {"Played": True, "PlaybackPositionTicks": 123}},
        "principal/alice",
    )

    assert original.source_revision != changed_metadata.source_revision
    assert original.source_revision == changed_progress.source_revision


def test_viewer_migration_profile_checks_identity_and_projects_only_safe_policy_fields():
    user_id = "0123456789abcdef0123456789abcdef"

    def reply(request):
        assert request.url.path == "/Users/Me"
        return httpx.Response(200, json={
            "Id": user_id, "Name": "Alice", "Path": "/private/users/alice",
            "Policy": {
                "IsAdministrator": False, "IsDisabled": False, "IsHidden": False,
                "EnableMediaPlayback": True,
                "EnableContentDeletion": False, "EnableContentDownloading": True,
                "EnableRemoteAccess": None, "EnableAllFolders": False,
                "EnabledFolders": ["bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"],
                "Password": "must-not-be-returned",
            },
        })

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", user_id,
        transport=httpx.MockTransport(reply),
    )
    profile = asyncio.run(adapter.inspect_viewer_migration_profile())

    assert profile == {
        "provider_user_id": user_id,
        "display_name": "Alice",
        "permissions": {
            "IsAdministrator": False,
            "EnableMediaPlayback": True,
            "EnableContentDeletion": False,
            "EnableContentDownloading": True,
            "EnableRemoteAccess": None,
            "EnableAllFolders": False,
            "IsDisabled": False,
            "IsHidden": False,
        },
        "library_access": {
            "enable_all_folders": False,
            "enabled_folder_ids": ["bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"],
        },
    }


def test_viewer_inventory_requires_admin_and_returns_only_allowlisted_fields():
    admin_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    alice_id = "0123456789abcdef0123456789abcdef"
    bob_id = "fedcba9876543210fedcba9876543210"

    def reply(request):
        if request.url.path == f"/Users/{admin_id}":
            return httpx.Response(200, json={
                "Id": admin_id, "Policy": {"IsAdministrator": True},
            })
        assert request.url.path == "/Users"
        return httpx.Response(200, json=[
            {"Id": alice_id, "Name": "Alice", "Policy": {
                "IsAdministrator": False, "IsDisabled": False, "IsHidden": False,
                "EnableMediaPlayback": True, "EnableContentDeletion": False,
                "EnableContentDownloading": True, "EnableRemoteAccess": False,
                "EnableAllFolders": True, "EnabledFolders": [],
                "Password": "not-in-inventory",
            }},
            {"Id": admin_id, "Name": "Admin", "Policy": {
                "IsAdministrator": True, "EnableMediaPlayback": True,
                "Password": "also-not-in-inventory",
            }},
            {"Id": bob_id, "Name": "Bob", "Policy": {}},
        ])

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "admin-secret", admin_id,
        transport=httpx.MockTransport(reply),
    )
    inventory = asyncio.run(adapter.inspect_jellyfin_viewer_inventory())

    assert [row["provider_user_id"] for row in inventory] == [alice_id, admin_id, bob_id]
    assert inventory[0]["permissions"]["EnableMediaPlayback"] is True
    assert inventory[0]["library_access"] == {
        "enable_all_folders": True, "enabled_folder_ids": [],
    }
    assert inventory[2]["permissions"]["EnableMediaPlayback"] is None
    assert "Password" not in repr(inventory)
    assert "admin-secret" not in repr(inventory)


def test_viewer_inventory_rejects_non_admin_and_malformed_user_list():
    admin_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

    def non_admin(request):
        assert request.url.path == f"/Users/{admin_id}"
        return httpx.Response(200, json={
            "Id": admin_id, "Policy": {"IsAdministrator": False},
        })

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", admin_id,
        transport=httpx.MockTransport(non_admin),
    )
    with pytest.raises(JellyfinCatalogError, match="administrator"):
        asyncio.run(adapter.inspect_jellyfin_viewer_inventory())

    def malformed(_request):
        if _request.url.path == f"/Users/{admin_id}":
            return httpx.Response(200, json={
                "Id": admin_id, "Policy": {"IsAdministrator": True},
            })
        return httpx.Response(200, json={"Users": []})

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", admin_id,
        transport=httpx.MockTransport(malformed),
    )
    with pytest.raises(JellyfinCatalogError, match="inventory is malformed"):
        asyncio.run(adapter.inspect_jellyfin_viewer_inventory())


def test_migration_file_inventory_maps_paths_without_returning_them(tmp_path):
    user_id = "0123456789abcdef0123456789abcdef"
    library_root = tmp_path / "library"
    library_root.mkdir()
    episodes_root = tmp_path / "episodes"
    episodes_root.mkdir()
    arrival = library_root / "Arrival.mkv"
    arrival.write_bytes(b"media")
    (episodes_root / "episode.mkv").write_bytes(b"episode")
    outside = tmp_path / "outside.mkv"
    outside.write_bytes(b"outside")
    linked = library_root / "linked.mkv"
    linked.symlink_to(outside)
    items = [
        {"Id": "movie-1", "Type": "Movie", "Path": "/jf/movies/Arrival.mkv"},
        {"Id": "movie-2", "Type": "Movie", "Path": "/jf/movies/Arrival.mkv"},
        {"Id": "movie-3", "Type": "Movie", "Path": "/jf/movies/linked.mkv"},
        {"Id": "movie-4", "Type": "Movie", "Path": "/unmapped/movie.mkv"},
        {"Id": "episode-1", "Type": "Episode", "Path": "/jf/episodes/episode.mkv"},
    ]

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": user_id})
        assert request.url.path == "/Items"
        assert request.url.params["UserId"] == user_id
        assert request.url.params["IncludeItemTypes"] == "Movie,Episode"
        assert request.url.params["Fields"] == "Path"
        start = int(request.url.params["StartIndex"])
        limit = int(request.url.params["Limit"])
        return httpx.Response(200, json={
            "Items": items[start:start + limit], "TotalRecordCount": len(items),
        })

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", user_id, page_size=1,
        transport=httpx.MockTransport(reply),
    )
    result = asyncio.run(adapter.inspect_migration_file_inventory({
        "main": ("/jf/movies", library_root),
        "episodes": ("/jf/episodes", episodes_root),
    }))

    assert result["source_item_count"] == 5
    assert result["adoptable_item_count"] == 3
    assert result["roots"] == [
        {"root_id": "episodes", "item_count": 1, "unique_files": 1, "bytes": 7, "unique_bytes": 7},
        {"root_id": "main", "item_count": 2, "unique_files": 1, "bytes": 10, "unique_bytes": 5},
    ]
    assert result["unavailable_items"] == [
        {"provider_item_id": "movie-3", "reason": "symlink_not_adoptable"},
        {"provider_item_id": "movie-4", "reason": "outside_configured_roots"},
    ]
    assert result["duplicate_file_references"] == [{"provider_item_ids": ["movie-1", "movie-2"]}]
    assert result["paths_included"] is False
    assert str(library_root) not in repr(result)
    assert "Arrival.mkv" not in repr(result)

@pytest.mark.parametrize("total", [True, False])
def test_migration_file_inventory_rejects_boolean_total_count(tmp_path, total):
    user_id = "0123456789abcdef0123456789abcdef"
    root = tmp_path / "library"
    root.mkdir()

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": user_id})
        assert request.url.path == "/Items"
        return httpx.Response(200, json={"Items": [], "TotalRecordCount": total})

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", user_id,
        transport=httpx.MockTransport(reply),
    )
    with pytest.raises(JellyfinCatalogError, match="migration file count is malformed"):
        asyncio.run(adapter.inspect_migration_file_inventory({
            "main": ("/jf/movies", root),
        }))


def test_migration_adoption_candidates_are_internal_and_root_relative(tmp_path):
    user_id = "0123456789abcdef0123456789abcdef"
    library_root = tmp_path / "library"
    nested = library_root / "Arrival"
    nested.mkdir(parents=True)
    (nested / "Arrival.mkv").write_bytes(b"adopt without moving")

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": user_id})
        return httpx.Response(200, json={
            "Items": [{"Id": "movie-1", "Type": "Movie", "Path": "/jf/movies/Arrival/Arrival.mkv"}],
            "TotalRecordCount": 1,
        })

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", user_id,
        transport=httpx.MockTransport(reply),
    )
    candidates = asyncio.run(adapter.inspect_migration_adoption_candidates({
        "movies": ("/jf/movies", library_root),
    }))
    assert len(candidates) == 1
    assert candidates[0]["provider_item_id"] == "movie-1"
    assert candidates[0]["root_id"] == "movies"
    assert candidates[0]["relative_path"] == "Arrival/Arrival.mkv"
    assert candidates[0]["local_path"] == str(nested / "Arrival.mkv")


def test_migration_collection_inventory_is_viewer_scoped_and_keeps_order(tmp_path):
    user_id = "0123456789abcdef0123456789abcdef"

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": user_id})
        if request.url.path == "/Items" and request.url.params.get("IncludeItemTypes") == "BoxSet":
            return httpx.Response(200, json={
                "Items": [{
                    "Id": "boxset-1", "Name": "Arrival collection", "Type": "BoxSet",
                    "Overview": "A viewer collection.", "ImageTags": {"Primary": "image-tag"},
                }],
                "TotalRecordCount": 1,
            })
        assert request.url.path == "/Items/boxset-1/Items"
        assert request.url.params["UserId"] == user_id
        start = int(request.url.params["StartIndex"])
        members = [
            {"Id": "movie-1", "Type": "Movie"},
            {"Id": "series-1", "Type": "Series"},
        ]
        return httpx.Response(200, json={
            "Items": members[start:start + 1], "TotalRecordCount": 2,
        })

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", user_id, page_size=1,
        transport=httpx.MockTransport(reply),
    )
    collections = asyncio.run(adapter.inspect_migration_collections())
    assert len(collections) == 1
    assert collections[0]["collection_id"] == "boxset-1"
    assert collections[0]["title"] == "Arrival collection"
    assert collections[0]["member_provider_item_ids"] == ["movie-1", "series-1"]
    assert collections[0]["raw_reference"]["ImageTags"] == {"Primary": "image-tag"}
    assert len(collections[0]["source_revision"]) == 64
    assert str(tmp_path) not in repr(collections)


def test_destination_path_lookup_requires_one_complete_viewer_visible_match(tmp_path):
    destination = tmp_path / "working-set" / "episode.mkv"
    destination.parent.mkdir()
    destination.write_bytes(b"destination media")
    item = {
        "Id": "0123456789abcdef0123456789abcdef", "Type": "Episode",
        "Name": "Episode 1", "Path": str(destination.resolve()),
        "ParentIndexNumber": 2, "IndexNumber": 1,
        "SeriesId": "series-1", "ProviderIds": {"Tvdb": "episode-1"},
    }

    def reply(document):
        def handler(request):
            if request.url.path == "/Users/Me":
                return httpx.Response(200, json={"Id": "jf-user"})
            assert request.url.path == "/Items"
            assert request.url.params["UserId"] == "jf-user"
            assert request.url.params["IncludeItemTypes"] == "Movie,Episode"
            return httpx.Response(200, json=document)
        return handler

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(reply({"Items": [item], "TotalRecordCount": 1})),
    )
    found = asyncio.run(adapter.find_viewer_item_at_path(destination))
    assert found["Id"] == item["Id"]
    assert found["SeriesId"] == "series-1"

    duplicate = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(reply({"Items": [item, item], "TotalRecordCount": 2})),
    )
    with pytest.raises(JellyfinCatalogError, match="More than one"):
        asyncio.run(duplicate.find_viewer_item_at_path(destination))

    truncated = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", page_size=1,
        transport=httpx.MockTransport(reply({"Items": [], "TotalRecordCount": 1})),
    )
    with pytest.raises(JellyfinCatalogError, match="truncated"):
        asyncio.run(truncated.find_viewer_item_at_path(destination))


def test_series_provider_identity_readback_is_viewer_scoped():
    series_id = "0123456789abcdef0123456789abcdef"

    def reply(item_type="Series"):
        def handler(request):
            if request.url.path == "/Users/Me":
                return httpx.Response(200, json={"Id": "jf-user"})
            assert request.url.path == f"/Items/{series_id}"
            assert request.url.params["UserId"] == "jf-user"
            assert request.url.params["Fields"] == "ProviderIds"
            return httpx.Response(200, json={
                "Id": series_id, "Type": item_type, "ProviderIds": {"Tvdb": "series-42"},
            })
        return handler

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(reply()),
    )
    assert asyncio.run(adapter.get_viewer_series_provider_ids(series_id)) == {"Tvdb": "series-42"}

    wrong_type = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(reply("Movie")),
    )
    with pytest.raises(JellyfinCatalogError, match="series identity readback"):
        asyncio.run(wrong_type.get_viewer_series_provider_ids(series_id))


def test_placement_readback_checks_identity_rendition_and_viewer_authorized_range(tmp_path):
    destination = tmp_path / "Arrival.mkv"
    destination.write_bytes(b"media bytes")
    item_id = "0123456789abcdef0123456789abcdef"
    requests = []

    def reply(request):
        requests.append(request)
        assert request.headers["Authorization"] == (
            'MediaBrowser Client="Ozma", Device="Ozma Controller", '
            'DeviceId="ozma-controller", Version="1.0.0", Token="secret"'
        )
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "jf-user"})
        assert request.url.params["UserId"] == "jf-user"
        if request.url.path == f"/Items/{item_id}":
            return httpx.Response(200, json={
                "Id": item_id, "Name": "Arrival", "ProductionYear": 2016,
                "ProviderIds": {"Tmdb": "329865"}, "Path": str(destination),
            })
        if request.url.path == f"/Items/{item_id}/PlaybackInfo":
            return httpx.Response(200, json={"MediaSources": [{
                "Id": "source-1", "Path": str(destination),
                "MediaStreams": [{"Type": "Video", "Codec": "h264", "Width": 1920, "Height": 1080}],
            }]})
        assert request.url.path == f"/Videos/{item_id}/stream"
        assert request.headers["Range"] == "bytes=0-0"
        assert request.url.params["MediaSourceId"] == "source-1"
        return httpx.Response(
            206, content=b"m", headers={"Content-Range": "bytes 0-0/11", "Content-Length": "1"},
        )

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", transport=httpx.MockTransport(reply),
    )
    evidence = asyncio.run(adapter.verify_placed_item(
        item_id=item_id, source_revision="placement-revision-1",
        destination_path=destination, expected_sha256=hashlib.sha256(destination.read_bytes()).hexdigest(),
        title="Arrival", year=2016,
        provider_ids={"Tmdb": "329865"}, media_source_id="source-1",
        video_codec="h264", width=1920, height=1080,
    ))

    assert evidence.kind == OfferEvidenceKind.destination_readback
    assert evidence.source_revision == "placement-revision-1"
    assert evidence.reference == f"jellyfin:{item_id}:source-1"
    assert len(requests) == 4


@pytest.mark.parametrize(("width", "height"), [(True, 1080), (1920, False), (0, 1080), (1920, -1)])
def test_inspect_viewer_playback_sources_rejects_invalid_video_dimensions(width, height):
    item_id = "0123456789abcdef0123456789abcdef"

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "jf-user"})
        if request.url.path == f"/Items/{item_id}":
            return httpx.Response(200, json={
                "Id": item_id, "Type": "Movie", "Path": "/library/Arrival.mp4",
                "ProviderIds": {"Tmdb": "329865"},
            })
        assert request.url.path == f"/Items/{item_id}/PlaybackInfo"
        return httpx.Response(200, json={"MediaSources": [{
            "Id": "source-1", "Path": "/library/Arrival.mp4",
            "MediaStreams": [{
                "Type": "Video", "Codec": "h264", "Width": width, "Height": height,
            }],
        }]})

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", transport=httpx.MockTransport(reply),
    )
    result = asyncio.run(adapter.inspect_viewer_playback_sources(item_id))
    assert result["sources"] == []


def test_inspect_viewer_playback_sources_binds_item_and_bounds_stream_metadata():
    item_id = "0123456789abcdef0123456789abcdef"

    def reply(request):
        assert request.headers["Authorization"] == (
            'MediaBrowser Client="Ozma", Device="Ozma Controller", '
            'DeviceId="ozma-controller", Version="1.0.0", Token="secret"'
        )
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "jf-user"})
        assert request.url.params["UserId"] == "jf-user"
        if request.url.path == f"/Items/{item_id}":
            return httpx.Response(200, json={
                "Id": item_id, "Type": "Movie", "Path": "/library/Arrival.mp4",
                "Name": "Arrival", "ProductionYear": 2016,
                "ProviderIds": {"Tmdb": "329865"},
            })
        assert request.url.path == f"/Items/{item_id}/PlaybackInfo"
        return httpx.Response(200, json={"MediaSources": [{
            "Id": "source-1", "Path": "/library/Arrival.mp4",
            "MediaStreams": [
                {"Type": "Video", "Index": 0, "Codec": "h264", "Width": 1920, "Height": 1080},
                {"Type": "Audio", "Index": 1, "Codec": "aac"},
                {"Type": "Subtitle", "Index": 2, "Codec": "subrip"},
            ],
        }]})

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", transport=httpx.MockTransport(reply),
    )
    result = asyncio.run(adapter.inspect_viewer_playback_sources(item_id))
    assert result["item"]["ProviderIds"] == {"Tmdb": "329865"}
    assert result["sources"][0]["id"] == "source-1"
    assert [stream["Type"] for stream in result["sources"][0]["streams"]] == [
        "Video", "Audio", "Subtitle",
    ]
def test_local_source_resolution_requires_viewer_identity_and_allowed_root(tmp_path):
    source_root = tmp_path / "bulk"
    source_root.mkdir()
    source = source_root / "Arrival.mkv"
    source.write_bytes(b"source media")
    item_id = "0123456789abcdef0123456789abcdef"

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "jf-user"})
        assert request.url.path == f"/Items/{item_id}"
        assert request.url.params["Fields"] == "Path"
        assert request.url.params["UserId"] == "jf-user"
        return httpx.Response(200, json={"Id": item_id, "Path": str(source)})

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", transport=httpx.MockTransport(reply),
    )
    resolved = asyncio.run(adapter.resolve_local_item_path(
        item_id=item_id, allowed_roots=[source_root],
    ))
    assert resolved == source.resolve()
    other_root = tmp_path / "other"
    other_root.mkdir()
    with pytest.raises(JellyfinCatalogError, match="outside configured local roots"):
        asyncio.run(adapter.resolve_local_item_path(
            item_id=item_id, allowed_roots=[other_root],
        ))


def test_local_source_resolution_maps_provider_container_path_under_local_allowlist(tmp_path):
    container_root = "/media"
    local_root = tmp_path / "bulk-media"
    qualification_root = local_root / "ozma-qualification"
    qualification_root.mkdir(parents=True)
    source = qualification_root / "Sintel.2010.720p.mkv"
    source.write_bytes(b"full licensed media")
    item_id = "0123456789abcdef0123456789abcdef"

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "jf-user"})
        assert request.url.path == f"/Items/{item_id}"
        return httpx.Response(200, json={
            "Id": item_id, "Path": f"{container_root}/ozma-qualification/Sintel.2010.720p.mkv",
        })

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        path_mappings={container_root: local_root},
        transport=httpx.MockTransport(reply),
    )
    resolved = asyncio.run(adapter.resolve_local_item_path(
        item_id=item_id, allowed_roots=[qualification_root],
    ))

    assert resolved == source.resolve()
    different_root = tmp_path / "different-root"
    different_root.mkdir()
    with pytest.raises(JellyfinCatalogError, match="outside configured local roots"):
        asyncio.run(adapter.resolve_local_path(
            f"{container_root}/ozma-qualification/Sintel.2010.720p.mkv",
            allowed_roots=[different_root],
        ))


def test_jellyfin_path_mapping_rejects_root_traversal_and_symlink_targets(tmp_path):
    real = tmp_path / "real"
    real.mkdir()
    alias = tmp_path / "alias"
    alias.symlink_to(real, target_is_directory=True)
    with pytest.raises(ValueError, match="safe absolute"):
        JellyfinCatalogAdapter(
            "http://localhost:8096", "secret", "jf-user",
            path_mappings={"/media/../etc": real},
        )
    with pytest.raises(ValueError, match="real directories"):
        JellyfinCatalogAdapter(
            "http://localhost:8096", "secret", "jf-user",
            path_mappings={"/media": alias},
        )


def test_placement_readback_rejects_wrong_identity_before_requesting_playback(tmp_path):
    destination = tmp_path / "Arrival.mkv"
    destination.write_bytes(b"media bytes")
    item_id = "0123456789abcdef0123456789abcdef"

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "jf-user"})
        if request.url.path == f"/Items/{item_id}":
            return httpx.Response(200, json={
                "Id": item_id, "Name": "Alien", "ProductionYear": 2016,
                "ProviderIds": {}, "Path": str(destination),
            })
        pytest.fail("Mismatched identity must be rejected before playback authorization")

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", transport=httpx.MockTransport(reply),
    )
    with pytest.raises(JellyfinCatalogError, match="identity"):
        asyncio.run(adapter.verify_placed_item(
            item_id=item_id, source_revision="r1", destination_path=destination,
            expected_sha256=hashlib.sha256(destination.read_bytes()).hexdigest(),
            title="Arrival", year=2016, video_codec="h264", width=1920, height=1080,
        ))


def test_placement_readback_rejects_credential_for_another_viewer(tmp_path):
    destination = tmp_path / "Arrival.mkv"
    destination.write_bytes(b"media bytes")

    def reply(request):
        assert request.url.path == "/Users/Me"
        return httpx.Response(200, json={"Id": "administrator"})

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "admin-token", "jf-user", transport=httpx.MockTransport(reply),
    )
    with pytest.raises(JellyfinCatalogError, match="not bound to the intended viewer"):
        asyncio.run(adapter.verify_placed_item(
            item_id="0123456789abcdef0123456789abcdef", source_revision="r1",
            destination_path=destination, expected_sha256=hashlib.sha256(destination.read_bytes()).hexdigest(),
            title="Arrival", year=2016,
            video_codec="h264", width=1920, height=1080,
        ))


def test_placement_readback_does_not_accept_full_file_fallback(tmp_path):
    destination = tmp_path / "Arrival.mkv"
    destination.write_bytes(b"media bytes")
    item_id = "0123456789abcdef0123456789abcdef"

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "jf-user"})
        if request.url.path == f"/Items/{item_id}":
            return httpx.Response(200, json={
                "Id": item_id, "Name": "Arrival", "ProductionYear": 2016,
                "ProviderIds": {}, "Path": str(destination),
            })
        if request.url.path == f"/Items/{item_id}/PlaybackInfo":
            return httpx.Response(200, json={"MediaSources": [{
                "Id": "source-1", "Path": str(destination),
                "MediaStreams": [{"Type": "Video", "Codec": "h264", "Width": 1920, "Height": 1080}],
            }]})
        return httpx.Response(200, content=destination.read_bytes())

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", transport=httpx.MockTransport(reply),
    )
    with pytest.raises(JellyfinCatalogError, match="one-byte range"):
        asyncio.run(adapter.verify_placed_item(
            item_id=item_id, source_revision="r1", destination_path=destination,
            expected_sha256=hashlib.sha256(destination.read_bytes()).hexdigest(),
            title="Arrival", year=2016, video_codec="h264", width=1920, height=1080,
        ))


def test_placement_readback_rejects_a_different_rendition(tmp_path):
    destination = tmp_path / "Arrival.mkv"
    destination.write_bytes(b"media bytes")
    item_id = "0123456789abcdef0123456789abcdef"

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "jf-user"})
        if request.url.path == f"/Items/{item_id}":
            return httpx.Response(200, json={
                "Id": item_id, "Name": "Arrival", "ProductionYear": 2016,
                "ProviderIds": {}, "Path": str(destination),
            })
        if request.url.path == f"/Items/{item_id}/PlaybackInfo":
            return httpx.Response(200, json={"MediaSources": [{
                "Id": "source-1", "Path": str(destination),
                "MediaStreams": [{"Type": "Video", "Codec": "hevc", "Width": 3840, "Height": 2160}],
            }]})
        pytest.fail("A mismatched rendition must be rejected before requesting bytes")

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", transport=httpx.MockTransport(reply),
    )
    with pytest.raises(JellyfinCatalogError, match="rendition does not match"):
        asyncio.run(adapter.verify_placed_item(
            item_id=item_id, source_revision="r1", destination_path=destination,
            expected_sha256=hashlib.sha256(destination.read_bytes()).hexdigest(),
            title="Arrival", year=2016, video_codec="h264", width=1920, height=1080,
        ))


def test_placement_readback_requires_viewer_stream_authorization(tmp_path):
    destination = tmp_path / "Arrival.mkv"
    destination.write_bytes(b"media bytes")
    item_id = "0123456789abcdef0123456789abcdef"

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "jf-user"})
        if request.url.path == f"/Items/{item_id}":
            return httpx.Response(200, json={
                "Id": item_id, "Name": "Arrival", "ProductionYear": 2016,
                "ProviderIds": {}, "Path": str(destination),
            })
        if request.url.path == f"/Items/{item_id}/PlaybackInfo":
            return httpx.Response(200, json={"MediaSources": [{
                "Id": "source-1", "Path": str(destination),
                "MediaStreams": [{"Type": "Video", "Codec": "h264", "Width": 1920, "Height": 1080}],
            }]})
        return httpx.Response(403)

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", transport=httpx.MockTransport(reply),
    )
    with pytest.raises(JellyfinCatalogError, match="authorized one-byte range"):
        asyncio.run(adapter.verify_placed_item(
            item_id=item_id, source_revision="r1", destination_path=destination,
            expected_sha256=hashlib.sha256(destination.read_bytes()).hexdigest(),
            title="Arrival", year=2016, video_codec="h264", width=1920, height=1080,
        ))


def test_jellyfin_adapter_paginates_and_commits_a_complete_scoped_snapshot(tmp_path, monkeypatch):
    requests = []

    def reply(request):
        requests.append(request)
        start = int(request.url.params["StartIndex"])
        assert request.url.params["UserId"] == "jf-user"
        fields = request.url.params["Fields"].split(",")
        assert "RunTimeTicks" in fields
        assert {"Overview", "Genres", "People", "ImageTags"} <= set(fields)
        assert not {"Path", "MediaSources", "ExternalUrls"} & set(fields)
        assert request.headers["Authorization"] == (
            'MediaBrowser Client="Ozma", Device="Ozma Controller", '
            'DeviceId="ozma-controller", Version="1.0.0", Token="secret"'
        )
        if start == 0:
            body = {"Items": [_item("jf-1", "Arrival")], "TotalRecordCount": 2}
        else:
            body = {"Items": [_item("jf-2", "Arrival")], "TotalRecordCount": 2}
        return httpx.Response(200, json=body)

    adapter = JellyfinCatalogAdapter(
        "http://127.0.0.1:8096", "secret", "jf-user", page_size=1,
        transport=httpx.MockTransport(_viewer_scoped_sync_reply(reply)),
    )
    index = MediaIndex(tmp_path / "catalog.sqlite")
    staged_page_sizes = []
    stage_page = index.stage_scan_page

    def track_page(provider, scope, generation, items):
        page = tuple(items)
        staged_page_sizes.append(len(page))
        return stage_page(provider, scope, generation, page)

    def reject_batch_sync(*_args, **_kwargs):
        raise AssertionError("full Jellyfin scans must publish staged pages")

    monkeypatch.setattr(index, "stage_scan_page", track_page)
    monkeypatch.setattr(index, "sync", reject_batch_sync)
    result = asyncio.run(adapter.sync(index, "principal/alice"))

    assert result.completed and result.full_scan and result.received == 2
    assert len(requests) == 2
    assert staged_page_sizes == [2]
    rows = index.search("principal/alice", "Arrival")
    assert [row["provider_item_id"] for row in rows] == ["jf-1", "jf-2"]
    assert all(row["principal_scope"] == "principal/alice" for row in rows)
    assert rows[0]["provider_ids"] == {"Tmdb": "123"}
    assert rows[0]["raw_reference"]["UserData"]["PlaybackPositionTicks"] == 42
    assert rows[0]["raw_reference"]["RunTimeTicks"] == 123_000
    assert index.sync_state("jellyfin", "principal/alice")["cursor"]


def test_full_sync_batches_response_pages_without_buffering_the_catalog(tmp_path, monkeypatch):
    items = [_item(f"jf-{number}", f"Title {number}") for number in range(4)]

    def reply(request):
        start = int(request.url.params["StartIndex"])
        limit = int(request.url.params["Limit"])
        return httpx.Response(200, json={
            "Items": items[start:start + limit], "TotalRecordCount": len(items),
        })

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", page_size=2,
        staging_batch_size=3, transport=httpx.MockTransport(_viewer_scoped_sync_reply(reply)),
    )
    index = MediaIndex(tmp_path / "catalog.sqlite")
    staged_sizes = []
    stage = index.stage_scan_page

    def track(provider, scope, generation, page):
        staged_sizes.append(len(page))
        return stage(provider, scope, generation, page)

    monkeypatch.setattr(index, "stage_scan_page", track)

    result = asyncio.run(adapter.sync(index, "principal/alice"))

    assert result.received == 4 and result.full_scan
    assert staged_sizes == [3, 1]
    assert len(index.search("principal/alice", "Title")) == 4


def test_incremental_sync_uses_overlap_watermark_and_never_stales_absent_items(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")

    def full_reply(_request):
        return httpx.Response(200, json={
            "Items": [_item("jf-1", "Arrival"), _item("jf-2", "Dune")],
            "TotalRecordCount": 2,
        })

    full = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", page_size=2,
        transport=httpx.MockTransport(_viewer_scoped_sync_reply(full_reply)),
    )
    asyncio.run(full.sync(index, "principal/alice"))
    initial_cursor = datetime.fromisoformat(
        index.sync_state("jellyfin", "principal/alice")["cursor"]
    )
    initial_full_scan = index.sync_state("jellyfin", "principal/alice")["last_full_scan_at"]
    requests = []

    def delta_reply(request):
        requests.append(request)
        assert "MinDateLastSaved" in request.url.params
        lower_bound = datetime.fromisoformat(request.url.params["MinDateLastSaved"])
        assert lower_bound == initial_cursor - timedelta(minutes=5)
        return httpx.Response(200, json={
            "Items": [_item(
                "jf-1", "Arrival Revised",
                modified_at=(datetime.now(timezone.utc) + timedelta(seconds=1)).isoformat(),
            )], "TotalRecordCount": 1,
        })

    delta = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", page_size=2,
        transport=httpx.MockTransport(_viewer_scoped_sync_reply(delta_reply)),
    )
    result = asyncio.run(delta.sync_incremental(index, "principal/alice"))

    assert result.completed and not result.full_scan and result.stale_marked == 0
    assert index.sync_state("jellyfin", "principal/alice")["last_full_scan_at"] == initial_full_scan
    assert len(requests) == 1
    rows = index.search("principal/alice", "")
    assert rows == []  # Empty searches do not reveal the full catalog.
    assert index.search("principal/alice", "Revised")[0]["provider_item_id"] == "jf-1"
    assert index.search("principal/alice", "Dune", include_stale=False)[0]["freshness"] == "fresh"


@pytest.mark.parametrize(
    ("elapsed_seconds", "expected_full_scan"),
    [(86_399, False), (86_400, True)],
)
def test_incremental_sync_obeys_full_scan_interval_boundary(
    tmp_path, monkeypatch, elapsed_seconds, expected_full_scan,
):
    now = datetime(2026, 12, 15, 12, 0, tzinfo=timezone.utc)

    class FrozenDateTime(datetime):
        @classmethod
        def now(cls, tz=None):
            return now if tz else now.replace(tzinfo=None)

    monkeypatch.setattr("controller.jellyfin_catalog.datetime", FrozenDateTime)
    index = MediaIndex(tmp_path / "catalog.sqlite")
    old_check = now - timedelta(seconds=elapsed_seconds)
    index.sync("jellyfin", "principal/alice", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="gone", principal_scope="principal/alice",
        title="No longer present", media_type="movie", source_revision="r0",
        raw_reference={"Id": "gone"},
    )], cursor=old_check.isoformat(), completed=True, full_scan=True, checked_at=old_check)
    requests = []

    def full_reply(request):
        requests.append(request)
        if expected_full_scan:
            assert "MinDateLastSaved" not in request.url.params
        else:
            assert "MinDateLastSaved" in request.url.params
        return httpx.Response(200, json={"Items": [], "TotalRecordCount": 0})

    def delta_reply(request):
        requests.append(request)
        assert "MinDateLastSaved" in request.url.params
        return httpx.Response(200, json={"Items": [], "TotalRecordCount": 0})

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", page_size=1,
        full_scan_interval_seconds=86_400,
        transport=httpx.MockTransport(_viewer_scoped_sync_reply(
            full_reply if expected_full_scan else delta_reply
        )),
    )
    result = asyncio.run(adapter.sync_incremental(index, "principal/alice"))

    assert result.full_scan is expected_full_scan
    assert result.stale_marked == int(expected_full_scan)
    assert len(requests) == 1
    assert index.search("principal/alice", "No longer present")[0]["freshness"] == (
        "stale" if expected_full_scan else "fresh"
    )


def test_jellyfin_adapter_does_not_reconcile_a_partial_failed_snapshot(tmp_path):
    calls = 0

    def reply(request):
        nonlocal calls
        calls += 1
        if calls == 1:
            return httpx.Response(200, json={"Items": [_item("jf-1", "Arrival")], "TotalRecordCount": 2})
        return httpx.Response(503)

    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "principal/alice", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="old-id", principal_scope="principal/alice",
        title="Existing", media_type="movie", source_revision="r0", raw_reference={"Id": "old-id"},
    )], cursor="previous", completed=True, full_scan=True)
    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user", page_size=1,
        transport=httpx.MockTransport(_viewer_scoped_sync_reply(reply)),
    )
    with pytest.raises(JellyfinCatalogError, match="HTTP 503"):
        asyncio.run(adapter.sync(index, "principal/alice"))

    assert index.search("principal/alice", "Arrival") == []
    old_rows = index.search("principal/alice", "Existing")
    assert len(old_rows) == 1 and old_rows[0]["freshness"] == "unknown"
    assert index.search("principal/alice", "Arrival") == []
    assert index.sync_state("jellyfin", "principal/alice")["state"] == "unavailable"

@pytest.mark.parametrize("total", [True, False])
def test_jellyfin_catalog_rejects_boolean_total_count_and_keeps_old_snapshot_unknown(tmp_path, total):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "principal/alice", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="old-id", principal_scope="principal/alice",
        title="Existing", media_type="movie", source_revision="r0", raw_reference={"Id": "old-id"},
    )], cursor="previous", completed=True, full_scan=True)

    def malformed_total(_request):
        return httpx.Response(200, json={"Items": [], "TotalRecordCount": total})

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(_viewer_scoped_sync_reply(malformed_total)),
    )
    with pytest.raises(JellyfinCatalogError, match="no valid total count"):
        asyncio.run(adapter.sync(index, "principal/alice"))

    rows = index.search("principal/alice", "Existing")
    assert len(rows) == 1 and rows[0]["freshness"] == "unknown"
    assert index.sync_state("jellyfin", "principal/alice")["state"] == "unavailable"


def test_jellyfin_sync_does_not_read_error_response_body(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "principal/alice", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="existing", principal_scope="principal/alice",
        title="Existing", media_type="movie", source_revision="r1",
        raw_reference={"Id": "existing"},
    )], cursor="previous", completed=True, full_scan=True)

    class RefuseReadBody(httpx.AsyncByteStream):
        def __init__(self):
            self.iteration_started = False

        async def __aiter__(self):
            self.iteration_started = True
            raise AssertionError("Jellyfin error body must not be consumed")
            yield b""

        async def aclose(self):
            pass

    error_body = RefuseReadBody()

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "jf-user"})
        return httpx.Response(503, stream=error_body, request=request)

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(reply),
    )
    with pytest.raises(JellyfinCatalogError, match="HTTP 503"):
        asyncio.run(adapter.sync(index, "principal/alice"))

    existing = index.search("principal/alice", "Existing")
    assert len(existing) == 1 and existing[0]["freshness"] == "unknown"
    assert index.sync_state("jellyfin", "principal/alice")["state"] == "unavailable"
    assert not error_body.iteration_started


def test_jellyfin_adapter_sanitizes_malformed_page_and_preserves_existing_rows(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "principal/alice", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="old-id", principal_scope="principal/alice",
        title="Existing", media_type="movie", source_revision="r0", raw_reference={"Id": "old-id"},
    )], cursor="previous", completed=True, full_scan=True)
    requests = []

    def malformed_page(request):
        requests.append(request)
        return httpx.Response(
            200, text='{"Items":[{"Name":"private upstream detail"}', request=request,
        )

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(_viewer_scoped_sync_reply(malformed_page)),
    )
    with pytest.raises(JellyfinCatalogError, match="not valid JSON") as exc_info:
        asyncio.run(adapter.sync(index, "principal/alice"))

    assert "private upstream detail" not in str(exc_info.value)
    assert len(requests) == 1
    old_rows = index.search("principal/alice", "Existing")
    assert len(old_rows) == 1 and old_rows[0]["freshness"] == "unknown"
    assert index.search("principal/alice", "private upstream detail") == []
    assert index.sync_state("jellyfin", "principal/alice")["state"] == "unavailable"


def test_jellyfin_adapter_sanitizes_connection_failure_and_preserves_existing_rows(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "principal/alice", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="old-id", principal_scope="principal/alice",
        title="Existing", media_type="movie", source_revision="r0", raw_reference={"Id": "old-id"},
    )], cursor="previous", completed=True, full_scan=True)
    requests = []

    def connection_failure(request):
        requests.append(request)
        raise httpx.ConnectError("synthetic private connection detail", request=request)

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(_viewer_scoped_sync_reply(connection_failure)),
    )
    with pytest.raises(JellyfinCatalogError, match="unavailable") as exc_info:
        asyncio.run(adapter.sync(index, "principal/alice"))

    assert "private connection detail" not in str(exc_info.value)
    assert len(requests) == 1
    old_rows = index.search("principal/alice", "Existing")
    assert len(old_rows) == 1 and old_rows[0]["freshness"] == "unknown"
    assert index.sync_state("jellyfin", "principal/alice")["state"] == "unavailable"

def test_jellyfin_full_sync_refuses_a_different_authenticated_viewer(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "principal/alice", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="existing", principal_scope="principal/alice",
        title="Existing", media_type="movie", source_revision="r1",
        raw_reference={"Id": "existing"},
    )], cursor="previous", completed=True, full_scan=True)
    requests = []

    def wrong_viewer(request):
        requests.append(request.url.path)
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "different-user"})
        pytest.fail("Catalog items must not be requested for a mismatched viewer")

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(wrong_viewer),
    )
    with pytest.raises(JellyfinCatalogError, match="not bound to the intended viewer"):
        asyncio.run(adapter.sync(index, "principal/alice"))

    assert requests == ["/Users/Me"]
    existing = index.search("principal/alice", "Existing")
    assert len(existing) == 1 and existing[0]["freshness"] == "unknown"
    assert index.sync_state("jellyfin", "principal/alice")["state"] == "unavailable"


def test_jellyfin_incremental_sync_refuses_a_different_authenticated_viewer(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "principal/alice", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="existing", principal_scope="principal/alice",
        title="Existing", media_type="movie", source_revision="r1",
        raw_reference={"Id": "existing"},
    )], cursor=datetime.now(timezone.utc).isoformat(), completed=True, full_scan=True)
    requests = []

    def wrong_viewer(request):
        requests.append(request.url.path)
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "different-user"})
        pytest.fail("Delta items must not be requested for a mismatched viewer")

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(wrong_viewer),
    )
    with pytest.raises(JellyfinCatalogError, match="not bound to the intended viewer"):
        asyncio.run(adapter.sync_incremental(index, "principal/alice"))

    assert requests == ["/Users/Me"]
    existing = index.search("principal/alice", "Existing")
    assert len(existing) == 1 and existing[0]["freshness"] == "unknown"
    assert index.sync_state("jellyfin", "principal/alice")["state"] == "unavailable"



def test_jellyfin_adapter_marks_rejected_credentials_unknown_without_deleting(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "principal/alice", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="jf-1", principal_scope="principal/alice",
        title="Arrival", media_type="movie", source_revision="r1", raw_reference={"Id": "jf-1"},
    )], cursor="c1", completed=True, full_scan=True)
    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(lambda _: httpx.Response(401)),
    )

    with pytest.raises(JellyfinCatalogError, match="credential"):
        asyncio.run(adapter.sync(index, "principal/alice"))

    rows = index.search("principal/alice", "Arrival")
    assert len(rows) == 1 and rows[0]["freshness"] == "unknown"
    assert index.sync_state("jellyfin", "principal/alice")["state"] == "revoked"


def test_incremental_sync_falls_back_to_full_scan_after_an_outage(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    initial = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(_viewer_scoped_sync_reply(lambda _: httpx.Response(200, json={
            "Items": [_item("jf-1", "Arrival"), _item("jf-2", "Dune")], "TotalRecordCount": 2,
        }))),
    )
    asyncio.run(initial.sync(index, "principal/alice"))

    outage_requests = []

    def outage(request):
        outage_requests.append(request)
        assert "MinDateLastSaved" in request.url.params
        return httpx.Response(503)

    failed_delta = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(_viewer_scoped_sync_reply(outage)),
    )
    with pytest.raises(JellyfinCatalogError, match="HTTP 503"):
        asyncio.run(failed_delta.sync_incremental(index, "principal/alice"))
    assert len(outage_requests) == 1
    assert index.sync_state("jellyfin", "principal/alice")["state"] == "unavailable"
    preserved = index.search("principal/alice", "Dune")
    assert len(preserved) == 1 and preserved[0]["freshness"] == "unknown"

    requests = []

    def recovered(request):
        requests.append(request)
        assert "MinDateLastSaved" not in request.url.params
        return httpx.Response(200, json={
            "Items": [_item("jf-1", "Arrival")], "TotalRecordCount": 1,
        })

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "jf-user",
        transport=httpx.MockTransport(_viewer_scoped_sync_reply(recovered)),
    )
    result = asyncio.run(adapter.sync_incremental(index, "principal/alice"))

    assert result.completed and result.full_scan
    assert len(requests) == 1
    assert index.search("principal/alice", "Arrival", include_stale=False)
    removed = index.search("principal/alice", "Dune")
    assert len(removed) == 1 and removed[0]["freshness"] == "stale"


@pytest.mark.parametrize("origin", [
    "http://media.example", "http://user@127.0.0.1:8096", "http://127.0.0.1:8096/?token=x",
])
def test_jellyfin_adapter_rejects_untrusted_origins(origin):
    with pytest.raises(ValueError, match="trusted origin"):
        JellyfinCatalogAdapter(origin, "secret", "jf-user")
