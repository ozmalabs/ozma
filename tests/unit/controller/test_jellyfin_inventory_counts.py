import asyncio

import httpx
import pytest

from controller.jellyfin_catalog import JellyfinCatalogAdapter, JellyfinCatalogError


@pytest.mark.parametrize("total", [True, False])
def test_collection_inventory_rejects_boolean_pagination_totals(total):
    user_id = "0123456789abcdef0123456789abcdef"

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": user_id})
        assert request.url.path == "/Items"
        assert request.url.params["IncludeItemTypes"] == "BoxSet"
        return httpx.Response(200, json={"Items": [], "TotalRecordCount": total})

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", user_id,
        transport=httpx.MockTransport(reply),
    )

    with pytest.raises(JellyfinCatalogError, match="collection count is malformed"):
        asyncio.run(adapter.inspect_migration_collections())


@pytest.mark.parametrize("total", [True, False])
def test_destination_path_lookup_rejects_boolean_pagination_totals(tmp_path, total):
    user_id = "0123456789abcdef0123456789abcdef"
    destination = tmp_path / "Arrival.mkv"
    destination.write_bytes(b"media")

    def reply(request):
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": user_id})
        assert request.url.path == "/Items"
        return httpx.Response(200, json={"Items": [], "TotalRecordCount": total})

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", user_id,
        transport=httpx.MockTransport(reply),
    )

    with pytest.raises(JellyfinCatalogError, match="path lookup count is invalid"):
        asyncio.run(adapter.find_viewer_item_at_path(destination))
