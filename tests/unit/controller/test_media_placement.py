from __future__ import annotations

import hashlib
import json
from dataclasses import replace
from pathlib import Path
import sqlite3
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone

import pytest

from controller.media_index import CatalogError, MediaIndex, ProviderMediaItem
from controller.media_placement_worker import recover_batch
from controller.delivery_offers import (
    DeliveryOffer,
    OfferEvidence,
    OfferEvidenceKind,
    OfferGrant,
    OfferReadiness,
    OfferRequest,
)
from controller.media_placement import (
    PlacementAuthorizationError,
    PlacementError,
    PlacementJobState,
    PlacementPolicy,
    select_working_set_targets,
    select_indexed_working_set_targets,
    new_placement_job,
    recover_stale_placement_copies,
    run_placement_copy,
    evict_verified_placement_copy,
    verified_staged_copy,
)
from controller.media_delivery import open_verified_media_file


def _working_catalog_item(item_id, kind, *, scope="viewer/alice", revision="rev-1", **raw):
    provider_ids = {"Tmdb": "movie-1"} if kind == "movie" else {}
    return {
        "provider": "jellyfin", "provider_item_id": item_id,
        "principal_scope": scope, "media_type": kind,
        "provider_ids": provider_ids, "source_revision": revision,
        "freshness": "fresh", "raw_reference": {"Id": item_id, **raw},
    }


def test_placement_policy_persists_with_viewer_scope_and_compare_and_swap(tmp_path):
    index_path = tmp_path / "policy.sqlite"
    destination, staging = roots(tmp_path)
    index = MediaIndex(index_path)
    policy = PlacementPolicy(
        policy_id="small-centre", principal_scope="viewer/alice",
        destination_root=destination, staging_root=staging,
        selected_series_provider_item_id="series-jf-1",
        pinned_movie_work_ids=frozenset({"movie:tmdb:42"}),
        required_audio_track_ids=frozenset({"audio:en"}),
    )

    assert index.put_placement_policy(policy) == 1
    assert MediaIndex(index_path).get_placement_policy("viewer/alice", "small-centre") == (policy, 1)
    assert index.get_placement_policy("viewer/bob", "small-centre") is None
    assert index.list_placement_policies("viewer/bob") == ()

    updated = replace(policy, pinned_movie_work_ids=frozenset({"movie:tmdb:42", "movie:tmdb:99"}))
    assert index.put_placement_policy(updated, expected_revision=1) == 2
    with pytest.raises(CatalogError, match="changed or is unavailable"):
        index.put_placement_policy(policy, expected_revision=1)
    assert MediaIndex(index_path).get_placement_policy("viewer/alice", "small-centre") == (updated, 2)


def _working_offer(
    item, offer_id, *, height=1080, scope="viewer/alice", audio=("en",), subtitles=(),
):
    observed = datetime(2026, 12, 13, tzinfo=timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=item["source_revision"], observed_at=observed,
        reference=f"readback:{offer_id}", provider_item_id=item["provider_item_id"],
    )
    return DeliveryOffer(
        offer_id=offer_id, work_id="movie:tmdb:movie-1", edition_id=f"jellyfin:{item['provider_item_id']}",
        rendition_id=f"rendition:{offer_id}", provider="jellyfin",
        provider_item_id=item["provider_item_id"], principal_scope=scope,
        source_revision=item["source_revision"], readiness=OfferReadiness.ready,
        observed_at=observed, width=1920, height=height, video_codec="h264",
        audio_track_ids=audio, subtitle_track_ids=subtitles,
        verified_readiness_evidence=evidence,
    )


def test_working_set_selects_fresh_scoped_pins_and_latest_two_numbered_episodes():
    catalog = [
        _working_catalog_item("series-1", "series"),
        _working_catalog_item("film-cut-a", "movie", revision="film-a"),
        _working_catalog_item("film-cut-b", "movie", revision="film-b"),
        _working_catalog_item("old-episode", "episode", SeriesId="series-1", ParentIndexNumber=1, IndexNumber=9),
        _working_catalog_item("episode-1", "episode", SeriesId="series-1", ParentIndexNumber=2, IndexNumber=1),
        _working_catalog_item("episode-2", "episode", SeriesId="series-1", ParentIndexNumber=2, IndexNumber=2),
        {**_working_catalog_item("other-viewer", "movie", scope="viewer/bob"), "freshness": "fresh"},
        {**_working_catalog_item("stale-film", "movie"), "freshness": "stale"},
    ]
    offers = [_working_offer(item, f"offer-{item['provider_item_id']}") for item in catalog[:6]]
    offers.extend([
        _working_offer(catalog[1], "wrong-viewer-offer", scope="viewer/bob"),
        _working_offer(catalog[2], "too-tall-offer", height=2160),
    ])

    targets = select_working_set_targets(
        catalog, offers, principal_scope="viewer/alice",
        pinned_movie_work_ids={"movie:tmdb:movie-1"},
        selected_series_provider_item_id="series-1", snapshot_complete=True,
        required_audio_track_ids=frozenset({"en"}),
    )

    assert {target.catalog_item["provider_item_id"] for target in targets} == {
        "film-cut-a", "film-cut-b", "episode-1", "episode-2",
    }
    assert {target.reason for target in targets} == {"pinned_movie", "latest_episode"}
    assert all(target.offer.height <= 1080 for target in targets)
    assert select_working_set_targets(
        catalog, offers, principal_scope="viewer/alice",
        pinned_movie_work_ids={"movie:tmdb:movie-1"},
        selected_series_provider_item_id="series-1", snapshot_complete=True,
        required_subtitle_track_ids=frozenset({"captions-en"}),
    ) == ()


def test_working_set_refuses_incomplete_or_unorderable_snapshots():
    series = _working_catalog_item("series-1", "series")
    pin = _working_catalog_item("film-1", "movie")
    episode = _working_catalog_item("episode-unknown", "episode", SeriesId="series-1")
    offer = _working_offer(pin, "offer-film")
    args = dict(
        principal_scope="viewer/alice", pinned_movie_work_ids={"movie:tmdb:movie-1"},
        selected_series_provider_item_id="series-1",
    )

    assert select_working_set_targets([series, pin], [offer], **args, snapshot_complete=False) == ()
    assert select_working_set_targets(
        [series, pin, episode], [offer], **args, snapshot_complete=True,
    ) == ()


def test_indexed_working_set_requires_complete_sync_and_traverses_one_browse_snapshot(tmp_path):
    index = MediaIndex(tmp_path / "working-set.sqlite")
    scope = "viewer/alice"
    source_items = [
        ProviderMediaItem(
            provider="jellyfin", provider_item_id="series-1", principal_scope=scope,
            title="Series", media_type="series", source_revision="series-r1",
            raw_reference={"Id": "series-1"},
        ),
        ProviderMediaItem(
            provider="jellyfin", provider_item_id="movie-1", principal_scope=scope,
            title="Film", media_type="movie", source_revision="movie-r1",
            provider_ids={"Tmdb": "movie-1"}, raw_reference={"Id": "movie-1"},
        ),
    ]
    index.sync("jellyfin", scope, source_items, cursor="snapshot-1", completed=True, full_scan=True)
    movie_row = {
        **source_items[1].to_dict(), "freshness": "fresh",
    }
    offer = _working_offer(movie_row, "ready-movie")

    targets = select_indexed_working_set_targets(
        index, [offer], principal_scope=scope,
        pinned_movie_work_ids={"movie:tmdb:movie-1"},
        selected_series_provider_item_id="series-1", page_size=1,
    )
    assert [target.offer.offer_id for target in targets] == ["ready-movie"]

    index.sync("jellyfin", scope, [], cursor=None, completed=False)
    assert select_indexed_working_set_targets(
        index, [offer], principal_scope=scope,
        pinned_movie_work_ids={"movie:tmdb:movie-1"},
        selected_series_provider_item_id="series-1", page_size=1,
    ) == ()
def roots(tmp_path):
    library = tmp_path / "library"
    staging = tmp_path / "staging"
    library.mkdir()
    staging.mkdir()
    (library / "movies").mkdir()
    return library, staging


def copy(source, library, staging, *, job_id="copy-1", digest=None, max_bytes=10_000):
    data_hash = hashlib.sha256(source.read_bytes()).hexdigest() if digest is None else digest
    return verified_staged_copy(
        source, staging, library, "movies/film.mkv", job_id=job_id,
        source_revision="provider-revision-4", expected_sha256=data_hash,
        max_bytes=max_bytes,
    )


def test_copy_stages_verifies_publishes_and_retries_idempotently(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"media bytes" * 100)

    receipt = copy(source, library, staging)

    assert receipt.destination_path.read_bytes() == source.read_bytes()
    assert receipt.size_bytes == source.stat().st_size
    assert receipt.source_revision == "provider-revision-4"
    assert not receipt.already_present
    assert not list(staging.iterdir())

    retry = copy(source, library, staging)
    assert retry.already_present
    assert retry.sha256 == receipt.sha256


def test_retry_publishes_a_fully_verified_staged_file(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"stable source")
    digest = hashlib.sha256(source.read_bytes()).hexdigest()
    stage_key = hashlib.sha256(f"copy-1\0{library / 'movies' / 'film.mkv'}".encode()).hexdigest()[:32]
    staged = staging / f".{stage_key}.staged"
    staged.write_bytes(source.read_bytes())

    receipt = copy(source, library, staging, digest=digest)

    assert receipt.destination_path.read_bytes() == b"stable source"
    assert not list(staging.iterdir())


def test_concurrent_retry_for_same_target_is_serialized_and_idempotent(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"concurrent media" * 100)

    with ThreadPoolExecutor(max_workers=2) as pool:
        receipts = list(pool.map(lambda _: copy(source, library, staging), range(2)))

    assert sorted(receipt.already_present for receipt in receipts) == [False, True]
    assert receipts[0].destination_path.read_bytes() == source.read_bytes()
    assert not list(staging.iterdir())


def test_copy_rejects_wrong_digest_and_leaves_no_published_media(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"media")

    with pytest.raises(PlacementError, match="expected content hash"):
        copy(source, library, staging, digest="a" * 64)

    assert not (library / "movies" / "film.mkv").exists()
    assert not list(staging.iterdir())


def test_copy_never_overwrites_different_existing_media(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"new media")
    destination = library / "movies" / "film.mkv"
    destination.write_bytes(b"existing media")

    with pytest.raises(PlacementError, match="different content"):
        copy(source, library, staging)

    assert destination.read_bytes() == b"existing media"


def test_copy_rejects_staging_inside_scan_root_and_symlinked_parent(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"media")
    nested_staging = library / ".stage"
    nested_staging.mkdir()
    outside = tmp_path / "outside"
    outside.mkdir()
    (library / "linked").symlink_to(outside, target_is_directory=True)

    with pytest.raises(PlacementError, match="outside the destination scan root"):
        verified_staged_copy(
            source, nested_staging, library, "movies/film.mkv", job_id="copy-1",
            source_revision="r1", expected_sha256=hashlib.sha256(b"media").hexdigest(),
            max_bytes=100,
        )
    with pytest.raises(PlacementError, match="symlink or non-directory"):
        verified_staged_copy(
            source, staging, library, "linked/film.mkv", job_id="copy-2",
            source_revision="r1", expected_sha256=hashlib.sha256(b"media").hexdigest(),
            max_bytes=100,
        )


def test_copy_rejects_traversal_and_size_overflow(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"media" * 100)
    digest = hashlib.sha256(source.read_bytes()).hexdigest()

    with pytest.raises(ValueError, match="relative path"):
        verified_staged_copy(
            source, staging, library, "../outside.mkv", job_id="copy-1",
            source_revision="r1", expected_sha256=digest, max_bytes=1000,
        )
    with pytest.raises(ValueError, match="relative path"):
        verified_staged_copy(
            source, staging, library, "movies//film.mkv", job_id="copy-1a",
            source_revision="r1", expected_sha256=digest, max_bytes=1000,
        )
    with pytest.raises(PlacementError, match="size limit"):
        copy(source, library, staging, job_id="copy-2", max_bytes=100)
    with pytest.raises(PlacementError, match="free-space headroom"):
        verified_staged_copy(
            source, staging, library, "movies/film.mkv", job_id="copy-3",
            source_revision="r1", expected_sha256=digest, max_bytes=1000,
            minimum_free_bytes=10**20,
        )

    assert not (library / "movies" / "film.mkv").exists()
    assert not list(staging.iterdir())


def make_job(source, library, staging, *, digest=None, work_id="work-1"):
    content_hash = hashlib.sha256(source.read_bytes()).hexdigest() if digest is None else digest
    return new_placement_job(
        principal_scope="viewer-1", work_id=work_id, source_offer_id="bulk-offer",
        source_grant_id="bulk-grant",
        source_path=source, source_revision="provider-revision-4",
        expected_sha256=content_hash, staging_root=staging, destination_root=library,
        relative_destination="movies/film.mkv", max_bytes=10_000,
    )


def placed_catalog_item(offer, *, title="Film", year=2020):
    return ProviderMediaItem(
        provider="jellyfin", provider_item_id=offer.provider_item_id,
        principal_scope=offer.principal_scope, title=title, media_type="movie",
        release_year=year, provider_ids={"Tmdb": "123"},
        source_revision=offer.source_revision,
        raw_reference={
            "Id": offer.provider_item_id, "Type": "Movie", "Name": title,
            "ProductionYear": year, "ProviderIds": {"Tmdb": "123"},
        }, observed_at=offer.observed_at.isoformat(),
    )


def authorize_source_offer(index, job, source, *, observed_at):
    source_evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=job.source_revision,
        observed_at=observed_at,
        reference="jellyfin:0123456789abcdef0123456789abcdef:bulk-source",
        location_id="bulk-jellyfin",
        provider_item_id="0123456789abcdef0123456789abcdef",
        content_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
        destination_path_sha256=hashlib.sha256(str(source.resolve()).encode()).hexdigest(),
        video_codec="h264", width=1280, height=720,
    )
    source_offer = DeliveryOffer(
        offer_id=job.source_offer_id, work_id=job.work_id,
        edition_id="edition-1", rendition_id="bulk-rendition",
        provider="jellyfin", provider_item_id=source_evidence.provider_item_id,
        principal_scope=job.principal_scope, source_revision=job.source_revision,
        readiness=OfferReadiness.ready, observed_at=observed_at,
        width=1280, height=720, video_codec="h264",
        verified_readiness_evidence=source_evidence,
    )
    source_grant = OfferGrant(
        grant_id=job.source_grant_id, offer_id=job.source_offer_id,
        principal_scope=job.principal_scope,
        permissions=frozenset({"playback.read"}),
        valid_from=observed_at - timedelta(minutes=1),
    )
    index.put_delivery_offer(source_offer)
    index.put_offer_grant(source_grant)
    return source_grant


def persist_job(index, job, source):
    authorize_source_offer(index, job, source, observed_at=job.created_at)
    return index.create_placement_job(job)


def test_persisted_copy_job_recovers_after_restart_and_source_loss(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"durable copy" * 100)
    index_path = tmp_path / "catalog.db"
    job = make_job(source, library, staging)
    first = persist_job(MediaIndex(index_path), job, source)
    duplicate = MediaIndex(index_path).create_placement_job(job)

    assert first.job_id == duplicate.job_id
    assert first.state == PlacementJobState.planned

    reopened = MediaIndex(index_path)
    copying = reopened.mark_placement_copying(job.job_id)
    assert copying.state == PlacementJobState.copying and copying.attempts == 1
    verified_staged_copy(
        job.source_path, job.staging_root, job.destination_root, job.relative_destination,
        job_id=job.job_id, source_revision=job.source_revision,
        expected_sha256=job.expected_sha256, max_bytes=job.max_bytes,
    )
    source.unlink()
    completed = run_placement_copy(reopened, job.job_id)

    assert completed.state == PlacementJobState.copied
    assert completed.copy_receipt is not None
    assert completed.copy_receipt.destination_path.read_bytes() == b"durable copy" * 100
    assert completed.attempts == 1


def test_recovery_worker_reconciles_stale_published_copy_after_source_loss(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"published before controller restart")
    now = datetime.now(timezone.utc)
    old = now - timedelta(hours=1)
    job = new_placement_job(
        principal_scope="viewer-1", work_id="work-1", source_offer_id="bulk-offer",
        source_grant_id="bulk-grant",
        source_path=source, source_revision="r1",
        expected_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
        staging_root=staging, destination_root=library,
        relative_destination="movies/film.mkv", max_bytes=10_000, now=now,
    )
    index = MediaIndex(tmp_path / "catalog.db")
    persist_job(index, job, source)
    index.mark_placement_copying(job.job_id, at=now)
    copied = verified_staged_copy(
        source, staging, library, job.relative_destination,
        job_id=job.job_id, source_revision=job.source_revision,
        expected_sha256=job.expected_sha256, max_bytes=job.max_bytes,
    )
    assert not copied.already_present
    source.unlink()
    interrupted = index.get_placement_job(job.job_id)
    aged = replace(interrupted, updated_at=old)
    with sqlite3.connect(tmp_path / "catalog.db") as db:
        db.execute(
            "UPDATE media_placement_jobs SET updated_at=?,payload=? WHERE job_id=?",
            (old.isoformat(), json.dumps(aged.to_dict()), job.job_id),
        )

    recovered = recover_stale_placement_copies(
        index, before=now - timedelta(minutes=5),
    )

    assert len(recovered) == 1
    assert recovered[0].state == PlacementJobState.copied
    assert recovered[0].copy_receipt is not None
    assert recovered[0].copy_receipt.already_present
    assert recovered[0].copy_receipt.destination_path.read_bytes() == b"published before controller restart"


def test_recovery_worker_ignores_recent_jobs(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"media")
    now = datetime.now(timezone.utc)
    recent = make_job(source, library, staging)
    index = MediaIndex(tmp_path / "catalog.db")
    persist_job(index, recent, source)
    index.mark_placement_copying(recent.job_id, at=now)

    assert recover_stale_placement_copies(index, before=now - timedelta(minutes=5)) == ()
    with pytest.raises(ValueError, match="timezone"):
        index.list_stale_placement_jobs(before=datetime(2026, 1, 1))


def test_failed_persisted_copy_can_retry_after_source_becomes_available(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    wanted = b"expected-copy"
    source.write_bytes(wanted)
    job = make_job(source, library, staging, digest=hashlib.sha256(wanted).hexdigest())
    index = MediaIndex(tmp_path / "catalog.db")
    persist_job(index, job, source)
    source.write_bytes(b"x" * len(wanted))

    with pytest.raises(PlacementError, match="expected content hash"):
        run_placement_copy(index, job.job_id)
    failed = index.get_placement_job(job.job_id)
    assert failed is not None and failed.state == PlacementJobState.failed
    assert not (library / "movies" / "film.mkv").exists()

    source.write_bytes(wanted)
    retried = run_placement_copy(index, job.job_id)
    assert retried.state == PlacementJobState.copied
    assert retried.attempts == 2


def test_persisted_copy_job_rejects_idempotency_key_reconfiguration(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"media")
    job = make_job(source, library, staging)
    index = MediaIndex(tmp_path / "catalog.db")
    persist_job(index, job, source)

    with pytest.raises(CatalogError, match="conflicts with an existing job"):
        index.create_placement_job(replace(job, max_bytes=job.max_bytes + 1))


def test_verified_readback_atomically_publishes_ready_offer_and_grant(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"media bytes")
    job = make_job(source, library, staging, work_id="movie:tmdb:123")
    index = MediaIndex(tmp_path / "catalog.db")
    persist_job(index, job, source)
    copied = run_placement_copy(index, job.job_id)
    now = datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=job.source_revision,
        observed_at=now,
        reference="jellyfin:0123456789abcdef0123456789abcdef:source-1",
        location_id="small-jellyfin",
        provider_item_id="0123456789abcdef0123456789abcdef",
        content_sha256=job.expected_sha256,
        destination_path_sha256=hashlib.sha256(
            str((library / "movies/film.mkv").resolve()).encode()
        ).hexdigest(),
        video_codec="h264", width=1280, height=720,
    )
    offer = DeliveryOffer(
        offer_id="small-copy-1", work_id=job.work_id, edition_id="edition-1",
        rendition_id="rendition-720p", provider="jellyfin",
        provider_item_id="0123456789abcdef0123456789abcdef",
        principal_scope=job.principal_scope, source_revision=job.source_revision,
        readiness=OfferReadiness.ready, observed_at=now, width=1280, height=720,
        video_codec="h264", verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant-small-copy-1", offer_id=offer.offer_id,
        principal_scope=job.principal_scope,
        permissions=frozenset({"playback.read"}), valid_from=now - timedelta(seconds=1),
    )

    destination_item = placed_catalog_item(offer)
    verified = index.complete_placement_offer(
        job.job_id, evidence, offer, grant, destination_item, at=now,
    )

    assert verified.state == PlacementJobState.verified
    assert verified.copy_receipt == copied.copy_receipt
    assert verified.readback_evidence == evidence
    selection = index.select_delivery_offer(
        OfferRequest(work_id=job.work_id, principal_scope=job.principal_scope), at=now,
    )
    assert selection is not None and selection.offer.offer_id == offer.offer_id
    assert index.complete_placement_offer(
        job.job_id, evidence, offer, grant, destination_item, at=now,
    ) == verified
    assert run_placement_copy(index, job.job_id) == verified


def test_verified_placement_eviction_waits_for_readers_withdraws_offer_and_releases_capacity(tmp_path):
    import os

    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"media bytes")
    job = make_job(source, library, staging, work_id="movie:tmdb:123")
    index = MediaIndex(tmp_path / "catalog.db")
    index.configure_placement_capacity(library, capacity_bytes=1000)
    authorize_source_offer(index, job, source, observed_at=datetime.now(timezone.utc))
    index.create_placement_job(job)
    copied = run_placement_copy(index, job.job_id)
    now = datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=job.source_revision,
        observed_at=now,
        reference="jellyfin:0123456789abcdef0123456789abcdef:source-1",
        location_id="small-jellyfin",
        provider_item_id="0123456789abcdef0123456789abcdef",
        content_sha256=copied.copy_receipt.sha256,
        destination_path_sha256=hashlib.sha256(
            str((library / job.relative_destination).resolve()).encode()
        ).hexdigest(),
        video_codec="h264", width=1280, height=720,
    )
    offer = DeliveryOffer(
        offer_id=f"placement:{job.job_id}", work_id=job.work_id,
        edition_id="edition-1", rendition_id="rendition-720p", provider="jellyfin",
        provider_item_id=evidence.provider_item_id, principal_scope=job.principal_scope,
        source_revision=job.source_revision, readiness=OfferReadiness.ready,
        observed_at=now, width=1280, height=720, video_codec="h264",
        verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id=f"grant-placement-{job.job_id}", offer_id=offer.offer_id,
        principal_scope=job.principal_scope,
        permissions=frozenset({"playback.read"}), valid_from=now - timedelta(seconds=1),
    )
    index.complete_placement_offer(
        job.job_id, evidence, offer, grant, placed_catalog_item(offer), at=now,
    )
    destination = library / job.relative_destination
    private_hls_root = tmp_path / "private-hls"
    private_hls_root.mkdir(mode=0o700)
    private_hls_root.chmod(0o700)
    hls_session_id = "a" * 32
    index.reserve_hls_session(
        hls_session_id, job.principal_scope, offer.offer_id, grant.grant_id,
        private_hls_root / hls_session_id,
        expires_at=now + timedelta(minutes=5), at=now,
    )
    with pytest.raises(CatalogError, match="active HLS playback session"):
        evict_verified_placement_copy(index, job.job_id, at=now)
    index.discard_hls_session(hls_session_id)

    fd, *_rest = open_verified_media_file(
        destination, expected_sha256=evidence.content_sha256,
        expected_path_sha256=evidence.destination_path_sha256,
    )
    try:
        with pytest.raises(PlacementError, match="active reader"):
            evict_verified_placement_copy(index, job.job_id, at=now)
    finally:
        os.close(fd)
    assert index.get_placement_job(job.job_id).state == PlacementJobState.verified
    assert index.authorize_delivery_offer(job.principal_scope, offer.offer_id, at=now) is not None

    evicted = evict_verified_placement_copy(index, job.job_id, at=now + timedelta(seconds=1))

    assert evicted.state == PlacementJobState.evicted
    assert not destination.exists()
    assert index.authorize_delivery_offer(
        job.principal_scope, offer.offer_id, at=now + timedelta(seconds=1),
    ) is None
    assert index.placement_capacity_usage(library)["committed_bytes"] == 0
    assert index.placement_capacity_usage(library)["reserved_bytes"] == 0
    assert evict_verified_placement_copy(index, job.job_id) == evicted
    assert run_placement_copy(index, job.job_id) == evicted

    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_bytes(source.read_bytes())
    observed = index.reconcile_placement_capacity(library)
    assert observed["observed_unmanaged_bytes"] == source.stat().st_size
    destination.unlink()
    index.reconcile_placement_capacity(library)

    reactivated = index.create_placement_job(job)
    assert reactivated.state == PlacementJobState.planned
    assert index.placement_capacity_usage(library)["reserved_bytes"] == source.stat().st_size
    recopied = run_placement_copy(index, job.job_id)
    assert recopied.state == PlacementJobState.copied and recopied.attempts == 2
    refreshed_at = now + timedelta(seconds=2)
    refreshed_evidence = replace(evidence, observed_at=refreshed_at)
    refreshed_offer = replace(
        offer, observed_at=refreshed_at,
        verified_readiness_evidence=refreshed_evidence,
    )
    refreshed_grant = OfferGrant(
        grant_id=f"grant-placement-{job.job_id}:2", offer_id=offer.offer_id,
        principal_scope=job.principal_scope,
        permissions=frozenset({"playback.read"}),
        valid_from=refreshed_at - timedelta(seconds=1),
    )
    verified_again = index.complete_placement_offer(
        job.job_id, refreshed_evidence, refreshed_offer, refreshed_grant,
        placed_catalog_item(refreshed_offer), at=refreshed_at,
    )
    assert verified_again.state == PlacementJobState.verified
    assert index.authorize_delivery_offer(
        job.principal_scope, offer.offer_id, at=refreshed_at,
    ) is not None


def test_shared_library_fixture_drives_verified_cache_capacity_grant_and_eviction(tmp_path):
    import os
    import time

    from controller.media_identity import project_media_identity

    vendored_path = (
        Path(__file__).resolve().parents[3]
        / "tests" / "fixtures" / "media"
        / "shared-media-library-coherence-fb2e7736.json"
    )
    provenance = json.loads(vendored_path.with_name(
        "shared-media-library-coherence-fb2e7736.provenance.json"
    ).read_text())
    vendored_bytes = vendored_path.read_bytes()
    assert hashlib.sha256(vendored_bytes).hexdigest() == provenance["sha256"] == (
        "725b3617d34f86a0fe95f6927890c86f139a8cd4964b96d063d84dffeca0b489"
    )
    assert len(vendored_bytes) == provenance["bytes"] == 4261
    assert provenance["source_revision"] == "fb2e7736a0c18bae45ece475f659e311d4c66aa0"
    fixture = json.loads(vendored_bytes)
    cache = fixture["cache"]
    entry = cache["residentEntry"]
    ready_offer_data = next(
        row for row in fixture["offers"] if row["representation"] == entry["representation"]
    )
    cache_grant_data = next(
        row for row in fixture["grants"] if row["id"] == entry["grantId"]
    )
    scope = fixture["share"]["principalScope"]
    payload = entry["payload"].encode()
    source = tmp_path / "bulk-origin-720.fixture"
    source.write_bytes(payload)
    library, staging = roots(tmp_path)
    cache_path = library / entry["relativePath"]
    cache_path.parent.mkdir(parents=True)
    index = MediaIndex(tmp_path / "shared-library.sqlite")
    index.configure_placement_capacity(
        library,
        capacity_bytes=cache["capacity"]["capacityBytes"],
        minimum_free_bytes=cache["capacity"]["minimumFreeBytes"],
    )

    item_id = "0123456789abcdef0123456789abcdef"
    provider_ids = fixture["work"]["providerIds"]
    identity = project_media_identity("jellyfin", item_id, "movie", provider_ids)
    assert identity is not None
    now = datetime.now(timezone.utc)
    source_offer_id = "origin:bulk-centre:film-1:720"
    source_grant_id = "grant:family:origin-720"
    job = new_placement_job(
        principal_scope=scope, work_id=identity["work_id"],
        source_offer_id=source_offer_id, source_grant_id=source_grant_id,
        source_path=source, source_revision="shared-fixture-r1",
        expected_sha256=entry["sha256"], staging_root=staging,
        destination_root=library, relative_destination=entry["relativePath"],
        max_bytes=cache["capacity"]["capacityBytes"],
        minimum_free_bytes=cache["capacity"]["minimumFreeBytes"], now=now,
    )
    authorize_source_offer(index, job, source, observed_at=now)
    index.create_placement_job(job)
    copied = run_placement_copy(index, job.job_id)
    assert copied.copy_receipt is not None
    assert copied.copy_receipt.sha256 == entry["sha256"]
    assert cache_path.read_bytes() == payload

    destination_digest = hashlib.sha256(str(cache_path.resolve()).encode()).hexdigest()
    readback = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=job.source_revision, observed_at=now,
        reference=f"jellyfin:{item_id}:small-cache-readback",
        location_id=cache["center"], provider_item_id=item_id,
        content_sha256=entry["sha256"], destination_path_sha256=destination_digest,
        video_codec="h264", width=1920, height=ready_offer_data["height"],
    )
    cache_offer = DeliveryOffer(
        offer_id=ready_offer_data["offerId"], work_id=identity["work_id"],
        edition_id=fixture["edition"]["id"],
        rendition_id=ready_offer_data["representation"], provider="jellyfin",
        provider_item_id=item_id, principal_scope=scope,
        source_revision=job.source_revision, readiness=OfferReadiness.ready,
        observed_at=now, width=1920, height=ready_offer_data["height"],
        video_codec="h264", audio_track_ids=tuple(ready_offer_data["audioTrackIds"]),
        subtitle_track_ids=tuple(ready_offer_data["subtitleTrackIds"]),
        verified_readiness_evidence=readback,
    )
    cache_grant = OfferGrant(
        grant_id=cache_grant_data["id"], offer_id=cache_offer.offer_id,
        principal_scope=scope,
        permissions=frozenset(cache_grant_data["permissions"]),
        valid_from=datetime.fromisoformat(cache_grant_data["validFrom"].replace("Z", "+00:00")),
        valid_until=datetime.fromisoformat(cache_grant_data["validUntil"].replace("Z", "+00:00")),
    )
    placed_item = ProviderMediaItem(
        provider="jellyfin", provider_item_id=item_id, principal_scope=scope,
        title=fixture["work"]["title"], media_type="movie", source_revision=job.source_revision,
        provider_ids={"Tmdb": provider_ids["tmdb"]},
        raw_reference={"Id": item_id, "Type": "Movie", "Name": fixture["work"]["title"]},
    )
    verified = index.complete_placement_offer(
        job.job_id, readback, cache_offer, cache_grant, placed_item, at=now,
    )
    assert verified.state == PlacementJobState.verified
    assert index.authorize_delivery_offer(scope, cache_offer.offer_id, at=now) is not None
    usage = index.placement_capacity_usage(library)
    assert usage["committed_bytes"] == entry["sizeBytes"]
    assert usage["reserved_bytes"] == entry["sizeBytes"]
    assert usage["available_bytes"] == (
        cache["capacity"]["capacityBytes"]
        - cache["capacity"]["minimumFreeBytes"]
        - entry["sizeBytes"]
    )

    started = time.perf_counter_ns()
    fd, *_ = open_verified_media_file(
        cache_path, expected_sha256=entry["sha256"],
        expected_path_sha256=destination_digest,
    )
    first_bytes = os.pread(fd, 8, 0)
    observed_first_byte_ms = (time.perf_counter_ns() - started) / 1_000_000
    assert first_bytes == payload[:8]
    assert 0 <= observed_first_byte_ms < 2_000
    with pytest.raises(PlacementError, match="active reader"):
        evict_verified_placement_copy(index, job.job_id, at=now)
    os.close(fd)

    handoff = fixture["handoffObservation"]
    assert handoff["result"] == "committed"
    assert handoff["fromRepresentation"] == entry["representation"]
    assert handoff["toRepresentation"] == fixture["playbackPreference"]["upgradeWhenReady"]
    trace = cache["evictionTrace"]
    handoff_at = datetime.fromisoformat(trace[1]["at"].replace("Z", "+00:00"))
    eviction_at = datetime.fromisoformat(trace[2]["at"].replace("Z", "+00:00"))
    eviction_delay = eviction_at - handoff_at
    evicted_at = now + timedelta(minutes=6) + eviction_delay
    evicted = evict_verified_placement_copy(index, job.job_id, at=evicted_at)
    assert evicted.state == PlacementJobState.evicted
    assert not cache_path.exists()
    assert index.authorize_delivery_offer(scope, cache_offer.offer_id, at=evicted_at) is None
    usage = index.placement_capacity_usage(library)
    assert usage["committed_bytes"] == 0
    assert usage["reserved_bytes"] == 0


def test_pinned_sdk_shared_library_fixture_retains_baseline_playback_contract():
    fixture_path = (
        Path(__file__).resolve().parents[3]
        / "sdk" / "conformance" / "golden" / "shared-media-library.json"
    )
    fixture = json.loads(fixture_path.read_text())
    assert [row["id"] for row in fixture["libraries"]] == ["home/media", "home/family"]
    assert fixture["share"]["library"] == "home/family"
    assert fixture["share"]["localAlias"] == "shared films"
    assert fixture["work"] == {"id": "film:1", "title": "River Journey"}
    assert fixture["edition"] == {
        "id": "cut:1", "work": "film:1", "source": "home/catalog-curator",
    }
    preference = fixture["playbackPreference"]
    assert preference["startWith"] == "encode:720"
    assert preference["upgradeWhenReady"] == "encode:2160"
    states = {row["representation"]: row["state"] for row in fixture["offers"]}
    assert states == {"encode:720": "ready", "encode:2160": "activatable"}


def test_placement_offer_publication_rejects_wrong_scope_without_partial_state(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"media bytes")
    job = make_job(source, library, staging, work_id="movie:tmdb:123")
    index = MediaIndex(tmp_path / "catalog.db")
    persist_job(index, job, source)
    run_placement_copy(index, job.job_id)
    now = datetime.now(timezone.utc)
    evidence = OfferEvidence(
        OfferEvidenceKind.destination_readback, job.source_revision, now,
        "jellyfin:0123456789abcdef0123456789abcdef:source-1",
        provider_item_id="0123456789abcdef0123456789abcdef",
        content_sha256=job.expected_sha256,
        destination_path_sha256=hashlib.sha256(
            str((library / "movies/film.mkv").resolve()).encode()
        ).hexdigest(),
        video_codec="h264", width=1280, height=720,
    )
    offer = DeliveryOffer(
        offer_id="small-copy-1", work_id=job.work_id, edition_id="edition-1",
        rendition_id="rendition-720p", provider="jellyfin",
        provider_item_id="0123456789abcdef0123456789abcdef",
        principal_scope=job.principal_scope, source_revision=job.source_revision,
        readiness=OfferReadiness.ready, observed_at=now, width=1280, height=720,
        video_codec="h264", verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant-small-copy-1", offer_id=offer.offer_id,
        principal_scope="another-viewer", permissions=frozenset({"playback.read"}),
    )

    with pytest.raises(CatalogError, match="do not agree"):
        index.complete_placement_offer(
            job.job_id, evidence, offer, grant, placed_catalog_item(offer), at=now,
        )

    assert index.get_placement_job(job.job_id).state == PlacementJobState.copied
    selection = index.select_delivery_offer(
        OfferRequest(work_id=job.work_id, principal_scope=job.principal_scope), at=now,
    )
    assert selection is not None and selection.offer.offer_id == job.source_offer_id


def test_media_index_migrates_placement_state_constraint_for_readback_verification(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"media bytes")
    job = make_job(source, library, staging)
    path = tmp_path / "catalog.db"
    index = MediaIndex(path)
    index.configure_placement_capacity(library, capacity_bytes=10_000)
    persist_job(index, job, source)
    with sqlite3.connect(path) as db:
        db.execute("DROP INDEX media_placement_scope_state_idx")
        db.execute("ALTER TABLE media_placement_jobs RENAME TO current_placement_jobs")
        db.execute("""
            CREATE TABLE media_placement_jobs (
                job_id TEXT PRIMARY KEY,
                idempotency_key TEXT NOT NULL UNIQUE,
                principal_scope TEXT NOT NULL,
                work_id TEXT NOT NULL,
                state TEXT NOT NULL CHECK(state IN ('planned','copying','copied','failed')),
                updated_at TEXT NOT NULL,
                payload TEXT NOT NULL
            )
        """)
        db.execute("""
            INSERT INTO media_placement_jobs
            SELECT job_id,idempotency_key,principal_scope,work_id,state,updated_at,payload
            FROM current_placement_jobs
        """)
        payload = json.loads(db.execute(
            "SELECT payload FROM media_placement_jobs WHERE job_id=?", (job.job_id,),
        ).fetchone()[0])
        payload.pop("expected_size_bytes")
        db.execute(
            "UPDATE media_placement_jobs SET payload=? WHERE job_id=?",
            (json.dumps(payload), job.job_id),
        )
        db.execute("DROP TABLE current_placement_jobs")
        db.execute("""
            CREATE INDEX media_placement_scope_state_idx
            ON media_placement_jobs(principal_scope,state,updated_at)
        """)

    migrated = MediaIndex(path)
    assert migrated.get_placement_job(job.job_id).state == PlacementJobState.planned
    assert migrated.get_placement_job(job.job_id).expected_size_bytes == source.stat().st_size
    assert migrated.placement_capacity_usage(library)["reserved_bytes"] == source.stat().st_size
    assert migrated.create_placement_job(job).job_id == job.job_id
    assert migrated.mark_placement_copying(job.job_id).state == PlacementJobState.copying
    assert migrated.get_placement_job(job.job_id).state == PlacementJobState.copying


def test_placement_capacity_reservation_is_atomic_and_commits_actual_copy(tmp_path):
    from concurrent.futures import ThreadPoolExecutor

    library, staging = roots(tmp_path)
    (library / "movies" / "existing.mkv").write_bytes(b"u" * 20)
    index = MediaIndex(tmp_path / "catalog.db")
    index.configure_placement_capacity(library, capacity_bytes=100, minimum_free_bytes=10)
    index.reconcile_placement_capacity(library)
    jobs = []
    for number in range(2):
        source = tmp_path / f"source-{number}.mkv"
        source.write_bytes(bytes([65 + number]) * 60)
        jobs.append(new_placement_job(
            principal_scope="viewer-1", work_id=f"work-{number}",
            source_offer_id=f"offer-{number}", source_grant_id=f"grant-{number}",
            source_path=source,
            source_revision=f"revision-{number}",
            expected_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
            staging_root=staging, destination_root=library,
            relative_destination=f"movies/film-{number}.mkv", max_bytes=100,
        ))
    for job, source in zip(jobs, (tmp_path / "source-0.mkv", tmp_path / "source-1.mkv")):
        authorize_source_offer(index, job, source, observed_at=job.created_at)

    def try_create(job):
        try:
            return index.create_placement_job(job)
        except CatalogError:
            return None

    with ThreadPoolExecutor(max_workers=2) as pool:
        created = list(pool.map(try_create, jobs))
    assert sum(job is not None for job in created) == 1
    accepted = next(job for job in created if job is not None)
    duplicate = index.create_placement_job(accepted)
    assert duplicate.job_id == accepted.job_id
    assert index.placement_capacity_usage(library) == {
        "capacity_bytes": 100, "minimum_free_bytes": 10, "usable_bytes": 90,
        "reserved_bytes": 80, "committed_bytes": 0, "available_bytes": 10,
        "observed_unmanaged_bytes": 20, "observed_file_count": 1,
    }

    copied = run_placement_copy(index, accepted.job_id)
    assert copied.state == PlacementJobState.copied
    assert index.placement_capacity_usage(library) == {
        "capacity_bytes": 100, "minimum_free_bytes": 10, "usable_bytes": 90,
        "reserved_bytes": 80, "committed_bytes": 60, "available_bytes": 10,
        "observed_unmanaged_bytes": 20, "observed_file_count": 1,
    }
    with pytest.raises(CatalogError, match="below existing reservations"):
        index.configure_placement_capacity(library, capacity_bytes=50)


def test_placement_batch_reserves_all_capacity_or_persists_nothing(tmp_path):
    library, staging = roots(tmp_path)
    index = MediaIndex(tmp_path / "batch-catalog.db")
    index.configure_placement_capacity(library, capacity_bytes=100)
    jobs = []
    for number in range(2):
        source = tmp_path / f"batch-source-{number}.mkv"
        source.write_bytes(bytes([75 + number]) * 60)
        job = new_placement_job(
            principal_scope="viewer-1", work_id=f"batch-work-{number}",
            source_offer_id=f"batch-offer-{number}", source_grant_id=f"batch-grant-{number}",
            source_path=source, source_revision=f"batch-revision-{number}",
            expected_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
            staging_root=staging, destination_root=library,
            relative_destination=f"movies/batch-film-{number}.mkv", max_bytes=100,
        )
        authorize_source_offer(index, job, source, observed_at=job.created_at)
        jobs.append(job)
    policy = PlacementPolicy(
        policy_id="batch-policy", principal_scope="viewer-1",
        destination_root=library, staging_root=staging,
        selected_series_provider_item_id="series-1", pinned_movie_work_ids=frozenset(),
    )
    assert index.put_placement_policy(policy) == 1

    with pytest.raises(CatalogError, match="exceeds the configured destination capacity"):
        index.create_placement_jobs(
            jobs, required_policy_revision=("viewer-1", "batch-policy", 1),
        )
    assert all(index.get_placement_job(job.job_id) is None for job in jobs)
    assert index.placement_capacity_usage(library)["reserved_bytes"] == 0

    assert index.put_placement_policy(policy, expected_revision=1) == 2
    with pytest.raises(CatalogError, match="policy changed"):
        index.create_placement_jobs(
            jobs, required_policy_revision=("viewer-1", "batch-policy", 1),
        )
    index.configure_placement_capacity(library, capacity_bytes=150)
    created = index.create_placement_jobs(
        jobs, required_policy_revision=("viewer-1", "batch-policy", 2),
    )
    assert [job.job_id for job in created] == [job.job_id for job in jobs]
    assert index.placement_capacity_usage(library)["reserved_bytes"] == 120
    assert {job.job_id for job in index.list_placement_jobs("viewer-1")} == {
        job.job_id for job in created
    }
    assert index.list_placement_jobs("viewer-2") == ()


def test_capacity_reconciliation_counts_preexisting_files_before_admitting_jobs(tmp_path):
    library, staging = roots(tmp_path)
    existing = library / "movies" / "preexisting.mkv"
    existing.write_bytes(b"u" * 31)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"s" * 60)
    index = MediaIndex(tmp_path / "catalog.db")
    index.configure_placement_capacity(library, capacity_bytes=100, minimum_free_bytes=10)
    observed = index.reconcile_placement_capacity(library)
    assert observed["observed_unmanaged_bytes"] == 31
    assert observed["observed_file_count"] == 1
    assert observed["available_bytes"] == 59

    job = make_job(source, library, staging)
    authorize_source_offer(index, job, source, observed_at=job.created_at)
    with pytest.raises(CatalogError, match="exceeds the configured destination capacity"):
        index.create_placement_job(job)

    existing.unlink()
    observed = index.reconcile_placement_capacity(library)
    assert observed["observed_unmanaged_bytes"] == 0
    assert observed["observed_file_count"] == 0
    assert index.create_placement_job(job).job_id == job.job_id


def test_capacity_reconciliation_does_not_double_count_verified_managed_outputs(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"managed source" * 5)
    index = MediaIndex(tmp_path / "catalog.db")
    index.configure_placement_capacity(library, capacity_bytes=10_000)
    job = make_job(source, library, staging)
    authorize_source_offer(index, job, source, observed_at=job.created_at)
    index.create_placement_job(job)
    copied = run_placement_copy(index, job.job_id)
    assert copied.state == PlacementJobState.copied

    observed = index.reconcile_placement_capacity(library)

    assert observed["observed_file_count"] == 1
    assert observed["observed_unmanaged_bytes"] == 0
    assert observed["committed_bytes"] == source.stat().st_size
    assert observed["reserved_bytes"] == source.stat().st_size


def test_capacity_reconciliation_rejects_symlinks_and_special_files(tmp_path):
    library, _staging = roots(tmp_path)
    external = tmp_path / "external.mkv"
    external.write_bytes(b"outside")
    (library / "movies" / "outside.mkv").symlink_to(external)
    index = MediaIndex(tmp_path / "catalog.db")
    index.configure_placement_capacity(library, capacity_bytes=100)

    with pytest.raises(CatalogError, match="symbolic links"):
        index.reconcile_placement_capacity(library)
    assert index.placement_capacity_usage(library)["observed_unmanaged_bytes"] == 0


def test_cancelling_never_started_placement_releases_capacity_and_is_terminal(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"planned media bytes")
    index = MediaIndex(tmp_path / "catalog.db")
    index.configure_placement_capacity(library, capacity_bytes=100)
    job = make_job(source, library, staging)
    authorize_source_offer(index, job, source, observed_at=job.created_at)
    index.create_placement_job(job)
    assert index.placement_capacity_usage(library)["reserved_bytes"] == source.stat().st_size

    cancelled = index.cancel_planned_placement_job(job.job_id, reason="policy changed")
    assert cancelled.state == PlacementJobState.cancelled
    assert cancelled.error == "policy changed"
    assert index.placement_capacity_usage(library)["reserved_bytes"] == 0
    assert index.cancel_planned_placement_job(job.job_id) == cancelled
    with pytest.raises(CatalogError, match="cancelled"):
        index.create_placement_job(job)
    with pytest.raises(CatalogError, match="cancelled"):
        index.mark_placement_copying(job.job_id)


def test_cancelling_authorization_failure_with_zero_copy_attempts_releases_reservation(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"planned media bytes")
    index = MediaIndex(tmp_path / "catalog.db")
    index.configure_placement_capacity(library, capacity_bytes=100)
    job = make_job(source, library, staging)
    grant = authorize_source_offer(index, job, source, observed_at=job.created_at)
    index.create_placement_job(job)
    index.revoke_offer_grant(job.principal_scope, grant.grant_id)
    with pytest.raises(PlacementAuthorizationError):
        index.mark_placement_copying(job.job_id)
    failed = index.mark_placement_failed(job.job_id, "source grant revoked")
    assert failed.state == PlacementJobState.failed and failed.attempts == 0

    cancelled = index.cancel_planned_placement_job(job.job_id)
    assert cancelled.state == PlacementJobState.cancelled
    assert index.placement_capacity_usage(library)["reserved_bytes"] == 0


def test_abandoning_failed_copy_releases_capacity_only_after_artifacts_are_gone(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"retryable media bytes")
    index = MediaIndex(tmp_path / "catalog.db")
    index.configure_placement_capacity(library, capacity_bytes=100)
    job = make_job(source, library, staging)
    authorize_source_offer(index, job, source, observed_at=job.created_at)
    index.create_placement_job(job)
    assert index.mark_placement_copying(job.job_id).attempts == 1
    failed = index.mark_placement_failed(job.job_id, "temporary copy failure")
    assert failed.state == PlacementJobState.failed

    destination = library / job.relative_destination
    stage_key = hashlib.sha256(f"{job.job_id}\0{destination}".encode()).hexdigest()[:32]
    artifact = staging / f".{stage_key}.part"
    artifact.write_bytes(b"partial")
    with pytest.raises(CatalogError, match="staging artifact exists"):
        index.cancel_planned_placement_job(job.job_id, reason="retired by policy")
    assert index.placement_capacity_usage(library)["reserved_bytes"] == source.stat().st_size

    artifact.unlink()
    abandoned = index.cancel_planned_placement_job(job.job_id, reason="retired by policy")
    assert abandoned.state == PlacementJobState.cancelled
    assert index.placement_capacity_usage(library)["reserved_bytes"] == 0
    with pytest.raises(CatalogError, match="cancelled placement jobs cannot return"):
        index.mark_placement_copying(job.job_id)


def test_cancellation_refuses_existing_destination_and_active_job(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"planned media bytes")
    index = MediaIndex(tmp_path / "catalog.db")
    index.configure_placement_capacity(library, capacity_bytes=100)
    job = make_job(source, library, staging)
    authorize_source_offer(index, job, source, observed_at=job.created_at)
    index.create_placement_job(job)
    destination = library / job.relative_destination
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_bytes(b"unexpected destination")
    with pytest.raises(CatalogError, match="destination"):
        index.cancel_planned_placement_job(job.job_id)
    destination.unlink()
    assert index.mark_placement_copying(job.job_id).state == PlacementJobState.copying
    with pytest.raises(CatalogError, match="unstarted or failed"):
        index.cancel_planned_placement_job(job.job_id)


def test_cancellation_and_worker_start_have_one_atomic_winner(tmp_path):
    from threading import Barrier

    library, staging = roots(tmp_path)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"planned media bytes")
    index = MediaIndex(tmp_path / "catalog.db")
    index.configure_placement_capacity(library, capacity_bytes=100)
    job = make_job(source, library, staging)
    authorize_source_offer(index, job, source, observed_at=job.created_at)
    index.create_placement_job(job)
    gate = Barrier(2)

    def cancel():
        gate.wait()
        try:
            return index.cancel_planned_placement_job(job.job_id).state
        except CatalogError:
            return "lost"

    def start():
        gate.wait()
        try:
            return index.mark_placement_copying(job.job_id).state
        except CatalogError:
            return "lost"

    with ThreadPoolExecutor(max_workers=2) as pool:
        results = [pool.submit(cancel), pool.submit(start)]
        outcomes = [future.result() for future in results]

    persisted = index.get_placement_job(job.job_id)
    assert persisted.state in {PlacementJobState.cancelled, PlacementJobState.copying}
    assert outcomes.count("lost") == 1
    if persisted.state == PlacementJobState.cancelled:
        assert index.placement_capacity_usage(library)["reserved_bytes"] == 0
    else:
        assert persisted.attempts == 1
        assert index.placement_capacity_usage(library)["reserved_bytes"] == source.stat().st_size


def test_placement_job_is_bound_to_fresh_authorized_source_offer_and_revocation(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "bulk-source.mkv"
    source.write_bytes(b"bulk media bytes")
    now = datetime.now(timezone.utc)
    index = MediaIndex(tmp_path / "catalog.db")
    job = new_placement_job(
        principal_scope="viewer-1", work_id="work-1", source_offer_id="bulk-offer",
        source_grant_id="bulk-grant", source_path=source,
        source_revision="bulk-revision-1",
        expected_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
        staging_root=staging, destination_root=library,
        relative_destination="movies/film.mkv", max_bytes=1000, now=now,
    )
    grant = authorize_source_offer(index, job, source, observed_at=now)
    assert index.create_placement_job(job).job_id == job.job_id
    assert run_placement_copy(index, job.job_id).state == PlacementJobState.copied

    second_source = tmp_path / "bulk-source-2.mkv"
    second_source.write_bytes(b"another authorized media file")
    second = new_placement_job(
        principal_scope="viewer-1", work_id="work-2", source_offer_id="bulk-offer-2",
        source_grant_id="bulk-grant-2", source_path=second_source,
        source_revision="bulk-revision-2",
        expected_sha256=hashlib.sha256(second_source.read_bytes()).hexdigest(),
        staging_root=staging, destination_root=library,
        relative_destination="movies/film-2.mkv", max_bytes=1000, now=now,
    )
    second_grant = authorize_source_offer(index, second, second_source, observed_at=now)
    assert index.create_placement_job(second).job_id == second.job_id
    index.revoke_offer_grant(
        second_grant.principal_scope, second_grant.grant_id, at=now - timedelta(seconds=1),
    )
    with pytest.raises(PlacementAuthorizationError, match="source is stale, unauthorized"):
        run_placement_copy(index, second.job_id)
    assert index.get_placement_job(second.job_id).state == PlacementJobState.failed
    assert not (library / "movies/film-2.mkv").exists()


def test_placement_planning_rejects_stale_or_wrong_content_source_offer(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "bulk-source.mkv"
    source.write_bytes(b"bulk media bytes")
    now = datetime.now(timezone.utc)
    index = MediaIndex(tmp_path / "catalog.db")
    job = new_placement_job(
        principal_scope="viewer-1", work_id="work-1", source_offer_id="bulk-offer",
        source_grant_id="bulk-grant", source_path=source,
        source_revision="bulk-revision-1",
        expected_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
        staging_root=staging, destination_root=library,
        relative_destination="movies/film.mkv", max_bytes=1000, now=now,
    )
    authorize_source_offer(index, job, source, observed_at=now - timedelta(minutes=10))

    with pytest.raises(PlacementAuthorizationError, match="source is stale"):
        index.create_placement_job(job)
    assert index.get_placement_job(job.job_id) is None


def test_recovery_worker_records_revoked_source_as_failed_and_continues(tmp_path):
    library, staging = roots(tmp_path)
    source = tmp_path / "bulk-source.mkv"
    source.write_bytes(b"bulk media bytes")
    now = datetime.now(timezone.utc)
    index = MediaIndex(tmp_path / "catalog.db")
    job = new_placement_job(
        principal_scope="viewer-1", work_id="work-1", source_offer_id="bulk-offer",
        source_grant_id="bulk-grant", source_path=source,
        source_revision="bulk-revision-1",
        expected_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
        staging_root=staging, destination_root=library,
        relative_destination="movies/film.mkv", max_bytes=1000, now=now,
    )
    grant = authorize_source_offer(index, job, source, observed_at=now)
    index.create_placement_job(job)
    index.mark_placement_copying(job.job_id)
    revoke_at = datetime.now(timezone.utc)
    index.revoke_offer_grant(grant.principal_scope, grant.grant_id, at=revoke_at)
    old = revoke_at - timedelta(hours=1)
    stale_job = replace(index.get_placement_job(job.job_id), updated_at=old)
    with sqlite3.connect(tmp_path / "catalog.db") as db:
        db.execute(
            "UPDATE media_placement_jobs SET updated_at=?,payload=? WHERE job_id=?",
            (old.isoformat(), json.dumps(stale_job.to_dict()), job.job_id),
        )

    result = recover_batch(index, older_than_seconds=60, now=revoke_at + timedelta(seconds=1))

    assert result == {"examined": 1, "copied": 0, "failed": 1, "still_copying": 0}
    assert index.get_placement_job(job.job_id).state == PlacementJobState.failed
