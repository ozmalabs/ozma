def test_conflicting_casefolded_provider_namespaces_remain_unresolved():
    conflicting = project_media_identity(
        "jellyfin", "item-1", "movie", {"Tmdb": "100", "tmdb": "200"},
    )
    assert conflicting is None

    matching = project_media_identity(
        "jellyfin", "item-1", "movie", {"Tmdb": "100", "tmdb": "100"},
    )
    assert matching["work_id"] == "movie:tmdb:100"


def test_unpaired_surrogates_cannot_create_canonical_identity():
    assert project_media_identity("jellyfin", "item-\ud800", "movie", {"Tmdb": "100"}) is None
    assert project_media_identity("jellyfin", "item-1", "movie", {"Tmdb": "\ud800"}) is None
    assert project_media_identity(
        "ozma-local", "/library/movie.mkv", "movie",
        None, reviewed_identity={"namespace": "tmdb", "value": "\ud800"},
    ) is None

