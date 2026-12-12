from __future__ import annotations

from datetime import datetime, timezone

import pytest

from controller.media_index import CatalogError, MediaIndex, ProviderMediaItem


def item(provider="jellyfin", item_id="jf-1", scope="viewer-a", title="Arrival", revision="r1"):
    return ProviderMediaItem(
        provider=provider,
        provider_item_id=item_id,
        principal_scope=scope,
        title=title,
        media_type="movie",
        release_year=2016,
        source_revision=revision,
        provider_ids={"tmdb": "329865"},
        raw_reference={"Id": item_id},
        observed_at="2026-12-12T00:00:00Z",
    )


def test_provider_identity_and_viewer_scope_preserve_ambiguous_titles(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [item()], cursor="c1", completed=True, full_scan=True)
    index.sync("plex", "viewer-a", [item("plex", "plex-9")], cursor="p1", completed=True, full_scan=True)
    index.sync("jellyfin", "viewer-b", [item(scope="viewer-b", title="Arrival (2016)")],
               cursor="c2", completed=True, full_scan=True)

    a_results = index.search("viewer-a", "Arrival")
    assert [(row["provider"], row["provider_item_id"]) for row in a_results] == [
        ("jellyfin", "jf-1"), ("plex", "plex-9"),
    ]
    assert all(row["principal_scope"] == "viewer-a" for row in a_results)
    assert len(index.search("viewer-b", "Arrival")) == 1
    assert index.search("viewer-c", "Arrival") == []
    assert a_results[0]["provider_ids"] == {"tmdb": "329865"}
    assert a_results[0]["raw_reference"] == {"Id": "jf-1"}


def test_only_completed_full_scan_marks_absent_items_stale(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [item(), item(item_id="jf-2", title="Dune")],
               cursor="c1", completed=True, full_scan=True)

    # A partial page, even when that page completed, cannot imply deletion.
    result = index.sync("jellyfin", "viewer-a", [item(revision="r2")],
                        cursor="c2", completed=True, full_scan=False)
    assert result.stale_marked == 0
    assert len(index.search("viewer-a", "Dune", include_stale=False)) == 1

    result = index.sync("jellyfin", "viewer-a", [item(revision="r3")],
                        cursor="c3", completed=True, full_scan=True)
    assert result.stale_marked == 1
    assert index.search("viewer-a", "Dune")[0]["freshness"] == "stale"
    assert index.search("viewer-a", "Dune", include_stale=False) == []
    assert index.sync_state("jellyfin", "viewer-a")["completed_at"] is not None


def test_incomplete_sync_and_provider_failure_preserve_last_verified_items(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [item()], cursor="c1", completed=True, full_scan=True)
    with pytest.raises(ValueError, match="incomplete sync"):
        index.sync("jellyfin", "viewer-a", [], cursor=None, completed=False, full_scan=True)

    index.record_unavailable("jellyfin", "viewer-a", checked_at=datetime(2026, 12, 12, tzinfo=timezone.utc))
    row = index.search("viewer-a", "Arrival")[0]
    assert row["freshness"] == "unknown"
    state = index.sync_state("jellyfin", "viewer-a")
    assert state["state"] == "unavailable"
    assert state["cursor"] == "c1"
    assert state["completed_at"] is not None
    assert state["error"] == "provider_unavailable"

    index.record_unavailable("jellyfin", "viewer-a", revoked=True)
    assert index.sync_state("jellyfin", "viewer-a")["state"] == "revoked"
    assert len(index.search("viewer-a", "Arrival")) == 1


def test_sync_rejects_cross_scope_and_duplicate_provider_identity(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    with pytest.raises(ValueError, match="match the sync"):
        index.sync("jellyfin", "viewer-a", [item(scope="viewer-b")], cursor="x", completed=True)
    with pytest.raises(ValueError, match="repeat"):
        index.sync("jellyfin", "viewer-a", [item(), item(title="Another title")],
                   cursor="x", completed=True)


def test_catalog_database_must_not_be_group_or_world_accessible(tmp_path):
    path = tmp_path / "catalog.sqlite"
    index = MediaIndex(path)
    index.sync("jellyfin", "viewer-a", [item()], cursor="c1", completed=True)
    path.chmod(0o644)
    with pytest.raises(CatalogError, match="private"):
        index.search("viewer-a", "Arrival")
