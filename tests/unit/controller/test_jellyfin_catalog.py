from __future__ import annotations

import asyncio
import httpx
import pytest

from controller.jellyfin_catalog import JellyfinCatalogAdapter, JellyfinCatalogError
from controller.media_index import MediaIndex, ProviderMediaItem


def _item(item_id, title):
    return {
        "Id": item_id, "Name": title, "Type": "Movie", "ProductionYear": 2020,
        "ProviderIds": {"Tmdb": "123"}, "DateLastSaved": "2026-12-11T00:00:00Z",
        "UserData": {"Played": False, "PlaybackPositionTicks": 42},
    }


def test_jellyfin_adapter_paginates_and_commits_a_complete_scoped_snapshot(tmp_path):
    requests = []

    def reply(request):
        requests.append(request)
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


        start = int(request.url.params["StartIndex"])
        assert request.url.params["UserId"] == "jf-user"
        assert request.headers["Authorization"] == 'MediaBrowser Token="secret"'
        if start == 0:
            body = {"Items": [_item("jf-1", "Arrival")], "TotalRecordCount": 2}
        else:
            body = {"Items": [_item("jf-2", "Arrival")], "TotalRecordCount": 2}
        return httpx.Response(200, json=body)

    adapter = JellyfinCatalogAdapter(
        "http://127.0.0.1:8096", "secret", "jf-user", page_size=1,
        transport=httpx.MockTransport(reply),
    )
    index = MediaIndex(tmp_path / "catalog.sqlite")
    result = asyncio.run(adapter.sync(index, "principal/alice"))

    assert result.completed and result.full_scan and result.received == 2
    assert len(requests) == 2
    rows = index.search("principal/alice", "Arrival")
    assert [row["provider_item_id"] for row in rows] == ["jf-1", "jf-2"]
    assert all(row["principal_scope"] == "principal/alice" for row in rows)
    assert rows[0]["provider_ids"] == {"Tmdb": "123"}
    assert rows[0]["raw_reference"]["UserData"]["PlaybackPositionTicks"] == 42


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
        transport=httpx.MockTransport(reply),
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
        transport=httpx.MockTransport(malformed_total),
    )
    with pytest.raises(JellyfinCatalogError, match="no valid total count"):
        asyncio.run(adapter.sync(index, "principal/alice"))

    rows = index.search("principal/alice", "Existing")
    assert len(rows) == 1 and rows[0]["freshness"] == "unknown"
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


@pytest.mark.parametrize("origin", [
    "http://media.example", "http://user@127.0.0.1:8096", "http://127.0.0.1:8096/?token=x",
])
def test_jellyfin_adapter_rejects_untrusted_origins(origin):
    with pytest.raises(ValueError, match="trusted origin"):
        JellyfinCatalogAdapter(origin, "secret", "jf-user")
