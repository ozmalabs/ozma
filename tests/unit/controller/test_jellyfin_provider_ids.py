from __future__ import annotations

import pytest

from controller.jellyfin_catalog import JellyfinCatalogAdapter


@pytest.mark.parametrize("provider_ids", [
    {"Tmdb": 123},
    {"Tmdb": True},
    {"Tmdb": ["123"]},
    {"Tmdb": {"id": "123"}},
    {"Tmdb": "   "},
    {" Tmdb": "123"},
    {"Tmdb ": "123"},
    {"Tmdb": " 123"},
    {"Tmdb": "123 "},
])
def test_catalog_projection_drops_malformed_provider_identity_values(provider_ids):
    adapter = JellyfinCatalogAdapter("http://localhost:8096", "secret", "jf-user")

    item = adapter._convert({
        "Id": "movie-invalid-provider-id", "Name": "Odd record", "Type": "Movie",
        "ProviderIds": provider_ids,
    }, "principal/alice")

    assert item.provider_ids == {}
    assert item.raw_reference["ProviderIds"] == provider_ids


def test_catalog_projection_keeps_valid_provider_ids_when_other_values_are_malformed():
    adapter = JellyfinCatalogAdapter("http://localhost:8096", "secret", "jf-user")
    provider_ids = {"Tmdb": "123", "Tvdb": 42, "  ": "456", "Imdb": "tt123"}

    item = adapter._convert({
        "Id": "movie-mixed-provider-ids", "Name": "Odd record", "Type": "Movie",
        "ProviderIds": provider_ids,
    }, "principal/alice")

    assert item.provider_ids == {"Tmdb": "123", "Imdb": "tt123"}
    assert item.raw_reference["ProviderIds"] == provider_ids
