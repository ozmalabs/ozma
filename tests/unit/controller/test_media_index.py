from __future__ import annotations

import multiprocessing
from dataclasses import replace
from datetime import datetime, timedelta, timezone
import hashlib
import stat
import sqlite3
import time

import pytest

import controller.media_index as media_index_module
from controller.media_index import (
    CatalogError,
    CatalogSearchTooBroad,
    InvalidCatalogCursor,
    MediaIndex,
    ProviderMediaItem,
    StaleCatalogCursor,
)
from controller.delivery_offers import (
    DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant,
    OfferReadiness, OfferRequest,
)
from controller.media_optimization import OptimizationJobState, new_optimization_job
from controller.media_acquisition import AcquisitionRecord, AcquisitionState


def item(provider="jellyfin", item_id="jf-1", scope="viewer-a", title="Arrival", revision="r1", year=2016,
         raw_reference=None, media_type="movie", provider_ids=None):
    return ProviderMediaItem(
        provider=provider,
        provider_item_id=item_id,
        principal_scope=scope,
        title=title,
        media_type=media_type,
        release_year=year,
        source_revision=revision,
        provider_ids=provider_ids if provider_ids is not None else {"tmdb": "329865"},
        raw_reference=raw_reference or {"Id": item_id},
        observed_at="2026-12-12T00:00:00Z",
    )


def _pause_publication_after_live_copy(path, ready):
    index = MediaIndex(path)
    connect = index._connect

    def paused_connect():
        db = connect()

        def pause():
            ready.send_bytes(b"live-copy-complete")
            time.sleep(120)

        db.create_function("pause_publish", 0, pause)
        return db

    index._connect = paused_connect
    index.publish_scan("jellyfin", "viewer-a", "generation-crash", cursor="new")


def test_provider_identity_and_viewer_scope_preserve_ambiguous_titles(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [item(), item(item_id="jf-alt", year=2017)],
               cursor="c1", completed=True, full_scan=True)
    index.sync("plex", "viewer-a", [item("plex", "plex-9")], cursor="p1", completed=True, full_scan=True)
    index.sync("jellyfin", "viewer-b", [item(scope="viewer-b", title="Arrival (2016)")],
               cursor="c2", completed=True, full_scan=True)

    a_results = index.search("viewer-a", "Arrival")
    assert [(row["provider"], row["provider_item_id"]) for row in a_results] == [
        ("jellyfin", "jf-1"), ("jellyfin", "jf-alt"), ("plex", "plex-9"),
    ]
    assert all(row["principal_scope"] == "viewer-a" for row in a_results)
    assert len(index.search("viewer-b", "Arrival")) == 1
    assert index.search("viewer-c", "Arrival") == []
    assert a_results[0]["provider_ids"] == {"tmdb": "329865"}
    assert a_results[0]["raw_reference"] == {"Id": "jf-1"}
    assert [row["release_year"] for row in a_results[:2]] == [2016, 2017]
    assert a_results[0]["media_identity"]["work_id"] == "movie:tmdb:329865"
    assert a_results[0]["media_identity"]["work_id"] == a_results[1]["media_identity"]["work_id"]
    assert a_results[0]["media_identity"]["edition_id"] != a_results[1]["media_identity"]["edition_id"]


def test_manual_metadata_overrides_survive_rescan_backup_and_restore(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [item(revision="r1", raw_reference={
        "Id": "jf-1", "Overview": "Provider synopsis", "Genres": ["Drama"],
    })], cursor="c1", completed=True)

    saved = index.set_manual_metadata_overrides(
        "viewer-a", "jellyfin", "jf-1",
        {"Overview": "Corrected synopsis", "Genres": ["Drama", "History"], "Tags": ["favorite"]},
        expected_source_revision="r1",
    )
    assert saved["raw_reference"]["Overview"] == "Provider synopsis"
    assert saved["metadata_overrides"] == {
        "Genres": ["Drama", "History"], "Overview": "Corrected synopsis", "Tags": ["favorite"],
    }
    assert saved["metadata"]["Overview"] == "Corrected synopsis"

    refreshed_source = item(
        title="Arrival Remastered", revision="r2", raw_reference={
            "Id": "jf-1", "Overview": "Updated provider synopsis", "Genres": ["Drama"],
        },
    )
    index.begin_scan("jellyfin", "viewer-a", "rescan-2", expected_count=1)
    index.stage_scan_page("jellyfin", "viewer-a", "rescan-2", [refreshed_source])
    index.publish_scan("jellyfin", "viewer-a", "rescan-2", cursor="c2")
    refreshed = index.get_catalog_item("viewer-a", "jellyfin", "jf-1")
    assert refreshed["title"] == "Arrival Remastered"
    assert refreshed["raw_reference"]["Overview"] == "Updated provider synopsis"
    assert refreshed["metadata"]["Overview"] == "Corrected synopsis"
    assert refreshed["metadata"]["Genres"] == ["Drama", "History"]

    backup = index.backup(tmp_path / "catalog-backup.sqlite")
    restored = MediaIndex(backup)
    assert restored.get_catalog_item("viewer-a", "jellyfin", "jf-1")["metadata_overrides"] == saved[
        "metadata_overrides"
    ]
    with pytest.raises(StaleCatalogCursor):
        restored.set_manual_metadata_overrides(
            "viewer-a", "jellyfin", "jf-1", {"Overview": "Stale edit"},
            expected_source_revision="r1",
        )


def test_reviewed_native_identity_rekeys_offers_and_progress_without_title_matching(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    native = ProviderMediaItem(
        provider="ozma-local", provider_item_id="root0:Arrival-2016.mp4",
        principal_scope="viewer-a", title="Arrival", media_type="movie",
        source_revision="sha256-r1", raw_reference={"root_index": 0, "relative_path": "Arrival-2016.mp4"},
        observed_at="2026-12-14T00:00:00Z",
    )
    alternate_cut = ProviderMediaItem(
        provider="ozma-local", provider_item_id="root0:Arrival-alternate.mp4",
        principal_scope="viewer-a", title="Arrival", media_type="movie",
        source_revision="sha256-alt-r1", raw_reference={
            "root_index": 0, "relative_path": "Arrival-alternate.mp4",
        }, observed_at="2026-12-14T00:00:00Z",
    )
    index.sync("ozma-local", "viewer-a", [native, alternate_cut],
               cursor=None, completed=True, full_scan=True)
    initial = index.get_catalog_item("viewer-a", "ozma-local", native.provider_item_id)
    unreviewed_cut = index.get_catalog_item("viewer-a", "ozma-local", alternate_cut.provider_item_id)
    assert initial["media_identity"]["work_id"].startswith("asset:ozma-local:")
    assert initial["media_identity"]["work_id"] != unreviewed_cut["media_identity"]["work_id"]

    now = datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback, source_revision="sha256-r1",
        observed_at=now, reference="qualification:native-item",
        provider_item_id=native.provider_item_id, content_sha256="a" * 64,
        destination_path_sha256="b" * 64, video_codec="h264", width=1280, height=720,
    )
    offer = DeliveryOffer(
        offer_id="offer:arrival-local", work_id=initial["media_identity"]["work_id"],
        edition_id=initial["media_identity"]["edition_id"], rendition_id="h264-720p",
        provider="ozma-local", provider_item_id=native.provider_item_id,
        principal_scope="viewer-a", source_revision="sha256-r1", readiness=OfferReadiness.ready,
        observed_at=now, width=1280, height=720, video_codec="h264",
        verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant:arrival-local", offer_id=offer.offer_id,
        principal_scope="viewer-a", permissions=frozenset({"playback.read"}),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)
    index.save_playback_progress(
        "viewer-a", offer.work_id, offer.edition_id, 40_000, 120_000, at=now,
    )
    hls_root = tmp_path / "identity-hls"
    hls_root.mkdir(mode=0o700)
    hls_root.chmod(0o700)
    package_root = hls_root / ("c" * 32)
    session_id = "c" * 32
    index.reserve_hls_session(
        session_id, "viewer-a", offer.offer_id, grant.grant_id, package_root,
        expires_at=now + timedelta(hours=1), at=now,
    )
    package_root.mkdir(mode=0o700)
    package_root.chmod(0o700)
    master_playlist = package_root / "master.m3u8"
    master_playlist.write_text("#EXTM3U\n", encoding="ascii")
    master_playlist.chmod(0o600)
    index.publish_hls_session(session_id, total_bytes=10)

    reviewed = index.review_catalog_identity(
        "viewer-a", "ozma-local", native.provider_item_id, "tmdb", "329865",
        expected_source_revision="sha256-r1", reviewed_by="viewer-user", at=now,
    )
    assert reviewed["provider_ids"] == {}
    assert reviewed["reviewed_identity"] == {
        "namespace": "tmdb", "external_id": "329865", "source_revision": "sha256-r1",
        "reviewed_by": "viewer-user", "reviewed_at": now.isoformat(),
    }
    assert reviewed["media_identity"]["work_id"] == "movie:tmdb:329865"
    assert reviewed["media_identity"]["edition_id"] == offer.edition_id
    linked_offer = index.get_delivery_offer("viewer-a", offer.offer_id)
    assert linked_offer and linked_offer.work_id == "movie:tmdb:329865"
    assert index.list_delivery_offers_for_work("viewer-a", "movie:tmdb:329865") == [linked_offer]
    reviewed_cut = index.review_catalog_identity(
        "viewer-a", "ozma-local", alternate_cut.provider_item_id, "tmdb", "329865",
        expected_source_revision="sha256-alt-r1", reviewed_by="viewer-user", at=now,
    )
    assert reviewed_cut["media_identity"]["work_id"] == linked_offer.work_id
    assert reviewed_cut["media_identity"]["edition_id"] != linked_offer.edition_id
    assert {entry["provider_item_id"] for entry in
            index.get_fresh_movie_items_for_tmdb_id("viewer-a", "329865")} == {
                native.provider_item_id, alternate_cut.provider_item_id,
            }
    assert index.authorize_delivery_offer("viewer-a", offer.offer_id, at=now) is not None
    assert index.get_playback_progress("viewer-a", offer.work_id, offer.edition_id) is None
    assert index.get_playback_progress("viewer-a", "movie:tmdb:329865", offer.edition_id)[
        "position_ms"
    ] == 40_000
    assert index.get_hls_session(session_id, "viewer-a", at=now).offer.work_id == "movie:tmdb:329865"
    restored = MediaIndex(index.backup(tmp_path / "identity-review-backup.sqlite"))
    assert restored.get_catalog_item(
        "viewer-a", "ozma-local", native.provider_item_id,
    )["reviewed_identity"]["external_id"] == "329865"
    assert restored.list_delivery_offers_for_work(
        "viewer-a", "movie:tmdb:329865",
    )[0].offer_id == offer.offer_id
    assert restored.get_hls_session(session_id, "viewer-a", at=now).offer.work_id == "movie:tmdb:329865"

    index.sync("ozma-local", "viewer-a", [native], cursor=None, completed=True, full_scan=True)
    assert index.get_catalog_item(
        "viewer-a", "ozma-local", native.provider_item_id,
    )["media_identity"]["work_id"] == "movie:tmdb:329865"
    changed = ProviderMediaItem(
        provider="ozma-local", provider_item_id=native.provider_item_id,
        principal_scope="viewer-a", title="Arrival", media_type="movie",
        source_revision="sha256-r2", raw_reference=native.raw_reference,
        observed_at="2026-12-14T00:01:00Z",
    )
    index.sync("ozma-local", "viewer-a", [changed], cursor=None, completed=True, full_scan=True)
    refreshed = index.get_catalog_item("viewer-a", "ozma-local", native.provider_item_id)
    assert refreshed["reviewed_identity"] is None
    assert refreshed["media_identity"]["work_id"].startswith("asset:ozma-local:")
    assert index.authorize_delivery_offer("viewer-a", offer.offer_id, at=now) is None


def test_reviewed_native_identity_requires_exact_fresh_revision_and_valid_namespace(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    native = ProviderMediaItem(
        provider="ozma-local", provider_item_id="native-1", principal_scope="viewer-a",
        title="A Remake", media_type="movie", source_revision="r1",
        raw_reference={"root_index": 0, "relative_path": "a.mp4"},
        observed_at="2026-12-14T00:00:00Z",
    )
    index.sync("ozma-local", "viewer-a", [native], cursor=None, completed=True, full_scan=True)
    with pytest.raises(StaleCatalogCursor):
        index.review_catalog_identity(
            "viewer-a", "ozma-local", "native-1", "tmdb", "329865",
            expected_source_revision="stale", reviewed_by="reviewer",
        )
    for namespace, external_id in (("tvdb", "123"), ("tmdb", "not-an-id")):
        with pytest.raises(ValueError):
            index.review_catalog_identity(
                "viewer-a", "ozma-local", "native-1", namespace, external_id,
                expected_source_revision="r1", reviewed_by="reviewer",
            )
    assert index.get_catalog_item("viewer-a", "ozma-local", "native-1")["reviewed_identity"] is None


def test_identity_candidates_are_fresh_exact_and_viewer_scoped(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    native = ProviderMediaItem(
        provider="ozma-local", provider_item_id="arrival-native", principal_scope="viewer-a",
        title="Arrival local file", media_type="movie", source_revision="bytes-r1",
        raw_reference={"root_index": 0, "relative_path": "Arrival.mp4"},
        observed_at="2026-12-14T00:00:00Z",
    )
    index.sync("ozma-local", "viewer-a", [native], cursor=None, completed=True, full_scan=True)
    provider_match = item(item_id="arrival-provider", title="Arrival", scope="viewer-a")
    other_work = item(item_id="other-work", title="Arrival remake", scope="viewer-a",
                      provider_ids={"tmdb": "123456"})
    index.sync("jellyfin", "viewer-a", [provider_match, other_work], cursor="a", completed=True)
    other_viewer = item(item_id="private-arrival", title="Arrival private", scope="viewer-b")
    index.sync("jellyfin", "viewer-b", [other_viewer], cursor="b", completed=True)
    index.review_catalog_identity(
        "viewer-a", "ozma-local", "arrival-native", "tmdb", "329865",
        expected_source_revision="bytes-r1", reviewed_by="reviewer",
    )

    candidates, truncated = index.get_fresh_catalog_items_for_identity(
        "viewer-a", "movie", "TMDB", "329865",
    )
    assert not truncated
    assert {(candidate["provider"], candidate["provider_item_id"]) for candidate in candidates} == {
        ("jellyfin", "arrival-provider"), ("ozma-local", "arrival-native"),
    }
    assert all(candidate["media_identity"]["work_id"] == "movie:tmdb:329865" for candidate in candidates)

    limited, truncated = index.get_fresh_catalog_items_for_identity(
        "viewer-a", "movie", "tmdb", "329865", limit=1,
    )
    assert len(limited) == 1 and truncated
    with pytest.raises(ValueError):
        index.get_fresh_catalog_items_for_identity("viewer-a", "movie", "tvdb", "329865")


@pytest.mark.parametrize("overrides", [
    {"Path": "/private/media.mkv"},
    {"Overview": "x" * 20_001},
    {"Genres": ["Drama", ""]},
    {"CommunityRating": float("nan")},
    {"CommunityRating": 10 ** 10_000},
])
def test_manual_metadata_overrides_reject_unsafe_or_malformed_fields(tmp_path, overrides):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [item()], cursor="c1", completed=True)
    with pytest.raises(ValueError):
        index.set_manual_metadata_overrides(
            "viewer-a", "jellyfin", "jf-1", overrides,
            expected_source_revision="r1",
        )


def test_browse_pages_are_scoped_filtered_and_bound_to_the_catalog_snapshot(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [
        item(item_id="jf-b", title="Zulu"),
        item(item_id="jf-a", title="Arrival"),
        item(item_id="jf-series", title="Arrival Series", media_type="series"),
    ], cursor="a1", completed=True, full_scan=True)
    index.sync("plex", "viewer-a", [item("plex", "plex-1", title="A Different Film")],
               cursor="p1", completed=True, full_scan=True)
    index.sync("jellyfin", "viewer-b", [item(scope="viewer-b", item_id="private", title="Private")],
               cursor="b1", completed=True, full_scan=True)

    first = index.browse_page("viewer-a", provider="jellyfin", media_type="movie", limit=1)
    assert [entry["provider_item_id"] for entry in first.items] == ["jf-a"]
    assert first.next_cursor
    second = index.browse_page(
        "viewer-a", provider="jellyfin", media_type="movie", limit=1, cursor=first.next_cursor,
    )
    assert [entry["provider_item_id"] for entry in second.items] == ["jf-b"]
    assert second.next_cursor is None
    with pytest.raises(InvalidCatalogCursor, match="scope or filters"):
        index.browse_page("viewer-a", provider="plex", media_type="movie", limit=1, cursor=first.next_cursor)
    with pytest.raises(InvalidCatalogCursor, match="scope or filters"):
        index.browse_page("viewer-b", provider="jellyfin", media_type="movie", limit=1, cursor=first.next_cursor)

    assert index.get_catalog_item("viewer-a", "jellyfin", "jf-a")["title"] == "Arrival"
    assert index.get_catalog_item("viewer-b", "jellyfin", "jf-a") is None
    assert index.get_catalog_item("viewer-a", "jellyfin", "missing") is None


def test_private_backup_restores_catalog_progress_watchlist_offers_and_grants(tmp_path):
    database = tmp_path / "catalog.sqlite"
    index = MediaIndex(database)
    now = datetime.now(timezone.utc)
    index.sync("jellyfin", "viewer-a", [item(raw_reference={
        "Id": "jf-1", "UserData": {"Played": False, "PlaybackPositionTicks": 42_000_000},
        "RunTimeTicks": 120_000_000,
    })], cursor="cursor-1", completed=True)
    watch, created = index.add_watchlist_entry(
        "viewer-a", "movie:tmdb:329865", "Arrival", media_type="movie",
    )
    assert created
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision="r1", observed_at=now, reference="jellyfin:jf-1:source-1",
        location_id="small-store",
    )
    offer = DeliveryOffer(
        offer_id="offer:small", work_id="movie:tmdb:329865", edition_id="edition:jf-1",
        rendition_id="h264-720p", provider="jellyfin", provider_item_id="jf-1",
        principal_scope="viewer-a", source_revision="r1", readiness=OfferReadiness.ready,
        observed_at=now, width=1280, height=720, video_codec="h264",
        verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant:small", offer_id=offer.offer_id,
        principal_scope="viewer-a", permissions=frozenset({"playback.read"}),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)
    progress = index.save_playback_progress(
        "viewer-a", offer.work_id, offer.edition_id, 42_000, 120_000, at=now,
    )
    source = tmp_path / "optimization-source.mp4"
    source.write_bytes(b"s" * 1000)
    staging = tmp_path / "optimization-staging"
    staging.mkdir()
    destination_root = tmp_path / "optimization-output"
    destination_root.mkdir()
    index.configure_placement_capacity(destination_root, capacity_bytes=2000)
    optimization = new_optimization_job(
        principal_scope="viewer-a", work_id=offer.work_id,
        policy_id="cache-1080p", policy_revision="policy-r1",
        source_revision="asset-r1", source_path=source,
        source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
        staging_root=staging, destination_root=destination_root,
        relative_destination="movie-av1.mp4", minimum_free_bytes=0,
    )
    index.create_optimization_job(optimization)

    snapshot = index.backup(tmp_path / "snapshot.sqlite")
    assert stat.S_IMODE(snapshot.stat().st_mode) == 0o600
    assert index.remove_watchlist_entry("viewer-a", watch["entry_id"])
    assert index.revoke_offer_grant("viewer-a", grant.grant_id, at=now)

    restored = MediaIndex(snapshot)
    restored_optimization = restored.get_optimization_job(optimization.job_id)
    assert restored_optimization is not None
    assert restored_optimization.state == OptimizationJobState.planned
    assert restored.placement_capacity_usage(destination_root)["reserved_bytes"] == optimization.max_output_bytes
    assert restored.list_watchlist_entries("viewer-a")[0]["work_id"] == watch["work_id"]
    assert restored.get_playback_progress(
        "viewer-a", offer.work_id, offer.edition_id,
    ) == progress
    assert restored.get_provider_playback_progress(
        "viewer-a", offer.work_id, "jf-1",
    )["position_ms"] == 4_200
    selected = restored.select_delivery_offer(
        OfferRequest(work_id=offer.work_id, principal_scope=offer.principal_scope), at=now,
    )
    assert selected is not None and selected.offer == offer
    with pytest.raises(CatalogError, match="already exists"):
        index.backup(snapshot)
    restored_copy_path = MediaIndex.restore_backup(snapshot, tmp_path / "restored-copy.sqlite")
    assert stat.S_IMODE(restored_copy_path.stat().st_mode) == 0o600
    restored_copy = MediaIndex(restored_copy_path)
    assert restored_copy.list_watchlist_entries("viewer-a")[0]["work_id"] == watch["work_id"]
    assert restored_copy.get_playback_progress(
        "viewer-a", offer.work_id, offer.edition_id,
    ) == progress
    with pytest.raises(CatalogError, match="already exists"):
        MediaIndex.restore_backup(snapshot, restored_copy_path)


def test_migration_import_adopts_shared_files_and_preserves_newer_local_state(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    library_root = tmp_path / "adopted-library"
    media_file = library_root / "Arrival" / "Arrival.mkv"
    media_file.parent.mkdir(parents=True)
    media_file.write_bytes(b"x" * 4096)
    provider_user = "11111111-1111-4111-8111-111111111111"
    ozma_user = "22222222-2222-4222-8222-222222222222"
    revision = "source-r1"
    source = item(item_id="jf-imported", scope="migration:viewer", revision=revision,
                  raw_reference={
                      "Id": "jf-imported", "Name": "Arrival",
                      "Overview": "Provider overview", "ProviderIds": {"Tmdb": "329865"},
                      "RunTimeTicks": 120_000_000,
                      "UserData": {"Played": False, "PlaybackPositionTicks": 42_000_000},
                  })
    index.sync("jellyfin", "migration:viewer", [source], cursor="initial", completed=True)
    index.set_manual_metadata_overrides(
        "migration:viewer", "jellyfin", "jf-imported", {"Overview": "Local correction"},
        expected_source_revision=revision,
    )
    asset = {
        "principal_scope": "migration:viewer", "provider_item_id": "jf-imported",
        "root_id": "movies", "relative_path": "Arrival/Arrival.mkv", "size_bytes": 4096,
        "source_revision": revision, "content_sha256": hashlib.sha256(media_file.read_bytes()).hexdigest(),
    }
    imported_item = {
        "principal_scope": "migration:viewer", "provider_item_id": "jf-imported",
        "title": "Arrival", "media_type": "movie", "release_year": 2016,
        "provider_ids": {"tmdb": "329865"}, "raw_reference": source.raw_reference,
        "source_revision": revision, "observed_at": "2026-12-13T00:00:00+00:00",
    }
    mapping = {
        "provider_user_id": provider_user, "ozma_user_id": ozma_user,
        "principal_scope": "migration:viewer",
    }
    collection = {
        "principal_scope": "migration:viewer", "collection_id": "boxset-1",
        "title": "Arrival Set", "source_revision": "d" * 64,
        "raw_reference": {"Overview": "Shared collection", "ImageTags": {"Primary": "tag-1"}},
        "member_provider_item_ids": ["jf-imported"],
    }
    run_id = "33333333-3333-4333-8333-333333333333"
    result = index.record_migration_import(
        run_id, "b" * 64, [mapping], [asset], [imported_item],
        [{"principal_scope": "migration:viewer", "root_id": "movies", "local_root": str(library_root)}],
        [collection],
    )
    assert result == {
        "viewer_count": 1, "catalog_item_count": 1,
        "adopted_asset_count": 1, "progress_items_imported": 1,
        "progress_items_reconciled": 0,
        "collection_count": 1, "collection_membership_count": 1,
        "artwork_count": 0, "artwork_bytes": 0,
        "library_access_viewer_count": 0,
    }
    imported = index.get_catalog_item("migration:viewer", "jellyfin", "jf-imported")
    original_work_id = imported["media_identity"]["work_id"]
    assert imported["metadata"]["Overview"] == "Local correction"
    assert imported["raw_reference"]["Overview"] == "Provider overview"
    assert index.get_playback_progress(
        "migration:viewer", "movie:tmdb:329865", "jellyfin:jf-imported",
    )["position_ms"] == 4_200
    adoption = index.list_migration_adoptions("migration:viewer")
    assert len(adoption) == 1
    assert adoption[0]["relative_path"] == "Arrival/Arrival.mkv"
    assert adoption[0]["content_sha256"] == hashlib.sha256(media_file.read_bytes()).hexdigest()
    assert adoption[0]["ownership"] == "shared"
    assert adoption[0]["retirement_eligible"] is False
    assert index.resolve_migration_adoption_path(
        "migration:viewer", "jellyfin", "jf-imported", allowed_roots=[library_root],
    ) == media_file
    with pytest.raises(CatalogError, match="outside configured source roots"):
        index.resolve_migration_adoption_path(
            "migration:viewer", "jellyfin", "jf-imported", allowed_roots=[tmp_path],
        )
    original_bytes = media_file.read_bytes()
    outside_file = tmp_path / "outside.mkv"
    outside_file.write_bytes(original_bytes)
    media_file.unlink()
    media_file.symlink_to(outside_file)
    with pytest.raises(CatalogError, match="symbolic link"):
        index.resolve_migration_adoption_path(
            "migration:viewer", "jellyfin", "jf-imported", allowed_roots=[library_root],
        )
    media_file.unlink()
    media_file.write_bytes(original_bytes)
    assert index.list_migration_viewer_mappings()[0]["ozma_user_id"] == ozma_user
    saved_collection = index.list_migration_collections("migration:viewer")
    assert len(saved_collection) == 1
    assert saved_collection[0]["title"] == "Arrival Set"
    assert saved_collection[0]["member_provider_item_ids"] == ["jf-imported"]

    moved_file = library_root / "Movies" / "Arrival.mkv"
    moved_file.parent.mkdir(parents=True)
    media_file.replace(moved_file)
    moved_asset = {**asset, "relative_path": "Movies/Arrival.mkv"}
    later_provider_item = {
        **imported_item,
        "raw_reference": {
            **source.raw_reference,
            "UserData": {"Played": True, "PlaybackPositionTicks": 120_000_000},
        },
    }
    next_result = index.record_migration_import(
        "44444444-4444-4444-8444-444444444444", "c" * 64,
        [mapping], [moved_asset], [later_provider_item],
        [{"principal_scope": "migration:viewer", "root_id": "movies", "local_root": str(library_root)}],
        [collection],
    )
    assert next_result["progress_items_imported"] == 0
    assert not media_file.exists()
    assert moved_file.read_bytes() == original_bytes
    assert index.list_migration_adoptions("migration:viewer")[0]["relative_path"] == "Movies/Arrival.mkv"
    moved_catalog_item = index.get_catalog_item("migration:viewer", "jellyfin", "jf-imported")
    assert moved_catalog_item["media_identity"]["work_id"] == original_work_id
    assert moved_catalog_item["metadata"]["Overview"] == "Local correction"
    assert index.resolve_migration_adoption_path(
        "migration:viewer", "jellyfin", "jf-imported", allowed_roots=[library_root],
    ) == moved_file
    assert index.get_playback_progress(
        "migration:viewer", "movie:tmdb:329865", "jellyfin:jf-imported",
    )["position_ms"] == 4_200
    assert len(index.list_migration_collections("migration:viewer")) == 1

    restored = MediaIndex(index.backup(tmp_path / "migration-backup.sqlite"))
    assert restored.list_migration_adoptions("migration:viewer")[0]["relative_path"] == "Movies/Arrival.mkv"
    assert restored.list_migration_viewer_mappings()[0]["principal_scope"] == "migration:viewer"
    assert restored.list_migration_collections("migration:viewer")[0]["title"] == "Arrival Set"


def test_migration_move_carries_progress_to_same_content_with_replacement_provider_id(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    root = tmp_path / "library"
    old_path = root / "Big Buck Bunny" / "BigBuckBunny.mp4"
    new_path = root / "Movies" / "BigBuckBunny.mp4"
    old_path.parent.mkdir(parents=True)
    payload = b"byte-identical adopted sample"
    old_path.write_bytes(payload)
    digest = hashlib.sha256(payload).hexdigest()
    scope = "migration:viewer"
    mapping = [{
        "provider_user_id": "11111111-1111-4111-8111-111111111111",
        "ozma_user_id": "22222222-2222-4222-8222-222222222222",
        "principal_scope": scope,
    }]
    provider_ids = {"Tmdb": "10378", "Imdb": "tt1254207"}
    roots = [{"principal_scope": scope, "root_id": "movies", "local_root": str(root)}]

    def catalog(item_id: str, position_ticks: int) -> dict:
        return {
            "principal_scope": scope, "provider_item_id": item_id,
            "title": "Big Buck Bunny", "media_type": "movie", "release_year": 2008,
            "provider_ids": provider_ids,
            "raw_reference": {
                "Id": item_id, "RunTimeTicks": 600_000_000,
                "UserData": {"Played": False, "PlaybackPositionTicks": position_ticks},
            },
            "source_revision": "revision-" + item_id,
            "observed_at": "2026-12-15T00:00:00+00:00",
        }

    def adoption(item_id: str, relative: str) -> dict:
        return {
            "principal_scope": scope, "provider_item_id": item_id,
            "root_id": "movies", "relative_path": relative,
            "size_bytes": len(payload), "source_revision": "revision-" + item_id,
            "content_sha256": digest,
        }

    first = index.record_migration_import(
        "77777777-7777-4777-8777-777777777777", "a" * 64,
        mapping, [adoption("jf-before-move", "Big Buck Bunny/BigBuckBunny.mp4")],
        [catalog("jf-before-move", 42_000_000)], roots, [],
    )
    assert first["progress_items_imported"] == 1
    assert first["progress_items_reconciled"] == 0
    native_progress = index.save_playback_progress(
        scope, "movie:tmdb:10378", "jellyfin:jf-before-move", 7_000, 10_000,
    )

    new_path.parent.mkdir(parents=True)
    old_path.replace(new_path)
    second = index.record_migration_import(
        "88888888-8888-4888-8888-888888888888", "b" * 64,
        mapping, [adoption("jf-after-move", "Movies/BigBuckBunny.mp4")],
        [catalog("jf-after-move", 0)], roots, [],
    )
    assert second["progress_items_imported"] == 0
    assert second["progress_items_reconciled"] == 1
    moved = index.get_catalog_item(scope, "jellyfin", "jf-after-move")
    assert moved["media_identity"] == {
        "work_id": "movie:tmdb:10378", "edition_id": "jellyfin:jf-after-move",
        "identity_namespace": "tmdb", "identity_value": "10378",
    }
    assert index.get_playback_progress(
        scope, "movie:tmdb:10378", "jellyfin:jf-after-move",
    )["position_ms"] == native_progress["position_ms"] == 7_000
    assert index.resolve_migration_adoption_path(
        scope, "jellyfin", "jf-after-move", allowed_roots=[root],
    ) == new_path


@pytest.mark.parametrize("case", ["changed-bytes", "different-work", "ambiguous-predecessor"])
def test_migration_move_does_not_guess_progress_across_unproven_identity(tmp_path, case):
    case_dir = tmp_path / case
    case_dir.mkdir()
    index = MediaIndex(case_dir / "catalog.sqlite")
    root = case_dir / "library"
    root.mkdir(parents=True)
    scope = "migration:viewer"
    mapping = [{
        "provider_user_id": "11111111-1111-4111-8111-111111111111",
        "ozma_user_id": "22222222-2222-4222-8222-222222222222",
        "principal_scope": scope,
    }]
    old_bytes = b"same original media"
    new_bytes = b"changed media bytes" if case == "changed-bytes" else old_bytes
    old_hash = hashlib.sha256(old_bytes).hexdigest()
    new_hash = hashlib.sha256(new_bytes).hexdigest()
    old_ids = ["jf-old"] if case != "ambiguous-predecessor" else ["jf-old-a", "jf-old-b"]
    old_items = []
    old_assets = []
    for old_id in old_ids:
        relative = old_id + ".mkv"
        (root / relative).write_bytes(old_bytes)
        old_items.append({
            "principal_scope": scope, "provider_item_id": old_id,
            "title": "Arrival", "media_type": "movie", "release_year": 2016,
            "provider_ids": {"Tmdb": "329865"},
            "raw_reference": {"Id": old_id, "RunTimeTicks": 120_000_000,
                              "UserData": {"Played": False, "PlaybackPositionTicks": 0}},
            "source_revision": "revision-" + old_id,
            "observed_at": "2026-12-15T00:00:00+00:00",
        })
        old_assets.append({
            "principal_scope": scope, "provider_item_id": old_id,
            "root_id": "movies", "relative_path": relative,
            "size_bytes": len(old_bytes), "source_revision": "revision-" + old_id,
            "content_sha256": old_hash,
        })
    root_mapping = [{"principal_scope": scope, "root_id": "movies", "local_root": str(root)}]
    index.record_migration_import(
        "99999999-9999-4999-8999-999999999991", "a" * 64,
        mapping, old_assets, old_items, root_mapping, [],
    )
    for old_id in old_ids:
        index.save_playback_progress(
            scope, "movie:tmdb:329865", "jellyfin:" + old_id, 4_000, 10_000,
        )

    new_id = "jf-new"
    (root / "new.mkv").write_bytes(new_bytes)
    new_work_id = "movie:tmdb:404" if case == "different-work" else "movie:tmdb:329865"
    new_provider_ids = {"Tmdb": "404"} if case == "different-work" else {"Tmdb": "329865"}
    second = index.record_migration_import(
        "99999999-9999-4999-8999-999999999992", "b" * 64,
        mapping,
        [{
            "principal_scope": scope, "provider_item_id": new_id,
            "root_id": "movies", "relative_path": "new.mkv",
            "size_bytes": len(new_bytes), "source_revision": "revision-new",
            "content_sha256": new_hash,
        }],
        [{
            "principal_scope": scope, "provider_item_id": new_id,
            "title": "Arrival", "media_type": "movie", "release_year": 2016,
            "provider_ids": new_provider_ids,
            "raw_reference": {"Id": new_id, "RunTimeTicks": 120_000_000,
                              "UserData": {"Played": False, "PlaybackPositionTicks": 0}},
            "source_revision": "revision-new",
            "observed_at": "2026-12-15T00:00:00+00:00",
        }],
        root_mapping, [],
    )
    assert second["progress_items_reconciled"] == 0
    assert index.get_playback_progress(
        scope, new_work_id, "jellyfin:" + new_id,
    ) is None


def test_restored_migration_root_rebind_requires_matching_adopted_bytes(tmp_path):
    original_root = tmp_path / "original"
    original_file = original_root / "Movies" / "Arrival.mkv"
    original_file.parent.mkdir(parents=True)
    payload = b"adopted media bytes"
    original_file.write_bytes(payload)
    index = MediaIndex(tmp_path / "catalog.sqlite")
    scope = "migration:viewer"
    provider_item = item(item_id="arrival", scope=scope, raw_reference={"Id": "arrival"})
    digest = hashlib.sha256(payload).hexdigest()
    index.record_migration_import(
        "55555555-5555-4555-8555-555555555555", "e" * 64,
        [{
            "provider_user_id": "11111111-1111-4111-8111-111111111111",
            "ozma_user_id": "22222222-2222-4222-8222-222222222222",
            "principal_scope": scope,
        }],
        [{
            "principal_scope": scope, "provider_item_id": "arrival", "root_id": "movies",
            "relative_path": "Movies/Arrival.mkv", "size_bytes": len(payload),
            "source_revision": "r1", "content_sha256": digest,
        }],
        [{
            "principal_scope": scope, "provider_item_id": "arrival", "title": "Arrival",
            "media_type": "movie", "release_year": 2016,
            "provider_ids": {"tmdb": "329865"}, "raw_reference": provider_item.raw_reference,
            "source_revision": "r1", "observed_at": "2026-12-13T00:00:00+00:00",
        }],
        [{"principal_scope": scope, "root_id": "movies", "local_root": str(original_root)}],
        [],
    )
    snapshot = index.backup(tmp_path / "pre-recovery.sqlite")
    restored = MediaIndex(MediaIndex.restore_backup(snapshot, tmp_path / "restored.sqlite"))
    recovery_root = tmp_path / "recovery" / "media"
    recovery_file = recovery_root / "Movies" / "Arrival.mkv"
    recovery_file.parent.mkdir(parents=True)
    recovery_file.write_bytes(b"wrong file")

    with pytest.raises(CatalogError, match="does not match its adopted identity"):
        restored.rebind_migration_root(scope, "movies", recovery_root)
    assert restored.resolve_migration_adoption_path(
        scope, "jellyfin", "arrival", allowed_roots=[original_root],
    ) == original_file

    recovery_file.write_bytes(payload)
    assert restored.rebind_migration_root(scope, "movies", recovery_root) == recovery_root.resolve()
    assert restored.resolve_migration_adoption_path(
        scope, "jellyfin", "arrival", allowed_roots=[recovery_root],
    ) == recovery_file
    with pytest.raises(CatalogError, match="outside configured source roots"):
        restored.resolve_migration_adoption_path(
            scope, "jellyfin", "arrival", allowed_roots=[original_root],
        )


def test_media_offer_authorization_rechecks_catalog_revision_evidence_and_grant(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    index.sync("jellyfin", "viewer-a", [item()], cursor="c1", completed=True)
    media_path = tmp_path / "Arrival.mp4"
    media_path.write_bytes(b"verified media")
    content_hash = hashlib.sha256(media_path.read_bytes()).hexdigest()
    path_hash = hashlib.sha256(str(media_path.resolve()).encode()).hexdigest()
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision="r1", observed_at=now, reference="jellyfin:jf-1:source-1",
        provider_item_id="jf-1", content_sha256=content_hash,
        destination_path_sha256=path_hash, video_codec="h264", width=1280, height=720,
    )
    offer = DeliveryOffer(
        offer_id="offer:direct", work_id="movie:tmdb:329865", edition_id="edition:jf-1",
        rendition_id="h264-720p", provider="jellyfin", provider_item_id="jf-1",
        principal_scope="viewer-a", source_revision="r1", readiness=OfferReadiness.ready,
        observed_at=now, width=1280, height=720, video_codec="h264",
        verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant:direct", offer_id=offer.offer_id, principal_scope="viewer-a",
        permissions=frozenset({"playback.read"}),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)

    assert index.authorize_delivery_offer("viewer-a", offer.offer_id, at=now) == (offer, grant)
    assert index.authorize_delivery_offer("viewer-b", offer.offer_id, at=now) is None
    assert index.authorize_delivery_offer(
        "viewer-a", offer.offer_id, at=now + timedelta(minutes=6),
    ) is None
    assert index.offer_grant_is_active(
        "viewer-a", offer.offer_id, grant.grant_id, expected_offer=offer, at=now,
    )
    assert index.revoke_offer_grant("viewer-a", grant.grant_id, at=now)
    assert index.authorize_delivery_offer("viewer-a", offer.offer_id, at=now) is None
    assert not index.offer_grant_is_active(
        "viewer-a", offer.offer_id, grant.grant_id, expected_offer=offer, at=now,
    )

    index.put_offer_grant(OfferGrant(
        grant_id="grant:direct-2", offer_id=offer.offer_id, principal_scope="viewer-a",
        permissions=frozenset({"playback.read"}),
    ))
    assert index.authorize_delivery_offer("viewer-a", offer.offer_id, at=now) is not None
    index.sync("jellyfin", "viewer-a", [item(revision="r2")], cursor="c2", completed=True)
    assert index.authorize_delivery_offer("viewer-a", offer.offer_id, at=now) is None


def test_ozma_owned_offer_publishes_and_authorizes_without_jellyfin(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    native_item = item(
        provider="ozma", item_id="asset-local-1", revision="native-r1",
        raw_reference={"Id": "asset-local-1"},
    )
    index.sync("ozma", "viewer-a", [native_item], cursor="native-scan-1", completed=True)
    media_path = tmp_path / "Arrival.mp4"
    media_path.write_bytes(b"ozma-owned media bytes")
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision="native-r1", observed_at=now,
        reference="ozma:asset-local-1:native-r1", provider_item_id="asset-local-1",
        content_sha256=hashlib.sha256(media_path.read_bytes()).hexdigest(),
        destination_path_sha256=hashlib.sha256(str(media_path.resolve()).encode()).hexdigest(),
        video_codec="h264", width=1280, height=720,
    )
    offer = DeliveryOffer(
        offer_id="offer:ozma:asset-local-1", work_id="movie:tmdb:329865",
        edition_id="edition:ozma:asset-local-1", rendition_id="h264-720p",
        provider="ozma", provider_item_id="asset-local-1", principal_scope="viewer-a",
        source_revision="native-r1", readiness=OfferReadiness.ready, observed_at=now,
        width=1280, height=720, video_codec="h264", verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant:ozma:asset-local-1", offer_id=offer.offer_id,
        principal_scope="viewer-a", permissions=frozenset({"playback.read"}),
        valid_from=now, valid_until=now + timedelta(minutes=5),
    )

    assert index.publish_verified_offer(offer, evidence, grant, at=now)
    assert index.authorize_delivery_offer("viewer-a", offer.offer_id, at=now) == (offer, grant)
    assert index.authorize_delivery_offer("viewer-b", offer.offer_id, at=now) is None

    index.sync(
        "ozma", "viewer-a", [item(
            provider="ozma", item_id="asset-local-1", revision="native-r2",
            raw_reference={"Id": "asset-local-1"},
        )], cursor="native-scan-2", completed=True,
    )
    assert index.authorize_delivery_offer("viewer-a", offer.offer_id, at=now) is None


def test_hls_session_reservation_is_durable_bounded_and_expires(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    index.sync("jellyfin", "viewer-a", [item()], cursor="c1", completed=True)
    content = b"hls source"
    media_path = tmp_path / "source.mp4"
    media_path.write_bytes(content)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback, source_revision="r1", observed_at=now,
        reference="jellyfin:jf-1:source-1", provider_item_id="jf-1",
        content_sha256=hashlib.sha256(content).hexdigest(),
        destination_path_sha256=hashlib.sha256(str(media_path.resolve()).encode()).hexdigest(),
        video_codec="h264", width=1280, height=720,
    )
    offer = DeliveryOffer(
        offer_id="offer:hls", work_id="movie:tmdb:329865", edition_id="edition:jf-1",
        rendition_id="h264-720p", provider="jellyfin", provider_item_id="jf-1",
        principal_scope="viewer-a", source_revision="r1", readiness=OfferReadiness.ready,
        observed_at=now, width=1280, height=720, video_codec="h264",
        verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant:hls", offer_id=offer.offer_id, principal_scope="viewer-a",
        permissions=frozenset({"playback.read"}),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)
    root = tmp_path / "hls-root"
    root.mkdir(mode=0o700)
    root.chmod(0o700)
    session_id = "a" * 32
    package_root = root / session_id
    expires_at = now + timedelta(hours=1)

    reserved = index.reserve_hls_session(
        session_id, "viewer-a", offer.offer_id, grant.grant_id, package_root,
        expires_at=expires_at, reserved_bytes=1000, at=now,
    )
    assert reserved.total_bytes == 0
    with pytest.raises(CatalogError, match="capacity is full"):
        index.reserve_hls_session(
            "b" * 32, "viewer-a", offer.offer_id, grant.grant_id, root / ("b" * 32),
            expires_at=expires_at, reserved_bytes=1000, at=now,
        )
    package_root.mkdir(mode=0o700)
    package_root.chmod(0o700)
    master = package_root / "master.m3u8"
    master.write_text("#EXTM3U\n")
    master.chmod(0o600)
    published = index.publish_hls_session(
        session_id, total_bytes=10, subtitle_stream_index=2,
        subtitle_language="eng", subtitle_kind="text",
    )
    assert published.total_bytes == 10
    assert published.subtitle_stream_index == 2
    restored = MediaIndex(index.path)
    assert restored.get_hls_session(session_id, "viewer-a", at=now) == published
    assert restored.get_hls_session(session_id, "viewer-b", at=now) is None
    reusable = restored.find_reusable_hls_session(
        "viewer-a", offer.offer_id, grant.grant_id, None, 2, at=now,
    )
    assert reusable == published
    assert restored.find_reusable_hls_session(
        "viewer-a", offer.offer_id, grant.grant_id, None, None, at=now,
    ) is None
    assert restored.find_reusable_hls_session(
        "viewer-b", offer.offer_id, grant.grant_id, None, 2, at=now,
    ) is None
    assert restored.offer_grant_is_active(
        "viewer-a", offer.offer_id, grant.grant_id, expected_offer=offer, at=now,
    )
    assert restored.discard_hls_session(session_id, principal_scope="viewer-b") is None
    assert restored.get_hls_session(session_id, "viewer-a", at=now) == published

    deleted = restored.cleanup_hls_sessions(at=now + timedelta(hours=2))
    assert deleted == (package_root,)
    assert restored.get_hls_session(session_id, "viewer-a", at=now + timedelta(hours=2)) is None


def test_hls_audio_selection_columns_migrate_existing_index(tmp_path):
    path = tmp_path / "older-index.sqlite"
    with sqlite3.connect(path) as db:
        db.execute("""
            CREATE TABLE media_hls_sessions (
                session_id TEXT PRIMARY KEY, principal_scope TEXT NOT NULL,
                offer_id TEXT NOT NULL, grant_id TEXT NOT NULL, offer_payload TEXT NOT NULL,
                package_root TEXT NOT NULL, source_sha256 TEXT NOT NULL,
                source_revision TEXT NOT NULL, state TEXT NOT NULL,
                reserved_bytes INTEGER NOT NULL, total_bytes INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL, expires_at TEXT NOT NULL
            )
        """)
    path.chmod(0o600)

    MediaIndex(path)
    with sqlite3.connect(path) as db:
        columns = {row[1] for row in db.execute("PRAGMA table_info(media_hls_sessions)")}
    assert {
        "audio_stream_index", "audio_language", "subtitle_stream_index",
        "subtitle_language", "subtitle_kind",
    } <= columns


def test_playback_progress_is_durable_viewer_and_edition_scoped(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    saved = index.save_playback_progress(
        "viewer-a", "movie:tmdb:329865", "edition:cut-1", 3_500, 10_000, at=now,
    )
    assert saved["watched"] is False
    assert index.get_playback_progress("viewer-a", "movie:tmdb:329865", "edition:cut-1") == saved
    assert index.get_playback_progress("viewer-b", "movie:tmdb:329865", "edition:cut-1") is None
    assert index.get_playback_progress("viewer-a", "movie:tmdb:329865", "edition:cut-2") is None

    completed = index.save_playback_progress(
        "viewer-a", "movie:tmdb:329865", "edition:cut-1", 9_100, 10_000,
        at=now + timedelta(seconds=1),
    )
    assert completed["watched"] is True and completed["position_ms"] == 10_000
    restored = MediaIndex(index.path)
    assert restored.get_playback_progress(
        "viewer-a", "movie:tmdb:329865", "edition:cut-1",
    ) == completed

    with pytest.raises(ValueError, match="invalid"):
        restored.save_playback_progress(
            "viewer-a", "movie:tmdb:329865", "edition:cut-1", True, 10_000,
        )


def test_provider_progress_is_fresh_scoped_and_separate_from_native(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    source = ProviderMediaItem(
        provider="jellyfin", provider_item_id="jf-1", principal_scope="viewer-a",
        title="Arrival", media_type="movie", source_revision="jellyfin-r1",
        provider_ids={"Tmdb": "329865"},
        raw_reference={
            "UserData": {"Played": False, "PlaybackPositionTicks": 12_345_678},
            "RunTimeTicks": 120_000_000,
        },
    )
    index.sync("jellyfin", "viewer-a", [source], cursor="c1", completed=True)
    work_id, edition_id = "movie:tmdb:329865", "jellyfin:jf-1"
    provider_progress = index.get_provider_playback_progress(
        "viewer-a", work_id, "jf-1",
    )
    assert provider_progress == {
        "source": "jellyfin", "principal_scope": "viewer-a", "work_id": work_id,
        "edition_id": edition_id, "position_ms": 1_234, "duration_ms": 12_000,
        "watched": False, "source_revision": "jellyfin-r1",
        "observed_at": source.observed_at,
    }
    assert index.get_provider_playback_progress("viewer-b", work_id, "jf-1") is None
    assert index.get_provider_playback_progress("viewer-a", "movie:tmdb:wrong", "jf-1") is None
    assert index.get_provider_playback_progress("viewer-a", work_id, "jf-2") is None

    index.begin_scan("jellyfin", "viewer-a", "failed-generation", 1)
    index.stage_scan_page("jellyfin", "viewer-a", "failed-generation", [
        ProviderMediaItem(
            provider="jellyfin", provider_item_id="jf-1", principal_scope="viewer-a",
            title="Arrival", media_type="movie", source_revision="unpublished",
            provider_ids={"tmdb": "329865"}, raw_reference={},
        ),
    ])
    index.discard_scan("jellyfin", "viewer-a", "failed-generation")
    assert index.get_provider_playback_progress("viewer-a", work_id, "jf-1") == provider_progress

    index.save_playback_progress("viewer-a", work_id, edition_id, 5_000, 12_000)
    assert index.get_playback_progress("viewer-a", work_id, edition_id)["position_ms"] == 5_000
    assert index.get_provider_playback_progress("viewer-a", work_id, "jf-1")["position_ms"] == 1_234

    played_source = ProviderMediaItem(
        provider="jellyfin", provider_item_id="jf-1", principal_scope="viewer-a",
        title="Arrival", media_type="movie", source_revision="jellyfin-r2",
        provider_ids={"tmdb": "329865"}, raw_reference={
            "UserData": {"Played": True, "PlaybackPositionTicks": 5_000_000},
            "RunTimeTicks": 120_000_000,
        },
    )
    index.sync("jellyfin", "viewer-a", [played_source], cursor="c2", completed=True)
    played_progress = index.get_provider_playback_progress("viewer-a", work_id, "jf-1")
    assert played_progress["watched"] is True
    assert played_progress["position_ms"] == played_progress["duration_ms"] == 12_000

    update_without_user_data = ProviderMediaItem(
        provider="jellyfin", provider_item_id="jf-1", principal_scope="viewer-a",
        title="Arrival", media_type="movie", source_revision="jellyfin-r3",
        provider_ids={"tmdb": "329865"}, raw_reference={},
    )
    index.sync(
        "jellyfin", "viewer-a", [update_without_user_data], cursor="c3", completed=True,
    )
    assert index.get_provider_playback_progress("viewer-a", work_id, "jf-1") is None
    assert index.get_playback_progress("viewer-a", work_id, edition_id)["position_ms"] == 5_000

    index.sync("jellyfin", "viewer-a", [], cursor="c4", completed=True, full_scan=True)
    assert index.get_provider_playback_progress("viewer-a", work_id, "jf-1") is None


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
    assert index.sync_state("jellyfin", "viewer-a")["last_full_scan_at"] is not None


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
    assert state["last_full_scan_at"] is not None
    assert state["error"] == "provider_unavailable"

    index.record_unavailable("jellyfin", "viewer-a", revoked=True)
    assert index.sync_state("jellyfin", "viewer-a")["state"] == "revoked"
    assert len(index.search("viewer-a", "Arrival")) == 1


def test_duplicate_incremental_observation_does_not_restart_catalog_generation(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync(
        "jellyfin", "viewer-a", [item()], cursor="c1", completed=True,
        full_scan=True,
    )
    initial = index.sync_state("jellyfin", "viewer-a")["snapshot_revision"]
    initial_page = index.search_page("viewer-a", "Arrival")

    index.sync(
        "jellyfin", "viewer-a",
        [replace(item(), observed_at="2026-12-12T00:05:00Z")],
        cursor="c2", completed=True, full_scan=False,
    )

    assert index.sync_state("jellyfin", "viewer-a")["snapshot_revision"] == initial
    assert index.search_page("viewer-a", "Arrival").snapshot_revision == initial_page.snapshot_revision
    assert index.search("viewer-a", "Arrival")[0]["observed_at"] == "2026-12-12T00:05:00+00:00"

    index.sync(
        "jellyfin", "viewer-a",
        [replace(item(), title="Changed title", source_revision="r2", observed_at="2026-12-12T00:06:00Z")],
        cursor="c3", completed=True, full_scan=False,
    )
    assert index.sync_state("jellyfin", "viewer-a")["snapshot_revision"] == initial + 1
    assert index.search("viewer-a", "Changed title")[0]["freshness"] == "fresh"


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


def test_wal_sidecars_keep_the_catalog_database_permissions(tmp_path):
    path = tmp_path / "catalog.sqlite"
    index = MediaIndex(path)
    with index._connect() as db:
        assert db.execute("PRAGMA journal_mode").fetchone()[0].lower() == "wal"
        index.begin_scan("jellyfin", "viewer-a", "generation", 1)
        index.stage_scan_page("jellyfin", "viewer-a", "generation", [item()])
        for suffix in ("-wal", "-shm"):
            sidecar = path.with_name(path.name + suffix)
            assert sidecar.exists()
            assert sidecar.stat().st_mode & 0o077 == 0
        wal_path = path.with_name(path.name + "-wal")
        wal_path.chmod(0o644)
        with pytest.raises(CatalogError, match="sidecars must be private"):
            index.search_page("viewer-a", "Arrival")


def test_keyset_search_pages_are_stable_unicode_sorted_and_complete(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [
        item(item_id="jf-3", title="Straße"),
        item(item_id="jf-2", title="STRASSE"),
        item(item_id="jf-1", title="Strasse"),
        item(item_id="jf-4", title="Zebra"),
    ], cursor="c1", completed=True, full_scan=True)

    first = index.search_page("viewer-a", "strasse", limit=2)
    second = index.search_page("viewer-a", "strasse", limit=2, cursor=first.next_cursor)

    assert [row["provider_item_id"] for row in (*first.items, *second.items)] == [
        "jf-1", "jf-2", "jf-3",
    ]
    assert first.snapshot_revision == second.snapshot_revision
    assert first.next_cursor is not None and second.next_cursor is None


def test_substring_search_is_aborted_at_the_sqlite_work_budget(tmp_path, monkeypatch):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [
        item(item_id=f"jf-{number}", title=f"Title {number:04d}")
        for number in range(2_000)
    ], cursor="c1", completed=True, full_scan=True)
    monkeypatch.setattr(media_index_module, "SUBSTRING_SEARCH_VM_BUDGET", 1_000)

    with pytest.raises(CatalogSearchTooBroad, match="bounded work budget"):
        index.search_page("viewer-a", "missing", mode="substring")

    # Prefix search remains index-backed and is not subject to the scan budget.
    assert len(index.search_page("viewer-a", "Title", mode="prefix").items) == 100


def test_search_cursor_binds_scope_query_provider_mode_and_page_size(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [
        item(item_id=f"jf-{n}", title=f"Arrival {n}") for n in range(3)
    ], cursor="c1", completed=True, full_scan=True)
    cursor = index.search_page("viewer-a", "Arrival", limit=1).next_cursor
    assert cursor

    for kwargs in (
        {"scope": "viewer-b", "query": "Arrival", "limit": 1},
        {"scope": "viewer-a", "query": "Dune", "limit": 1},
        {"scope": "viewer-a", "query": "Arrival", "limit": 2},
        {"scope": "viewer-a", "query": "Arrival", "limit": 1, "provider": "plex"},
        {"scope": "viewer-a", "query": "Arrival", "limit": 1, "mode": "prefix"},
    ):
        with pytest.raises(InvalidCatalogCursor, match="does not match"):
            index.search_page(
                kwargs.pop("scope"), kwargs.pop("query"), cursor=cursor,
                **{key: value for key, value in kwargs.items()},
            )


def test_search_cursor_rejects_tampering_and_catalog_revision_changes(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [
        item(item_id=f"jf-{n}", title=f"Arrival {n}") for n in range(3)
    ], cursor="c1", completed=True, full_scan=True)
    cursor = index.search_page("viewer-a", "Arrival", limit=1).next_cursor
    assert cursor
    replacement = "B" if cursor[0] != "B" else "A"
    with pytest.raises(InvalidCatalogCursor):
        index.search_page("viewer-a", "Arrival", limit=1, cursor=replacement + cursor[1:])

    index.sync("jellyfin", "viewer-a", [item(item_id="jf-1", title="Arrival 1", revision="r2")],
               cursor="c2", completed=True, full_scan=False)
    with pytest.raises(StaleCatalogCursor, match="changed"):
        index.search_page("viewer-a", "Arrival", limit=1, cursor=cursor)


def test_revocation_invalidates_existing_search_cursors(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [
        item(item_id=f"jf-{n}", title=f"Arrival {n}") for n in range(3)
    ], cursor="c1", completed=True, full_scan=True)
    cursor = index.search_page("viewer-a", "Arrival", limit=1).next_cursor
    assert cursor

    index.record_unavailable("jellyfin", "viewer-a", revoked=True)

    with pytest.raises(StaleCatalogCursor, match="changed"):
        index.search_page("viewer-a", "Arrival", limit=1, cursor=cursor)


def test_search_escapes_wildcards_and_supports_prefix_mode(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [
        item(item_id="percent", title="A 100% Real"),
        item(item_id="plain", title="A 1000 Real"),
        item(item_id="underscore", title="A_B"),
    ], cursor="c1", completed=True, full_scan=True)

    assert [row["provider_item_id"] for row in index.search("viewer-a", "100%")] == ["percent"]
    assert [row["provider_item_id"] for row in index.search("viewer-a", "A_")] == ["underscore"]
    assert [row["provider_item_id"] for row in index.search_page(
        "viewer-a", "A 100", mode="prefix",
    ).items] == ["percent", "plain"]


def test_existing_catalog_schema_migrates_sort_key_and_snapshot_state(tmp_path):
    path = tmp_path / "catalog.sqlite"
    with sqlite3.connect(path) as db:
        db.executescript("""
            CREATE TABLE provider_media_items (
                provider TEXT NOT NULL, principal_scope TEXT NOT NULL,
                provider_item_id TEXT NOT NULL, title TEXT NOT NULL,
                media_type TEXT NOT NULL, release_year INTEGER,
                provider_ids TEXT NOT NULL, raw_reference TEXT NOT NULL,
                source_revision TEXT NOT NULL, observed_at TEXT NOT NULL,
                freshness TEXT NOT NULL,
                PRIMARY KEY(provider,principal_scope,provider_item_id)
            );
            CREATE TABLE media_sync_state (
                provider TEXT NOT NULL, principal_scope TEXT NOT NULL,
                cursor TEXT, completed_at TEXT, checked_at TEXT NOT NULL,
                state TEXT NOT NULL, error TEXT,
                PRIMARY KEY(provider,principal_scope)
            );
            INSERT INTO provider_media_items VALUES (
                'jellyfin','viewer-a','old-1','Straße','movie',2016,'{}','{}','r1',
                '2026-12-12T00:00:00+00:00','fresh'
            );
            INSERT INTO media_sync_state VALUES (
                'jellyfin','viewer-a','legacy-cursor','2026-12-12T00:00:00+00:00',
                '2026-12-12T00:00:00+00:00','complete',NULL
            );
        """)
    path.chmod(0o600)
    index = MediaIndex(path)

    result = index.search_page("viewer-a", "STRASSE")

    assert result.items[0]["provider_item_id"] == "old-1"
    assert result.items[0]["metadata_overrides"] == {}
    assert result.items[0]["metadata"]["Name"] == "Straße"
    assert result.snapshot_revision == 0
    assert index.sync_state("jellyfin", "viewer-a")["last_full_scan_at"] is None
    with index._connect() as db:
        columns = {row[1] for row in db.execute("PRAGMA table_info(media_sync_state)")}
    assert "last_full_scan_at" in columns
    assert "last_full_scan_started_at" in columns


def test_existing_full_scan_checkpoint_backfills_scan_start_metadata(tmp_path):
    path = tmp_path / "catalog.sqlite"
    checkpoint = "2026-12-12T00:00:00+00:00"
    with sqlite3.connect(path) as db:
        db.executescript("""
            CREATE TABLE media_sync_state (
                provider TEXT NOT NULL, principal_scope TEXT NOT NULL,
                cursor TEXT, completed_at TEXT, last_full_scan_at TEXT,
                checked_at TEXT NOT NULL, state TEXT NOT NULL, error TEXT,
                snapshot_revision INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY(provider,principal_scope)
            );
        """)
        db.execute(
            "INSERT INTO media_sync_state VALUES (?,?,?,?,?,?,?,?,?)",
            ("jellyfin", "viewer-a", "cursor", checkpoint, checkpoint,
             checkpoint, "complete", None, 1),
        )
    path.chmod(0o600)

    index = MediaIndex(path)

    with index._connect() as db:
        started_at = db.execute(
            "SELECT last_full_scan_started_at FROM media_sync_state "
            "WHERE provider='jellyfin' AND principal_scope='viewer-a'",
        ).fetchone()[0]
    assert started_at == checkpoint


def test_prefix_search_plan_uses_the_scope_title_index(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [
        item(item_id=f"jf-{n:05d}", title=f"Title {n:05d}") for n in range(2000)
    ], cursor="c1", completed=True, full_scan=True)
    with index._connect() as db:
        db.execute("ANALYZE")
        plan = db.execute(
            "EXPLAIN QUERY PLAN SELECT provider,provider_item_id,principal_scope,title,title_key,"
            "media_type,release_year,provider_ids,raw_reference,source_revision,observed_at,freshness "
            "FROM provider_media_items WHERE principal_scope=? AND title_key LIKE ? ESCAPE '\\' "
            "AND freshness='fresh' ORDER BY title_key COLLATE NOCASE,provider,provider_item_id LIMIT ?",
            ("viewer-a", "title 01%", 101),
        ).fetchall()

    assert any("provider_media_keyset_ci_idx" in row[3]
               and "title_key>? AND title_key<?" in row[3] for row in plan)


def test_schema_initialization_is_not_run_on_catalog_hot_paths(tmp_path, monkeypatch):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [item(item_id="one", title="One")],
               cursor="c1", completed=True)

    def unexpected_schema_init(_db):
        raise AssertionError("schema initialization must not run for each operation")

    monkeypatch.setattr(MediaIndex, "_initialize_schema", staticmethod(unexpected_schema_init))

    assert index.search_page("viewer-a", "One").items[0]["provider_item_id"] == "one"
    assert index.sync_state("jellyfin", "viewer-a")["state"] == "complete"


def test_staged_full_scan_publishes_atomically_and_marks_missing_items_stale(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [
        item(item_id="keep", title="Old title"), item(item_id="remove", title="Removed"),
    ], cursor="old", completed=True, full_scan=True)
    index.begin_scan("jellyfin", "viewer-a", "generation-1", 1)
    index.stage_scan_page("jellyfin", "viewer-a", "generation-1", [
        item(item_id="keep", title="New title", revision="r2"),
    ])

    # Staged pages remain invisible until the atomic generation switch.
    assert index.search("viewer-a", "Old title")[0]["freshness"] == "fresh"
    assert index.search("viewer-a", "New title") == []

    result = index.publish_scan("jellyfin", "viewer-a", "generation-1", cursor="new")

    assert result.received == 1 and result.stale_marked == 1 and result.full_scan
    assert index.search("viewer-a", "New title")[0]["source_revision"] == "r2"
    assert index.search("viewer-a", "Removed")[0]["freshness"] == "stale"
    with index._connect() as db:
        assert db.execute("SELECT COUNT(*) FROM media_scan_generations").fetchone()[0] == 0
        assert db.execute("SELECT COUNT(*) FROM media_scan_items").fetchone()[0] == 0


def test_older_overlapping_full_scan_cannot_replace_newer_snapshot(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    initial = datetime(2026, 12, 12, tzinfo=timezone.utc)
    old_start = initial + timedelta(minutes=1)
    new_start = initial + timedelta(minutes=2)
    new_published = initial + timedelta(minutes=3)
    later_start = initial + timedelta(minutes=2, seconds=30)
    later_published = initial + timedelta(minutes=4)
    old_published = initial + timedelta(minutes=5)
    index.sync(
        "jellyfin", "viewer-a", [item(item_id="initial", title="Initial")],
        cursor="initial", completed=True, full_scan=True, checked_at=initial,
    )
    index.begin_scan("jellyfin", "viewer-a", "older", 1, started_at=old_start)
    index.stage_scan_page("jellyfin", "viewer-a", "older", [
        item(item_id="older-item", title="Older result"),
    ])
    index.begin_scan("jellyfin", "viewer-a", "newer", 1, started_at=new_start)
    index.stage_scan_page("jellyfin", "viewer-a", "newer", [
        item(item_id="newer-item", title="Newer result"),
    ])
    index.begin_scan("jellyfin", "viewer-a", "later", 1, started_at=later_start)
    index.stage_scan_page("jellyfin", "viewer-a", "later", [
        item(item_id="later-item", title="Later-started result"),
    ])

    index.publish_scan(
        "jellyfin", "viewer-a", "newer", cursor="newer", checked_at=new_published,
    )
    # A scan begun after the current scan must remain eligible even if it
    # started before that scan finished.
    index.publish_scan(
        "jellyfin", "viewer-a", "later", cursor="later", checked_at=later_published,
    )
    with pytest.raises(CatalogError, match="superseded by a newer snapshot"):
        index.publish_scan(
            "jellyfin", "viewer-a", "older", cursor="older", checked_at=old_published,
        )

    assert index.sync_state("jellyfin", "viewer-a")["cursor"] == "later"
    assert index.search("viewer-a", "Later-started result")[0]["freshness"] == "fresh"
    assert index.search("viewer-a", "Newer result")[0]["freshness"] == "stale"
    assert index.search("viewer-a", "Older result") == []
    assert index.search("viewer-a", "Initial")[0]["freshness"] == "stale"
    with pytest.raises(CatalogError, match="predates the current snapshot"):
        index.sync(
            "jellyfin", "viewer-a", [item(item_id="direct-old", title="Direct old")],
            cursor="direct-old", completed=True, full_scan=True, checked_at=old_start,
        )
    assert index.sync_state("jellyfin", "viewer-a")["cursor"] == "later"
    assert index.search("viewer-a", "Direct old") == []
    index.discard_scan("jellyfin", "viewer-a", "older")


def test_incomplete_or_duplicate_staged_scan_preserves_published_catalog(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [item(title="Published")],
               cursor="old", completed=True, full_scan=True)
    index.begin_scan("jellyfin", "viewer-a", "generation-1", 2)
    index.stage_scan_page("jellyfin", "viewer-a", "generation-1", [
        item(item_id="duplicate", title="First"),
    ])
    # Replaying a page is idempotent but cannot make the duplicate count as two IDs.
    index.stage_scan_page("jellyfin", "viewer-a", "generation-1", [
        item(item_id="duplicate", title="Replay"),
    ])

    with pytest.raises(CatalogError, match="incomplete or contains duplicate"):
        index.publish_scan("jellyfin", "viewer-a", "generation-1", cursor="new")

    assert index.search("viewer-a", "Published")[0]["freshness"] == "fresh"
    assert index.sync_state("jellyfin", "viewer-a")["cursor"] == "old"


def test_failed_staged_publication_rolls_back_the_live_generation(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer-a", [
        item(item_id="keep", title="Old title"), item(item_id="remove", title="Removed"),
    ], cursor="old", completed=True, full_scan=True)
    index.begin_scan("jellyfin", "viewer-a", "generation-1", 1)
    index.stage_scan_page("jellyfin", "viewer-a", "generation-1", [
        item(item_id="keep", title="New title", revision="r2"),
    ])
    with index._connect() as db:
        db.execute("""
            CREATE TRIGGER reject_stale_publish BEFORE UPDATE OF freshness ON provider_media_items
            WHEN NEW.freshness='stale'
            BEGIN SELECT RAISE(ABORT, 'injected publication failure'); END
        """)

    with pytest.raises(sqlite3.IntegrityError, match="injected publication failure"):
        index.publish_scan("jellyfin", "viewer-a", "generation-1", cursor="new")

    assert index.search("viewer-a", "Old title")[0]["freshness"] == "fresh"
    assert index.search("viewer-a", "New title") == []
    assert index.search("viewer-a", "Removed")[0]["freshness"] == "fresh"
    assert index.sync_state("jellyfin", "viewer-a")["cursor"] == "old"

    with index._connect() as db:
        db.execute("DROP TRIGGER reject_stale_publish")
    result = index.publish_scan("jellyfin", "viewer-a", "generation-1", cursor="new")

    assert result.stale_marked == 1
    assert index.search("viewer-a", "New title")[0]["source_revision"] == "r2"
    assert index.search("viewer-a", "Removed")[0]["freshness"] == "stale"


@pytest.mark.skipif("fork" not in multiprocessing.get_all_start_methods(), reason="requires POSIX process kill")
def test_hard_kill_during_publication_recovers_old_view_and_retryable_generation(tmp_path):
    path = tmp_path / "catalog.sqlite"
    index = MediaIndex(path)
    index.sync("jellyfin", "viewer-a", [
        item(item_id="keep", title="Old title"), item(item_id="remove", title="Removed"),
    ], cursor="old", completed=True, full_scan=True)
    index.begin_scan("jellyfin", "viewer-a", "generation-crash", 1)
    index.stage_scan_page("jellyfin", "viewer-a", "generation-crash", [
        item(item_id="keep", title="New title", revision="r2"),
    ])
    with index._connect() as db:
        db.execute("""
            CREATE TRIGGER pause_before_stale_publish BEFORE UPDATE OF freshness ON provider_media_items
            WHEN NEW.freshness='stale'
            BEGIN SELECT pause_publish(); END
        """)

    context = multiprocessing.get_context("fork")
    parent, child = context.Pipe(duplex=False)
    process = context.Process(target=_pause_publication_after_live_copy, args=(path, child))
    process.start()
    child.close()
    try:
        assert parent.poll(10), "publisher did not reach the in-transaction fault point"
        assert parent.recv_bytes() == b"live-copy-complete"
        process.kill()
        process.join(timeout=10)
        assert not process.is_alive()
    finally:
        if process.is_alive():
            process.kill()
            process.join(timeout=10)
        parent.close()

    recovered = MediaIndex(path)
    assert recovered.search("viewer-a", "Old title")[0]["freshness"] == "fresh"
    assert recovered.search("viewer-a", "New title") == []
    assert recovered.search("viewer-a", "Removed")[0]["freshness"] == "fresh"
    assert recovered.sync_state("jellyfin", "viewer-a")["cursor"] == "old"
    with recovered._connect() as db:
        db.execute("DROP TRIGGER pause_before_stale_publish")

    result = recovered.publish_scan(
        "jellyfin", "viewer-a", "generation-crash", cursor="new",
    )

    assert result.stale_marked == 1
    assert recovered.search("viewer-a", "New title")[0]["source_revision"] == "r2"
    assert recovered.search("viewer-a", "Removed")[0]["freshness"] == "stale"


def test_abandoned_scan_cleanup_removes_only_staging_data(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    started = datetime(2026, 12, 1, tzinfo=timezone.utc)
    index.sync("jellyfin", "viewer-a", [item(title="Published")],
               cursor="old", completed=True, full_scan=True)
    index.begin_scan("jellyfin", "viewer-a", "abandoned", 1, started_at=started)
    index.stage_scan_page("jellyfin", "viewer-a", "abandoned", [item(item_id="staged", title="Staged")])
    index = MediaIndex(tmp_path / "catalog.sqlite")

    removed = index.cleanup_abandoned_scans(older_than=datetime(2026, 12, 2, tzinfo=timezone.utc))

    assert removed == 1
    assert index.search("viewer-a", "Published")[0]["freshness"] == "fresh"
    assert index.search("viewer-a", "Staged") == []


def test_watchlist_is_idempotent_by_work_id_and_scoped(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")

    first, created = index.add_watchlist_entry("user:alice", "tmdb:101", "Same title")
    duplicate, duplicate_created = index.add_watchlist_entry(
        "user:alice", "tmdb:101", "Updated display title",
    )
    other_work, other_created = index.add_watchlist_entry(
        "user:alice", "tmdb:202", "Same title",
    )
    index.add_watchlist_entry("user:bob", "tmdb:101", "Same title")

    assert created and not duplicate_created and other_created
    assert duplicate["entry_id"] == first["entry_id"]
    assert duplicate["title"] == "Same title"
    assert other_work["entry_id"] != first["entry_id"]
    assert [entry["work_id"] for entry in index.list_watchlist_entries("user:alice")] == [
        "tmdb:101", "tmdb:202",
    ]
    assert [entry["work_id"] for entry in index.list_watchlist_entries("user:bob")] == ["tmdb:101"]
    index = MediaIndex(tmp_path / "catalog.sqlite")
    assert [entry["work_id"] for entry in index.list_watchlist_entries("user:alice")] == [
        "tmdb:101", "tmdb:202",
    ]
    assert index.remove_watchlist_entry("user:bob", first["entry_id"]) is False
    assert index.remove_watchlist_entry("user:alice", first["entry_id"]) is True
    assert index.list_watchlist_entries("user:alice")[0]["entry_id"] == other_work["entry_id"]


@pytest.mark.parametrize(
    ("provider_request_id", "evidence"),
    [
        (" ", None),
        ("x" * 129, None),
        (None, "x" * 1001),
    ],
)
def test_acquisition_record_rejects_invalid_provider_metadata(provider_request_id, evidence):
    now = datetime.now(timezone.utc)
    with pytest.raises(ValueError):
        AcquisitionRecord(
            acquisition_id="watch:one", idempotency_key="watch:one",
            principal_scope="user:alice", work_id="movie:tmdb:329865", provider="seerr",
            state=AcquisitionState.unknown, created_at=now, updated_at=now,
            provider_request_id=provider_request_id, evidence=evidence,
        )


def test_acquisition_transition_enforces_record_metadata_limits(tmp_path):
    index = MediaIndex(tmp_path / "media.sqlite")
    now = datetime.now(timezone.utc)
    record = AcquisitionRecord(
        acquisition_id="watch:one", idempotency_key="watch:one",
        principal_scope="user:alice", work_id="movie:tmdb:329865", provider="seerr",
        state=AcquisitionState.submitting, created_at=now, updated_at=now,
    )
    index.begin_acquisition(record)
    with pytest.raises(ValueError, match="Provider request identity"):
        index.transition_acquisition(
            record.acquisition_id, record.principal_scope, AcquisitionState.accepted,
            provider_request_id="x" * 129, at=now + timedelta(seconds=1),
        )
    with pytest.raises(ValueError, match="evidence exceeds"):
        index.transition_acquisition(
            record.acquisition_id, record.principal_scope, AcquisitionState.accepted,
            evidence="x" * 1001, at=now + timedelta(seconds=1),
        )


def test_acquisition_projection_is_durable_idempotent_and_separate_from_watch_state(tmp_path):
    index = MediaIndex(tmp_path / "media.sqlite")
    now = datetime.now(timezone.utc)
    record = AcquisitionRecord(
        acquisition_id="watch:one", idempotency_key="watch:one",
        principal_scope="user:alice", work_id="movie:tmdb:329865", provider="seerr",
        state=AcquisitionState.submitting, created_at=now, updated_at=now,
    )
    saved, created = index.begin_acquisition(record)
    assert created and saved == record
    repeated, repeated_created = index.begin_acquisition(record)
    assert not repeated_created and repeated == record

    accepted = index.transition_acquisition(
        record.acquisition_id, record.principal_scope, AcquisitionState.accepted,
        evidence="Seerr confirmed the request.", at=now + timedelta(seconds=1),
    )
    assert accepted.state == AcquisitionState.accepted
    assert accepted.updated_at == now + timedelta(seconds=1)
    with pytest.raises(CatalogError, match="older than the stored state"):
        index.transition_acquisition(
            record.acquisition_id, record.principal_scope, AcquisitionState.accepted,
            evidence="Late response.", at=now,
        )
    queued = index.transition_acquisition(
        record.acquisition_id, record.principal_scope, AcquisitionState.queued,
        evidence="Radarr reported a matching active queue row.",
        at=now + timedelta(milliseconds=1500),
    )
    refreshed_queue = index.transition_acquisition(
        record.acquisition_id, record.principal_scope, AcquisitionState.queued,
        evidence="Radarr refreshed the matching queue row.", at=now + timedelta(seconds=2),
    )
    stale_queue = index.transition_acquisition(
        record.acquisition_id, record.principal_scope, AcquisitionState.unknown,
        evidence="A complete fresh Radarr queue read no longer contains this movie.",
        at=now + timedelta(seconds=3),
    )
    assert queued.state == AcquisitionState.queued
    assert refreshed_queue.updated_at == now + timedelta(seconds=2)
    assert refreshed_queue.evidence == "Radarr refreshed the matching queue row."
    assert stale_queue.state == AcquisitionState.unknown
    accepted = index.transition_acquisition(
        record.acquisition_id, record.principal_scope, AcquisitionState.accepted,
        evidence="Seerr status still reports the request.",
        at=now + timedelta(seconds=4),
    )
    reopened = MediaIndex(tmp_path / "media.sqlite")
    assert reopened.list_acquisitions("user:bob") == []
    assert reopened.list_acquisitions("user:alice", work_id=record.work_id) == [accepted]

    imported = reopened.transition_acquisition(
        record.acquisition_id, record.principal_scope, AcquisitionState.imported,
        evidence="Jellyfin catalog reported this work available.",
        at=now + timedelta(seconds=5),
    )
    assert imported.state == AcquisitionState.imported
    playable = reopened.transition_acquisition(
        record.acquisition_id, record.principal_scope, AcquisitionState.playable,
        evidence="Receiver reported advancing playback.",
        at=now + timedelta(seconds=6),
    )
    assert playable.state == AcquisitionState.playable
    with pytest.raises(CatalogError, match="cannot transition"):
        reopened.transition_acquisition(
            record.acquisition_id, record.principal_scope, AcquisitionState.unknown,
            at=now + timedelta(seconds=7),
        )
