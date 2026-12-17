from controller.media_identity import project_media_identity


def test_same_title_with_distinct_external_ids_remains_distinct():
    first = project_media_identity("jellyfin", "item-1", "movie", {"Tmdb": "100"})
    second = project_media_identity("jellyfin", "item-2", "movie", {"Tmdb": "200"})

    assert first["work_id"] != second["work_id"]
    assert first["edition_id"] != second["edition_id"]


def test_matching_external_work_id_links_providers_but_preserves_editions():
    jellyfin = project_media_identity("jellyfin", "jellyfin-item", "movie", {"Tmdb": "100"})
    plex = project_media_identity("plex", "plex-item", "movie", {"tmdb": "100"})

    assert jellyfin["work_id"] == plex["work_id"]
    assert jellyfin["edition_id"] != plex["edition_id"]


def test_identity_requires_a_supported_stable_external_id():
    assert project_media_identity("jellyfin", "item-1", "movie", {}) is None
    assert project_media_identity("jellyfin", "item-1", "movie", {"tvdb": "1"}) is None
    assert project_media_identity("jellyfin", "item-1", "episode", {"tvdb": "episode-9"})[
        "work_id"
    ] == "episode:tvdb:episode-9"


def test_media_type_namespaces_external_identifiers():
    movie = project_media_identity("jellyfin", "movie-1", "movie", {"tmdb": "100"})
    series = project_media_identity("jellyfin", "series-1", "series", {"tmdb": "100"})

    assert movie["work_id"] != series["work_id"]
