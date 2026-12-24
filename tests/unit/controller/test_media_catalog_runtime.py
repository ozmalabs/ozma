from __future__ import annotations

from dataclasses import replace
from array import array
from datetime import datetime, timedelta, timezone
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import time
from types import SimpleNamespace

import httpx
import pytest

from controller.auth import AuthContext
from controller.jellyfin_auth import jellyfin_authorization_header
from controller.jellyfin_catalog import JellyfinCatalogAdapter, JellyfinCatalogError
from controller.delivery_offers import (
    DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness,
    OfferRequest,
)
from controller.media_index import CatalogError, MediaIndex, ProviderMediaItem
from controller.media_acquisition import AcquisitionRecord, AcquisitionState
from controller.media_optimization import (
    OptimizationJobState, OptimizationPolicy, new_optimization_job,
)
from controller.media_placement import (
    PlacementJobState, PlacementPolicy, WorkingSetTarget, new_placement_job,
    read_indexed_catalog_snapshot, run_placement_copy,
)
from controller.media_catalog_runtime import (
    _verify_viewer, configured_runtime, plan_placement_for_request,
    plan_stored_working_set, plan_working_set_placements,
    plan_enabled_working_sets,
    verify_and_publish_placement_offer,
    refresh_jellyfin_source_offer,
    verify_and_publish_optimization_offer,
    plan_optimization_from_jellyfin_offer,
    plan_stored_optimization_policy,
    plan_enabled_optimizations,
    discover_jellyfin_source_offers,
    evict_out_of_policy_placement_copies,
)
from controller.media_catalog_runtime import catalog_user_is_bound
from controller.media_watch_runtime import configured_runtime as configured_movie_watch_runtime
from controller.voice_pending import PendingMovie
from controller.voice_terminal import pending_for


def test_policy_eviction_requires_opt_in_and_complete_selection(tmp_path, monkeypatch):
    destination = tmp_path / "destination"
    staging = tmp_path / "staging"
    destination.mkdir()
    staging.mkdir()
    policy = PlacementPolicy(
        policy_id="working-set", principal_scope="viewer/alice",
        destination_root=destination, staging_root=staging,
        selected_series_provider_item_id="series-1", pinned_movie_work_ids=frozenset(),
        evict_out_of_policy=True,
    )
    now = datetime.now(timezone.utc)
    source_evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback, source_revision="old-r1",
        observed_at=now, reference="readback:old", provider_item_id="old-episode",
    )
    source_offer = DeliveryOffer(
        offer_id="old-episode-offer", work_id="movie:tmdb:42", edition_id="movie-old",
        rendition_id="1080p", provider="jellyfin", provider_item_id="old-episode",
        principal_scope="viewer/alice", source_revision="old-r1",
        readiness=OfferReadiness.ready, observed_at=now,
        width=1920, height=1080, video_codec="h264",
        verified_readiness_evidence=source_evidence,
    )
    candidate = SimpleNamespace(
        state=PlacementJobState.verified, destination_root=destination,
        source_offer_id=source_offer.offer_id, source_revision=source_offer.source_revision,
        work_id=source_offer.work_id, job_id="job-1",
    )

    class Index:
        def list_delivery_offers(self, _scope):
            return (source_offer,)

        def authorize_delivery_offer(self, _scope, _offer_id, *, at):
            return source_offer, object()

        def list_placement_jobs(self, _scope, *, limit, offset):
            return [candidate] if offset == 0 else []

        def get_delivery_offer(self, _scope, _offer_id):
            return source_offer

    monkeypatch.setattr(
        "controller.media_catalog_runtime.read_indexed_catalog_snapshot",
        lambda *_args, **_kwargs: ({} ,),
    )
    monkeypatch.setattr(
        "controller.media_catalog_runtime.select_working_set_catalog_items",
        lambda *_args, **_kwargs: (),
    )
    monkeypatch.setattr(
        "controller.media_catalog_runtime.select_working_set_targets",
        lambda *_args, **_kwargs: (),
    )
    evicted = []
    monkeypatch.setattr(
        "controller.media_catalog_runtime.evict_verified_placement_copy",
        lambda _index, job_id, *, at: evicted.append((job_id, at)) or candidate,
    )
    result = evict_out_of_policy_placement_copies(
        Index(), principal_scope="viewer/alice", policies=((policy, 1),),
        destination_root=destination, at=now,
    )

    assert result == (candidate,)
    assert evicted == [("job-1", now)]

    assert evict_out_of_policy_placement_copies(
        Index(), principal_scope="viewer/alice",
        policies=((replace(policy, evict_out_of_policy=False), 2),),
        destination_root=destination, at=now,
    ) == ()
    pinned_policy = replace(policy, pinned_movie_work_ids=frozenset({"movie:tmdb:42"}))
    assert evict_out_of_policy_placement_copies(
        Index(), principal_scope="viewer/alice", policies=((pinned_policy, 2),),
        destination_root=destination, at=now,
    ) == ()
    monkeypatch.setattr(
        "controller.media_catalog_runtime.read_indexed_catalog_snapshot",
        lambda *_args, **_kwargs: None,
    )
    assert evict_out_of_policy_placement_copies(
        Index(), principal_scope="viewer/alice", policies=((policy, 2),),
        destination_root=destination, at=now,
    ) == ()
    assert evicted == [("job-1", now)]


def test_runtime_is_disabled_without_any_configuration(tmp_path):
    assert configured_runtime({}) is None


def test_movie_watch_runtime_requires_private_config_and_named_user_mapping(tmp_path):
    assert configured_movie_watch_runtime({}) is None
    with pytest.raises(ValueError, match="config and named user"):
        configured_movie_watch_runtime({"OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID": "alice"})

    config_path = tmp_path / "voice.json"
    config_path.write_text(json.dumps({
        "nemo_origin": "http://127.0.0.1:18030",
        "pending_movies": str(tmp_path / "watches.sqlite"),
        "seerr": {"origin": "http://127.0.0.1:5055", "user_id": 7},
        "jellyfin": {
            "origin": "http://127.0.0.1:8096", "user_id": "jf-7",
            "display_socket": str(tmp_path / "mpv.sock"),
        },
    }))
    config_path.chmod(0o600)
    runtime = configured_movie_watch_runtime({
        "OZMA_VOICE_CONFIG_PATH": str(config_path),
        "OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID": "alice",
    })
    assert runtime is not None
    assert runtime[1] == "alice"
    assert pending_for(runtime[0]) is not None

    config_path.chmod(0o640)
    with pytest.raises(ValueError, match="private regular file"):
        configured_movie_watch_runtime({
            "OZMA_VOICE_CONFIG_PATH": str(config_path),
            "OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID": "alice",
        })


def test_runtime_rejects_partial_or_unscoped_configuration(tmp_path):
    env = {
        "OZMA_MEDIA_INDEX_PATH": str(tmp_path / "index.sqlite"),
        "OZMA_JELLYFIN_URL": "http://127.0.0.1:8096",
        "OZMA_JELLYFIN_API_KEY": "token",
        "OZMA_JELLYFIN_USER_ID": "user-1",
        "OZMA_MEDIA_PRINCIPAL_SCOPE": "viewer:ozma-user-1",
    }
    with pytest.raises(ValueError):
        configured_runtime(env)
    env["OZMA_MEDIA_PRINCIPAL_USER_ID"] = "ozma-user-1"
    index, adapter, scope, principal_user_id = configured_runtime(env)
    assert index.path == tmp_path / "index.sqlite"
    assert adapter.user_id == "user-1"
    assert adapter.page_size == 200
    assert scope == "viewer:ozma-user-1"
    assert principal_user_id == "ozma-user-1"
    env["OZMA_JELLYFIN_PAGE_SIZE"] = "1000"
    assert configured_runtime(env)[1].page_size == 1000
    for invalid_page_size in ("0", "1001", "not-a-number"):
        env["OZMA_JELLYFIN_PAGE_SIZE"] = invalid_page_size
        with pytest.raises(ValueError, match="OZMA_JELLYFIN_PAGE_SIZE"):
            configured_runtime(env)


def test_runtime_configures_explicit_jellyfin_container_path_mapping(tmp_path):
    source_root = tmp_path / "bulk-media"
    source_root.mkdir()
    env = {
        "OZMA_MEDIA_INDEX_PATH": str(tmp_path / "index.sqlite"),
        "OZMA_MEDIA_PRINCIPAL_SCOPE": "viewer:ozma-user-1",
        "OZMA_MEDIA_PRINCIPAL_USER_ID": "ozma-user-1",
        "OZMA_JELLYFIN_URL": "http://127.0.0.1:8096",
        "OZMA_JELLYFIN_API_KEY": "token",
        "OZMA_JELLYFIN_USER_ID": "jellyfin-user-1",
        "OZMA_JELLYFIN_PATH_MAPPINGS": json.dumps({"/media": str(source_root)}),
    }

    runtime = configured_runtime(env)
    assert runtime is not None
    assert runtime[1].path_mappings == ((Path("/media"), source_root.resolve()),)
    env["OZMA_JELLYFIN_PATH_MAPPINGS"] = "[]"
    with pytest.raises(ValueError, match="OZMA_JELLYFIN_PATH_MAPPINGS"):
        configured_runtime(env)


def test_native_only_catalog_runtime_requires_scoped_user_and_roots(tmp_path):
    root = tmp_path / "library"
    root.mkdir()
    env = {
        "OZMA_MEDIA_INDEX_PATH": str(tmp_path / "index.sqlite"),
        "OZMA_MEDIA_PRINCIPAL_SCOPE": "household/alice",
        "OZMA_MEDIA_PRINCIPAL_USER_ID": "alice",
        "OZMA_MEDIA_SOURCE_ROOTS": json.dumps([str(root)]),
    }
    index, adapter, scope, user_id = configured_runtime(env)
    assert index.path == tmp_path / "index.sqlite"
    assert adapter is None
    assert scope == "household/alice"
    assert user_id == "alice"
    env["OZMA_JELLYFIN_API_KEY"] = "partial"
    with pytest.raises(ValueError, match="URL, API key, and viewer ID together"):
        configured_runtime(env)


def test_catalog_runtime_binds_only_named_jwt_principal():
    assert catalog_user_is_bound(
        AuthContext(True, ["read"], "127.0.0.1", "jwt", "user-1"), "user-1",
    )
    assert not catalog_user_is_bound(
        AuthContext(True, ["admin"], "127.0.0.1", "none", ""), "user-1",
    )
    assert not catalog_user_is_bound(
        AuthContext(True, ["admin"], "10.200.0.1", "wireguard", ""), "user-1",
    )
    assert not catalog_user_is_bound(
        AuthContext(True, ["read"], "127.0.0.1", "jwt", "user-2"), "user-1",
    )


@pytest.mark.asyncio
async def test_viewer_token_must_resolve_to_configured_jellyfin_user():
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/Users/Me"
        assert request.headers["Authorization"] == jellyfin_authorization_header("secret")
        return httpx.Response(200, json={"Id": "viewer-1"})

    adapter = JellyfinCatalogAdapter(
        "http://127.0.0.1:8096", "secret", "viewer-1",
        transport=httpx.MockTransport(handler),
    )
    await _verify_viewer(adapter)
    adapter.user_id = "other-viewer"
    with pytest.raises(JellyfinCatalogError):
        await _verify_viewer(adapter)


@pytest.mark.asyncio
async def test_optimization_readback_runtime_publishes_only_after_jellyfin_verification(tmp_path):
    source = tmp_path / "source.mp4"
    source.write_bytes(b"s" * 1000)
    staging = tmp_path / "staging"
    destination_root = tmp_path / "library"
    staging.mkdir()
    destination_root.mkdir()
    job = new_optimization_job(
        principal_scope="viewer:one", work_id="work:one", policy_id="small-cache",
        policy_revision="r1", source_revision="asset:r1", source_path=source,
        source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
        staging_root=staging, destination_root=destination_root,
        relative_destination="optimized/film.mp4", minimum_free_bytes=0,
    )
    index = MediaIndex(tmp_path / "index.sqlite")
    index.configure_placement_capacity(destination_root, capacity_bytes=job.max_output_bytes * 2)
    index.create_optimization_job(job)
    index.mark_optimization_running(job.job_id)
    candidate = b"optimized"
    candidate_hash = hashlib.sha256(candidate).hexdigest()
    (staging / f".{job.job_id}.candidate.mp4").write_bytes(candidate)
    index.record_optimization_assessment(
        job.job_id,
        {
            "disposition": "accepted",
            "size_savings_fraction": 1 - len(candidate) / job.expected_size_bytes,
            "mean_vmaf": 97.0,
        },
        candidate_sha256=candidate_hash,
    )
    destination = destination_root / job.relative_destination
    destination.parent.mkdir()
    destination.write_bytes(candidate)
    assert index.mark_optimization_published(job.job_id).state == OptimizationJobState.published

    class ReadbackAdapter:
        async def verify_placed_item(self, **kwargs):
            assert kwargs["item_id"] == "jellyfin-item"
            assert kwargs["source_revision"] == job.source_revision
            assert kwargs["destination_path"] == destination
            assert kwargs["expected_sha256"] == candidate_hash
            assert kwargs["title"] == "Example"
            assert kwargs["year"] == 2025
            observed_at = datetime.now(timezone.utc)
            return OfferEvidence(
                kind=OfferEvidenceKind.destination_readback,
                source_revision=job.source_revision,
                observed_at=observed_at,
                reference="jellyfin:jellyfin-item:source-1",
                location_id="http://127.0.0.1:8096",
                provider_item_id="jellyfin-item",
                content_sha256=candidate_hash,
                destination_path_sha256=hashlib.sha256(str(destination.resolve()).encode()).hexdigest(),
                video_codec="av1", width=1920, height=1080,
            )

    template = DeliveryOffer(
        offer_id="offer:one", work_id=job.work_id, edition_id="edition:one",
        rendition_id="av1-1080p", provider="jellyfin", provider_item_id="jellyfin-item",
        principal_scope=job.principal_scope, source_revision=job.source_revision,
        readiness=OfferReadiness.unknown, observed_at=datetime.now(timezone.utc),
        width=1920, height=1080, video_codec="av1",
    )
    grant = OfferGrant(
        grant_id="grant:one", offer_id=template.offer_id,
        principal_scope=job.principal_scope, permissions=frozenset({"playback.read"}),
    )
    verified = await verify_and_publish_optimization_offer(
        index, ReadbackAdapter(), job.job_id, template, grant, title="Example", year=2025,
    )
    assert verified.readiness == OfferReadiness.ready
    assert index.select_delivery_offer(
        OfferRequest(work_id=job.work_id, principal_scope=job.principal_scope),
        at=verified.observed_at,
    ).offer == verified


@pytest.mark.asyncio
async def test_placement_planner_resolves_scoped_offer_into_capacity_reserved_job(tmp_path):
    source_root = tmp_path / "bulk"
    source_root.mkdir()
    source = source_root / "film.mp4"
    source.write_bytes(b"source bytes")
    staging = tmp_path / "staging"
    staging.mkdir()
    destination = tmp_path / "small-centre"
    destination.mkdir()
    index = MediaIndex(tmp_path / "index.sqlite")
    index.configure_placement_capacity(destination, capacity_bytes=1024)
    now = datetime.now(timezone.utc)
    source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision="asset:bulk-r1", observed_at=now,
        reference="jellyfin:item-1:source-1", location_id="http://bulk-jellyfin",
        provider_item_id="item-1", content_sha256=source_hash,
        destination_path_sha256=hashlib.sha256(str(source.resolve()).encode()).hexdigest(),
        video_codec="h264", width=1280, height=720,
    )
    offer = DeliveryOffer(
        offer_id="offer:bulk-1", work_id="tmdb:film-1", edition_id="edition:1",
        rendition_id="h264-720p", provider="jellyfin", provider_item_id="item-1",
        principal_scope="viewer:one", source_revision="asset:bulk-r1",
        readiness=OfferReadiness.ready, observed_at=now, width=1280, height=720,
        video_codec="h264", verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant:bulk-1", offer_id=offer.offer_id,
        principal_scope=offer.principal_scope, permissions=frozenset({"playback.read"}),
    )
    assert index.put_delivery_offer(offer)
    index.put_offer_grant(grant)

    class SourceResolver:
        async def resolve_local_item_path(self, **kwargs):
            assert kwargs == {"item_id": "item-1", "allowed_roots": [source_root]}
            return source.resolve()

    request = OfferRequest(
        work_id=offer.work_id, principal_scope=offer.principal_scope,
        minimum_resolution=(1280, 720),
    )
    selection = index.select_delivery_offer(request, at=now)
    assert selection is not None and selection.grant_id == grant.grant_id
    job = await plan_placement_for_request(
        index, SourceResolver(), request,
        allowed_source_roots=[source_root], staging_root=staging,
        destination_root=destination, relative_destination="films/film.mp4",
        max_bytes=100, minimum_free_bytes=0, at=now,
    )
    assert job.state == PlacementJobState.planned
    assert job.source_path == source.resolve()
    assert job.expected_sha256 == source_hash
    assert index.placement_capacity_usage(destination)["reserved_bytes"] == len(source.read_bytes())


@pytest.mark.asyncio
async def test_optimization_planner_binds_exact_fresh_source_offer_and_grant(tmp_path):
    source_root = tmp_path / "bulk"
    source_root.mkdir()
    source = source_root / "film.mp4"
    source.write_bytes(b"source bytes" * 100)
    staging = tmp_path / "staging"
    staging.mkdir()
    destination = tmp_path / "small-centre"
    destination.mkdir()
    index = MediaIndex(tmp_path / "index.sqlite")
    now = datetime.now(timezone.utc)
    source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
    index.sync("jellyfin", "viewer:one", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="item-1", principal_scope="viewer:one",
        title="Film", media_type="movie", release_year=2020, provider_ids={},
        raw_reference={"Id": "item-1"}, source_revision="asset:bulk-r1",
        observed_at=now.isoformat(),
    )], cursor="optimization-source", completed=True, full_scan=True)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision="asset:bulk-r1", observed_at=now,
        reference="jellyfin:item-1:source-1", location_id="http://bulk-jellyfin",
        provider_item_id="item-1", content_sha256=source_hash,
        destination_path_sha256=hashlib.sha256(str(source.resolve()).encode()).hexdigest(),
        video_codec="h264", width=1920, height=1080,
    )
    offer = DeliveryOffer(
        offer_id="offer:optimization-source", work_id="tmdb:film-1",
        edition_id="edition:1", rendition_id="h264-720p", provider="jellyfin",
        provider_item_id="item-1", principal_scope="viewer:one",
        source_revision="asset:bulk-r1", readiness=OfferReadiness.ready,
        observed_at=now, width=1920, height=1080, video_codec="h264",
        verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant:optimization-source", offer_id=offer.offer_id,
        principal_scope=offer.principal_scope,
        permissions=frozenset({"playback.read"}),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)
    capacity_job_size = int(source.stat().st_size * 0.75)
    index.configure_placement_capacity(destination, capacity_bytes=capacity_job_size * 2)

    class SourceResolver:
        async def resolve_local_item_path(self, **kwargs):
            assert kwargs["item_id"] == offer.provider_item_id
            assert tuple(kwargs["allowed_roots"]) == (source_root,)
            return source.resolve()

    job = await plan_optimization_from_jellyfin_offer(
        index, SourceResolver(), principal_scope=offer.principal_scope,
        offer_id=offer.offer_id, source_grant_id=grant.grant_id,
        allowed_source_roots=[source_root], policy_id="small-cache",
        policy_revision="r1", staging_root=staging, destination_root=destination,
        relative_destination="films/film-av1.mp4", minimum_free_bytes=0, at=now,
    )
    assert job.source_offer_id == offer.offer_id
    assert job.source_grant_id == grant.grant_id
    assert job.source_sha256 == source_hash

    policy = OptimizationPolicy(
        policy_id="small-cache", principal_scope=offer.principal_scope,
        staging_root=staging, destination_root=destination,
        allowed_source_roots=(source_root,), capacity_bytes=capacity_job_size * 2,
        minimum_free_bytes=0,
    )
    assert index.put_optimization_policy(policy) == 1
    snapshot = read_indexed_catalog_snapshot(index, offer.principal_scope)
    assert snapshot is not None
    planned = await plan_stored_optimization_policy(
        index, SourceResolver(), policy, 1, catalog_snapshot=snapshot,
        offers=(offer,), at=now,
    )
    assert len(planned) == 1
    assert planned[0].source_offer_id == offer.offer_id
    assert planned[0].source_grant_id == grant.grant_id
    assert planned[0].policy_revision == "1"
    assert await plan_stored_optimization_policy(
        index, SourceResolver(), policy, 1, catalog_snapshot=snapshot,
        offers=(offer,), at=now,
    ) == planned
    assert index.put_optimization_policy(
        replace(policy, enabled=False), expected_revision=1,
    ) == 2
    with pytest.raises(CatalogError, match="changed or is unavailable"):
        index.put_optimization_policy(policy, expected_revision=1)


@pytest.mark.asyncio
async def test_enabled_optimization_dispatch_refreshes_identity_and_is_idempotent(tmp_path):
    source_root = tmp_path / "bulk"
    source_root.mkdir()
    source = source_root / "film.mp4"
    source.write_bytes(b"h264 source fixture" * 100)
    staging = tmp_path / "staging"
    staging.mkdir()
    destination = tmp_path / "optimized"
    destination.mkdir()
    index = MediaIndex(tmp_path / "index.sqlite")
    now = datetime.now(timezone.utc)
    source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
    index.sync("jellyfin", "viewer:one", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="item-1", principal_scope="viewer:one",
        title="Film", media_type="movie", release_year=2020, provider_ids={},
        raw_reference={"Id": "item-1"}, source_revision="asset:r1",
        observed_at=now.isoformat(),
    )], cursor="sync-r1", completed=True, full_scan=True)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback, source_revision="asset:r1",
        observed_at=now, reference="jellyfin:item-1:source-1",
        provider_item_id="item-1", content_sha256=source_hash,
        destination_path_sha256=hashlib.sha256(str(source.resolve()).encode()).hexdigest(),
        video_codec="h264", width=1920, height=1080,
    )
    offer = DeliveryOffer(
        offer_id="offer:policy-source", work_id="work:film", edition_id="edition:1",
        rendition_id="h264-1080p", provider="jellyfin", provider_item_id="item-1",
        principal_scope="viewer:one", source_revision="asset:r1",
        readiness=OfferReadiness.ready, observed_at=now, width=1920, height=1080,
        video_codec="h264", verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant:policy-source", offer_id=offer.offer_id,
        principal_scope=offer.principal_scope,
        permissions=frozenset({"playback.read"}),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)
    policy = OptimizationPolicy(
        policy_id="av1-cache", principal_scope=offer.principal_scope,
        staging_root=staging, destination_root=destination,
        allowed_source_roots=(source_root,), capacity_bytes=10_000_000,
        minimum_free_bytes=0,
    )
    index.put_optimization_policy(policy)

    class RuntimeAdapter:
        origin = "http://jellyfin.local"
        token = "viewer-token"
        user_id = "jellyfin-viewer"
        timeout_seconds = 2
        transport = httpx.MockTransport(lambda request: httpx.Response(
            200, json={"Id": "jellyfin-viewer"},
        ))

        async def sync_incremental(self, catalog_index, principal_scope):
            assert catalog_index is index and principal_scope == offer.principal_scope
            return SimpleNamespace(completed=True)

        async def resolve_local_item_path(self, **kwargs):
            assert kwargs["item_id"] == offer.provider_item_id
            assert tuple(kwargs["allowed_roots"]) == (source_root,)
            return source.resolve()

    adapter = RuntimeAdapter()
    jobs = await plan_enabled_optimizations(
        index, adapter, principal_scope=offer.principal_scope, at=now,
    )
    assert len(jobs) == 1
    assert jobs[0].source_offer_id == offer.offer_id
    assert jobs[0].source_grant_id == grant.grant_id
    assert index.placement_capacity_usage(destination)["reserved_bytes"] == jobs[0].max_output_bytes
    assert await plan_enabled_optimizations(
        index, adapter, principal_scope=offer.principal_scope, at=now,
    ) == jobs


@pytest.mark.asyncio
async def test_jellyfin_offer_discovery_walks_catalog_pages_and_replaces_old_grants(tmp_path):
    source_root = tmp_path / "library"
    source_root.mkdir()
    item_ids = (
        "00000000000000000000000000000001",
        "00000000000000000000000000000002",
    )
    sources = {}
    items = []
    for number, item_id in enumerate(item_ids, start=1):
        path = source_root / f"film-{number}.mp4"
        path.write_bytes(f"media-{number}".encode())
        sources[item_id] = path
        items.append(ProviderMediaItem(
            provider="jellyfin", provider_item_id=item_id, principal_scope="viewer:one",
            title=f"Film {number}", media_type="movie", release_year=2020 + number,
            provider_ids={"Tmdb": str(100 + number)},
            raw_reference={"Id": item_id}, source_revision=f"revision-{number}",
            observed_at=datetime.now(timezone.utc).isoformat(),
        ))
    index = MediaIndex(tmp_path / "index.sqlite")
    index.sync("jellyfin", "viewer:one", items, cursor="catalog-r1", completed=True, full_scan=True)
    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "viewer-token", "jellyfin-user",
        transport=httpx.MockTransport(lambda request: httpx.Response(
            200, json={"Id": "jellyfin-user"},
        )),
    )

    async def resolve_local_item_path(*, item_id, allowed_roots):
        assert tuple(allowed_roots) == (source_root,)
        return sources[item_id]

    async def inspect_viewer_playback_sources(item_id):
        path = sources[item_id]
        number = item_ids.index(item_id) + 1
        return {
            "item": {
                "Id": item_id, "Path": str(path), "Type": "Movie",
                "Name": f"Film {number}", "ProductionYear": 2020 + number,
                "ProviderIds": {"Tmdb": str(100 + number)},
            },
            "sources": [{
                "id": f"media-source-{number}", "path": str(path),
                "video": {"Codec": "h264", "Width": 1920, "Height": 1080},
                "streams": [
                    {"Type": "Audio", "Index": 1},
                    {"Type": "Subtitle", "Index": 2},
                ],
            }],
        }

    async def verify_placed_item(**kwargs):
        path = Path(kwargs["destination_path"])
        digest, _size = adapter.hash_stable_local_file(path)
        assert digest == kwargs["expected_sha256"]
        assert kwargs["media_source_id"].startswith("media-source-")
        observed = datetime.now(timezone.utc)
        return OfferEvidence(
            kind=OfferEvidenceKind.destination_readback,
            source_revision=kwargs["source_revision"], observed_at=observed,
            reference=f"jellyfin:{kwargs['item_id']}:{kwargs['media_source_id']}",
            provider_item_id=kwargs["item_id"], content_sha256=digest,
            destination_path_sha256=hashlib.sha256(str(path.resolve()).encode()).hexdigest(),
            video_codec=kwargs["video_codec"], width=kwargs["width"], height=kwargs["height"],
        )

    adapter.resolve_local_item_path = resolve_local_item_path
    adapter.inspect_viewer_playback_sources = inspect_viewer_playback_sources
    adapter.verify_placed_item = verify_placed_item

    first_page = await discover_jellyfin_source_offers(
        index, adapter, principal_scope="viewer:one", allowed_source_roots=(source_root,),
        limit=1,
    )
    assert len(first_page) == 1
    assert first_page[0].provider_item_id == item_ids[0]
    first_authorization = index.authorize_delivery_offer("viewer:one", first_page[0].offer_id)
    assert first_authorization is not None
    old_grant_id = first_authorization[1].grant_id
    position = index.get_offer_discovery_position("viewer:one")
    assert position is not None and position[1] == item_ids[0]

    second_page = await discover_jellyfin_source_offers(
        index, adapter, principal_scope="viewer:one", allowed_source_roots=(source_root,),
        limit=1,
    )
    assert len(second_page) == 1
    assert second_page[0].provider_item_id == item_ids[1]
    assert index.get_offer_discovery_position("viewer:one")[1] is None

    refreshed = await discover_jellyfin_source_offers(
        index, adapter, principal_scope="viewer:one", allowed_source_roots=(source_root,),
        limit=1,
    )
    assert refreshed[0].offer_id == first_page[0].offer_id
    old_grant = index.get_offer_grant("viewer:one", old_grant_id, first_page[0].offer_id)
    assert old_grant is not None and old_grant.revoked_at is not None
    current_authorization = index.authorize_delivery_offer("viewer:one", refreshed[0].offer_id)
    assert current_authorization is not None
    current_grant_id = current_authorization[1].grant_id

    catalog_revision = index.sync_state("jellyfin", "viewer:one")["snapshot_revision"]
    index.set_offer_discovery_position(
        "viewer:one", catalog_revision=catalog_revision,
        after_provider_item_id=None,
    )

    async def unavailable_sources(_item_id):
        raise JellyfinCatalogError("PlaybackInfo unavailable")

    adapter.inspect_viewer_playback_sources = unavailable_sources
    assert await discover_jellyfin_source_offers(
        index, adapter, principal_scope="viewer:one", allowed_source_roots=(source_root,),
        limit=1,
    ) == ()
    revoked_grant = index.get_offer_grant(
        "viewer:one", current_grant_id, refreshed[0].offer_id,
    )
    assert revoked_grant is not None and revoked_grant.revoked_at is not None
    assert index.authorize_delivery_offer("viewer:one", refreshed[0].offer_id) is None


@pytest.mark.asyncio
async def test_working_set_planner_builds_edition_specific_jobs_as_one_reserved_batch(tmp_path):
    source_root = tmp_path / "bulk"
    source_root.mkdir()
    staging = tmp_path / "staging"
    staging.mkdir()
    destination = tmp_path / "small-centre"
    destination.mkdir()
    index = MediaIndex(tmp_path / "index.sqlite")
    index.configure_placement_capacity(destination, capacity_bytes=1024)
    now = datetime.now(timezone.utc)
    targets = []
    grants = {}
    sources = {}
    for number in range(2):
        item_id = f"episode-{number}"
        source = source_root / f"episode-{number}.mp4"
        source.write_bytes(f"episode bytes {number}".encode())
        sources[item_id] = source.resolve()
        offer_id = f"bulk-offer-{number}"
        source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
        evidence = OfferEvidence(
            kind=OfferEvidenceKind.destination_readback,
            source_revision=f"bulk-r{number}", observed_at=now,
            reference=f"jellyfin:{item_id}:source-1", provider_item_id=item_id,
            content_sha256=source_hash,
            destination_path_sha256=hashlib.sha256(str(source.resolve()).encode()).hexdigest(),
            video_codec="h264", width=1920, height=1080,
        )
        offer = DeliveryOffer(
            offer_id=offer_id, work_id="episode:tvdb:work", edition_id=f"edition:{number}",
            rendition_id=f"h264-1080p:{number}", provider="jellyfin",
            provider_item_id=item_id, principal_scope="viewer:one",
            source_revision=f"bulk-r{number}", readiness=OfferReadiness.ready,
            observed_at=now, width=1920, height=1080, video_codec="h264",
            verified_readiness_evidence=evidence,
        )
        grant = OfferGrant(
            grant_id=f"grant-{number}", offer_id=offer_id,
            principal_scope="viewer:one", permissions=frozenset({"playback.read"}),
            valid_from=now - timedelta(minutes=1),
        )
        index.put_delivery_offer(offer)
        index.put_offer_grant(grant)
        grants[offer_id] = grant.grant_id
        targets.append(WorkingSetTarget("latest_episode", {"provider_item_id": item_id}, offer))

    catalog_items = [ProviderMediaItem(
        provider="jellyfin", provider_item_id="series-1", principal_scope="viewer:one",
        title="Example Series", media_type="series", source_revision="series-r1",
        raw_reference={"Id": "series-1"},
    )]
    catalog_items.extend(ProviderMediaItem(
        provider="jellyfin", provider_item_id=f"episode-{number}",
        principal_scope="viewer:one", title=f"Episode {number}", media_type="episode",
        source_revision=f"bulk-r{number}",
        raw_reference={
            "Id": f"episode-{number}", "SeriesId": "series-1",
            "ParentIndexNumber": 1, "IndexNumber": number + 1,
        },
    ) for number in range(2))
    index.sync(
        "jellyfin", "viewer:one", catalog_items,
        cursor="complete-set", completed=True, full_scan=True,
    )
    policy = PlacementPolicy(
        policy_id="series-and-pins", principal_scope="viewer:one",
        destination_root=destination, staging_root=staging,
        selected_series_provider_item_id="series-1", pinned_movie_work_ids=frozenset(),
    )
    index.put_placement_policy(policy)

    class SourceResolver:
        async def resolve_local_item_path(self, *, item_id, allowed_roots):
            assert allowed_roots == [source_root]
            return sources[item_id]

    class ForbiddenResolver:
        async def resolve_local_item_path(self, **kwargs):
            raise AssertionError("unbudgeted placement must fail before provider path resolution")

    with pytest.raises(CatalogError, match="requires configured destination capacity"):
        await plan_working_set_placements(
            MediaIndex(tmp_path / "unbudgeted.sqlite"), ForbiddenResolver(), targets,
            source_grant_ids=grants, allowed_source_roots=[source_root],
            staging_root=staging, destination_root=destination, max_bytes=100, at=now,
        )

    jobs = await plan_stored_working_set(
        index, SourceResolver(), principal_scope="viewer:one", policy_id=policy.policy_id,
        allowed_source_roots=[source_root], at=now, page_size=1,
    )

    assert len(jobs) == 2
    assert len({job.relative_destination for job in jobs}) == 2
    assert all(job.relative_destination.endswith(".mp4") for job in jobs)
    assert index.placement_capacity_usage(destination)["reserved_bytes"] == sum(
        source.stat().st_size for source in sources.values()
    )
    assert index.put_placement_policy(replace(policy, enabled=False), expected_revision=1) == 2

    class DisabledResolver:
        async def resolve_local_item_path(self, **kwargs):
            raise AssertionError("disabled policy must not resolve or plan source paths")

    assert await plan_stored_working_set(
        index, DisabledResolver(), principal_scope="viewer:one", policy_id=policy.policy_id,
        allowed_source_roots=[source_root], at=now,
    ) == ()


@pytest.mark.asyncio
async def test_enabled_policy_dispatch_plans_only_fresh_authorized_targets(tmp_path, monkeypatch):
    import controller.media_catalog_runtime as runtime_module

    scope = "viewer:one"
    source_root = tmp_path / "bulk"
    source_root.mkdir()
    source = source_root / "film.mp4"
    source.write_bytes(b"policy dispatch media")
    staging = tmp_path / "staging"
    staging.mkdir()
    destination = tmp_path / "small"
    destination.mkdir()
    index = MediaIndex(tmp_path / "index.sqlite")
    now = datetime.now(timezone.utc)
    source_id = "0123456789abcdef0123456789abcdef"
    source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback, source_revision="source-r1",
        observed_at=now, reference=f"jellyfin:{source_id}:bulk", provider_item_id=source_id,
        content_sha256=source_hash,
        destination_path_sha256=hashlib.sha256(str(source.resolve()).encode()).hexdigest(),
        video_codec="h264", width=1280, height=720,
    )
    offer = DeliveryOffer(
        offer_id="bulk-offer", work_id="movie:tmdb:42", edition_id="edition-42",
        rendition_id="h264-720p", provider="jellyfin", provider_item_id=source_id,
        principal_scope=scope, source_revision="source-r1", readiness=OfferReadiness.ready,
        observed_at=now, width=1280, height=720, video_codec="h264",
        verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="bulk-grant", offer_id=offer.offer_id, principal_scope=scope,
        permissions=frozenset({"playback.read"}), valid_from=now - timedelta(minutes=1),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)
    index.sync("jellyfin", scope, [
        ProviderMediaItem(
            provider="jellyfin", provider_item_id="series-1", principal_scope=scope,
            title="Series", media_type="series", source_revision="series-r1",
            raw_reference={"Id": "series-1"},
        ),
        ProviderMediaItem(
            provider="jellyfin", provider_item_id=source_id, principal_scope=scope,
            title="Film", media_type="movie", release_year=2020,
            provider_ids={"Tmdb": "42"}, source_revision="source-r1",
            raw_reference={"Id": source_id, "Type": "Movie", "Name": "Film", "ProductionYear": 2020},
        ),
    ], cursor=now.isoformat(), completed=True, full_scan=True, checked_at=now)
    policy = PlacementPolicy(
        policy_id="policy", principal_scope=scope, destination_root=destination,
        staging_root=staging, selected_series_provider_item_id="series-1",
        pinned_movie_work_ids=frozenset({"movie:tmdb:42"}),
    )
    index.put_placement_policy(policy)
    async def verify_viewer(_adapter):
        return None

    monkeypatch.setattr(runtime_module, "_verify_viewer", verify_viewer)
    monkeypatch.setattr(
        runtime_module, "configured_placement_storage",
        lambda _env=None: (destination, staging, (source_root,), 10_000, 0),
    )

    class Adapter:
        async def sync_incremental(self, _index, _scope):
            return SimpleNamespace(completed=True)

        async def resolve_local_item_path(self, *, item_id, allowed_roots):
            assert item_id == source_id and allowed_roots == (source_root,)
            return source

    jobs = await plan_enabled_working_sets(
        index, Adapter(), principal_scope=scope, at=now,
    )
    assert len(jobs) == 1 and jobs[0].source_offer_id == offer.offer_id

    index.revoke_offer_grant(scope, grant.grant_id, at=now + timedelta(seconds=1))
    assert await plan_enabled_working_sets(
        index, Adapter(), principal_scope=scope, at=now + timedelta(seconds=2),
    ) == ()


@pytest.mark.asyncio
async def test_placement_readback_publishes_offer_only_for_indexed_exact_bytes(tmp_path):
    source_root = tmp_path / "bulk"
    source_root.mkdir()
    source = source_root / "source.mp4"
    source.write_bytes(b"verified media bytes")
    staging = tmp_path / "staging"
    staging.mkdir()
    destination = tmp_path / "small-centre"
    destination.mkdir()
    index = MediaIndex(tmp_path / "index.sqlite")
    index.configure_placement_capacity(destination, capacity_bytes=1024)
    now = datetime.now(timezone.utc)
    source_id = "0123456789abcdef0123456789abcdef"
    destination_id = "abcdef0123456789abcdef0123456789"
    source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
    source_evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback, source_revision="source-r1",
        observed_at=now, reference=f"jellyfin:{source_id}:source-1",
        provider_item_id=source_id, content_sha256=source_hash,
        destination_path_sha256=hashlib.sha256(str(source.resolve()).encode()).hexdigest(),
        video_codec="h264", width=1280, height=720,
    )
    source_offer = DeliveryOffer(
        offer_id="bulk-source-offer", work_id="movie:tmdb:42", edition_id="edition:42",
        rendition_id="h264-720p", provider="jellyfin", provider_item_id=source_id,
        principal_scope="viewer:one", source_revision="source-r1",
        readiness=OfferReadiness.ready, observed_at=now, width=1280, height=720,
        video_codec="h264", verified_readiness_evidence=source_evidence,
    )
    source_grant = OfferGrant(
        grant_id="bulk-source-grant", offer_id=source_offer.offer_id,
        principal_scope="viewer:one", permissions=frozenset({"playback.read"}),
        valid_from=now - timedelta(minutes=1),
    )
    index.put_delivery_offer(source_offer)
    index.put_offer_grant(source_grant)
    index.sync("jellyfin", "viewer:one", [ProviderMediaItem(
        provider="jellyfin", provider_item_id=source_id, principal_scope="viewer:one",
        title="Film", media_type="movie", release_year=2020,
        provider_ids={"Tmdb": "42"}, source_revision="source-r1",
        raw_reference={"Id": source_id, "Type": "Movie", "Name": "Film", "ProductionYear": 2020},
    )], cursor="full", completed=True, full_scan=True)
    job = new_placement_job(
        principal_scope="viewer:one", work_id=source_offer.work_id,
        source_offer_id=source_offer.offer_id, source_grant_id=source_grant.grant_id,
        source_path=source, source_revision="source-r1", expected_sha256=source_hash,
        staging_root=staging, destination_root=destination,
        relative_destination="film.mp4", max_bytes=1024,
        now=now,
    )
    index.create_placement_job(job)
    copied = run_placement_copy(index, job.job_id)
    assert copied.state == PlacementJobState.copied
    placed_path = destination / "film.mp4"
    observed_provider_ids = {"Tmdb": "wrong-edition"}
    requests = []

    def handler(request):
        requests.append(request)
        if request.url.path == "/Users/Me":
            return httpx.Response(200, json={"Id": "viewer-1"})
        if request.url.path == "/Items":
            return httpx.Response(200, json={"Items": [{
                "Id": destination_id, "Type": "Movie", "Name": "Film",
                "Path": str(placed_path), "ProductionYear": 2020,
                "ProviderIds": observed_provider_ids,
            }], "TotalRecordCount": 1})
        if request.url.path == f"/Items/{destination_id}":
            return httpx.Response(200, json={
                "Id": destination_id, "Type": "Movie", "Name": "Film",
                "Path": str(placed_path), "ProductionYear": 2020,
                "ProviderIds": observed_provider_ids,
            })
        if request.url.path == f"/Items/{destination_id}/PlaybackInfo":
            return httpx.Response(200, json={"MediaSources": [{
                "Id": "dest-source-1", "Path": str(placed_path),
                "MediaStreams": [{"Type": "Video", "Codec": "h264", "Width": 1280, "Height": 720}],
            }]})
        if request.url.path == f"/Videos/{destination_id}/stream":
            assert request.headers["Range"] == "bytes=0-0"
            return httpx.Response(206, content=source.read_bytes()[:1], headers={
                "Content-Range": f"bytes 0-0/{source.stat().st_size}", "Content-Length": "1",
            })
        raise AssertionError(f"Unexpected Jellyfin request: {request.url.path}")

    adapter = JellyfinCatalogAdapter(
        "http://localhost:8096", "secret", "viewer-1",
        transport=httpx.MockTransport(handler),
    )
    with pytest.raises(JellyfinCatalogError, match="edition identifiers"):
        await verify_and_publish_placement_offer(index, adapter, job.job_id, at=now)
    assert index.get_placement_job(job.job_id).state == PlacementJobState.copied
    assert index.get_delivery_offer("viewer:one", f"placement:{job.job_id}") is None

    observed_provider_ids["Tmdb"] = "42"
    destination_offer = await verify_and_publish_placement_offer(
        index, adapter, job.job_id, at=now,
    )

    assert destination_offer.provider_item_id == destination_id
    assert destination_offer.offer_id == f"placement:{job.job_id}"
    assert destination_offer.verified_readiness_evidence.content_sha256 == source_hash
    assert index.get_placement_job(job.job_id).state == PlacementJobState.verified
    assert index.get_delivery_offer("viewer:one", destination_offer.offer_id) == destination_offer
    request_count = len(requests)
    assert await verify_and_publish_placement_offer(index, adapter, job.job_id, at=now) == destination_offer
    assert len(requests) == request_count
    assert index.select_delivery_offer(
        OfferRequest(work_id=destination_offer.work_id, principal_scope="viewer:one"), at=now,
    ) is not None
    assert index.authorize_delivery_offer("viewer:one", destination_offer.offer_id, at=now) is not None

    revoked_at = now + timedelta(minutes=1)
    assert index.revoke_offer_grant("viewer:one", source_grant.grant_id, at=revoked_at)
    later = revoked_at + timedelta(seconds=1)
    assert index.select_delivery_offer(
        OfferRequest(work_id=destination_offer.work_id, principal_scope="viewer:one"), at=later,
    ) is None
    assert index.authorize_delivery_offer(
        "viewer:one", destination_offer.offer_id, at=later,
    ) is None
    assert not index.offer_grant_is_active(
        "viewer:one", destination_offer.offer_id,
        f"placement-grant:{job.job_id}", expected_offer=destination_offer, at=later,
    )
    hls_root = tmp_path / "private-hls"
    hls_root.mkdir(mode=0o700)
    hls_package = hls_root / "session"
    with pytest.raises(CatalogError, match="fresh ready offer and active viewer grant"):
        index.reserve_hls_session(
            "a" * 32, "viewer:one", destination_offer.offer_id,
            f"placement-grant:{job.job_id}", hls_package,
            expires_at=later + timedelta(minutes=30), at=later,
        )
    assert not hls_package.exists()


@pytest.mark.asyncio
async def test_source_offer_refresh_persists_readback_and_grant_together(tmp_path):
    source_root = tmp_path / "source-root"
    source_root.mkdir()
    source = source_root / "film.mp4"
    source.write_bytes(b"readable film")
    index = MediaIndex(tmp_path / "index.sqlite")
    now = datetime.now(timezone.utc)
    template = DeliveryOffer(
        offer_id="offer:source", work_id="tmdb:film-1", edition_id="edition:1",
        rendition_id="h264-720p", provider="jellyfin", provider_item_id="item-1",
        principal_scope="viewer:one", source_revision="asset:r1",
        readiness=OfferReadiness.unknown, observed_at=now, width=1280, height=720,
        video_codec="h264",
    )
    grant = OfferGrant(
        grant_id="grant:source", offer_id=template.offer_id,
        principal_scope=template.principal_scope, permissions=frozenset({"playback.read"}),
    )
    index.sync("jellyfin", template.principal_scope, [ProviderMediaItem(
        provider="jellyfin", provider_item_id=template.provider_item_id,
        principal_scope=template.principal_scope, title="Example", media_type="movie",
        source_revision=template.source_revision, raw_reference={"Id": template.provider_item_id},
    )], cursor="catalog-1", completed=True, full_scan=True, checked_at=now)
    content_hash = hashlib.sha256(source.read_bytes()).hexdigest()

    class ReadbackAdapter:
        async def resolve_local_item_path(self, **kwargs):
            assert kwargs == {"item_id": "item-1", "allowed_roots": [source_root]}
            return source

        def hash_stable_local_file(self, path):
            assert path == source
            return content_hash, source.read_bytes()[0]

        async def verify_placed_item(self, **kwargs):
            assert kwargs["expected_sha256"] == content_hash
            observed_at = datetime.now(timezone.utc)
            return OfferEvidence(
                kind=OfferEvidenceKind.destination_readback,
                source_revision=kwargs["source_revision"], observed_at=observed_at,
                reference="jellyfin:item-1:source-1", location_id="http://127.0.0.1:8096",
                provider_item_id="item-1", content_sha256=content_hash,
                destination_path_sha256=hashlib.sha256(str(source.resolve()).encode()).hexdigest(),
                video_codec="h264", width=1280, height=720,
            )

    with pytest.raises(CatalogError, match="fresh catalog item revision"):
        await refresh_jellyfin_source_offer(
            index, ReadbackAdapter(), replace(template, source_revision="asset:stale"), grant,
            allowed_source_roots=[source_root], title="Example", year=2025, at=now,
        )
    assert index.get_delivery_offer(template.principal_scope, template.offer_id) is None

    refreshed = await refresh_jellyfin_source_offer(
        index, ReadbackAdapter(), template, grant, allowed_source_roots=[source_root],
        title="Example", year=2025, at=now,
    )
    assert refreshed.readiness == OfferReadiness.ready
    stored = index.get_delivery_offer(template.principal_scope, template.offer_id)
    assert stored == refreshed
    assert index.get_offer_grant(template.principal_scope, grant.grant_id, grant.offer_id) == grant
    selected = index.select_delivery_offer(
        OfferRequest(work_id=template.work_id, principal_scope=template.principal_scope),
        at=refreshed.observed_at,
    )
    assert selected is not None and selected.offer == refreshed


def test_catalog_search_api_requires_matching_named_user_and_returns_scoped_page(tmp_path, monkeypatch):
    from fastapi.testclient import TestClient

    from api import build_app
    from auth import AuthConfig, create_jwt
    from scenarios import ScenarioManager
    from state import AppState
    from transport import IdentityKeyPair

    for name in (
        "OZMA_MEDIA_INDEX_PATH", "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_API_KEY",
        "OZMA_JELLYFIN_USER_ID", "OZMA_MEDIA_PRINCIPAL_SCOPE",
        "OZMA_MEDIA_PRINCIPAL_USER_ID",
    ):
        monkeypatch.delenv(name, raising=False)
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.sync("jellyfin", "viewer:user-1", [
        ProviderMediaItem(
            "jellyfin", "item-1", "viewer:user-1", "Example Movie", "movie", "rev-1", {},
            provider_ids={"Tmdb": "123"},
        ),
        ProviderMediaItem(
            "jellyfin", "item-2", "viewer:user-1", "Second Movie", "movie", "rev-1", {},
            provider_ids={"Tmdb": "456"},
        ),
    ], completed=True, cursor="cursor")
    keypair = IdentityKeyPair.generate()
    state = AppState()
    app = build_app(
        state, ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), jwt_keypair=keypair,
    )
    app.state.media_catalog_runtime = (index, None, "viewer:user-1", "user-1")
    client = TestClient(app)
    wrong_user = create_jwt(keypair, ["read"], subject="user-2")
    response = client.get(
        "/api/v1/media/catalog/search?q=Example",
        headers={"Authorization": f"Bearer {wrong_user}"},
    )
    assert response.status_code == 403
    response = client.get(
        "/api/v1/media/catalog/browse?limit=1",
        headers={"Authorization": f"Bearer {wrong_user}"},
    )
    assert response.status_code == 403

    matching_user = create_jwt(keypair, ["read"], subject="user-1")
    response = client.get(
        "/api/v1/media/catalog/search?q=Example",
        headers={"Authorization": f"Bearer {matching_user}"},
    )
    assert response.status_code == 200
    payload = response.json()
    assert [item["title"] for item in payload["items"]] == ["Example Movie"]
    assert payload["principal_scope"] == "viewer:user-1"
    assert payload["items"][0]["media_identity"]["work_id"] == "movie:tmdb:123"
    browse = client.get(
        "/api/v1/media/catalog/browse?limit=1&provider=jellyfin&media_type=movie",
        headers={"Authorization": f"Bearer {matching_user}"},
    )
    assert browse.status_code == 200
    first_page = browse.json()
    assert [item["provider_item_id"] for item in first_page["items"]] == ["item-1"]
    assert first_page["next_cursor"]
    browse_next = client.get(
        "/api/v1/media/catalog/browse?limit=1&provider=jellyfin&media_type=movie&cursor="
        + first_page["next_cursor"],
        headers={"Authorization": f"Bearer {matching_user}"},
    )
    assert [item["provider_item_id"] for item in browse_next.json()["items"]] == ["item-2"]
    item_detail = client.get(
        "/api/v1/media/catalog/items/jellyfin/item-2",
        headers={"Authorization": f"Bearer {matching_user}"},
    )
    assert item_detail.status_code == 200
    assert item_detail.json()["item"]["media_identity"]["work_id"] == "movie:tmdb:456"
    wrong_scope_item = client.get(
        "/api/v1/media/catalog/items/jellyfin/item-2",
        headers={"Authorization": f"Bearer {wrong_user}"},
    )
    assert wrong_scope_item.status_code == 403
    substring_mode = client.get(
        "/api/v1/media/catalog/search?q=ample&mode=substring",
        headers={"Authorization": f"Bearer {matching_user}"},
    )
    assert substring_mode.status_code == 200
    assert [item["title"] for item in substring_mode.json()["items"]] == ["Example Movie"]

    from media_index import CatalogSearchTooBroad

    original_search_page = index.search_page

    def over_budget(*args, **kwargs):
        if kwargs.get("mode") == "substring":
            raise CatalogSearchTooBroad("Substring search exceeded its bounded work budget.")
        return original_search_page(*args, **kwargs)

    monkeypatch.setattr(index, "search_page", over_budget)
    broad_query = client.get(
        "/api/v1/media/catalog/search?q=too-broad&mode=substring",
        headers={"Authorization": f"Bearer {matching_user}"},
    )
    assert broad_query.status_code == 422
    assert "bounded work budget" in broad_query.json()["detail"]


def test_offer_selection_api_respects_requested_edition(tmp_path, monkeypatch):
    from fastapi.testclient import TestClient

    from api import build_app
    from auth import AuthConfig, create_jwt
    from scenarios import ScenarioManager
    from state import AppState
    from transport import IdentityKeyPair

    for name in (
        "OZMA_MEDIA_INDEX_PATH", "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_API_KEY",
        "OZMA_JELLYFIN_USER_ID", "OZMA_MEDIA_PRINCIPAL_SCOPE",
        "OZMA_MEDIA_PRINCIPAL_USER_ID",
    ):
        monkeypatch.delenv(name, raising=False)
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    offers = []
    for offer_id, edition_id in (
        ("offer-theatrical", "edition-theatrical"),
        ("offer-director-cut", "edition-director-cut"),
    ):
        evidence = OfferEvidence(
            kind=OfferEvidenceKind.destination_readback, source_revision="r1",
            observed_at=now, reference=f"readback:{offer_id}",
            location_id="local-store",
        )
        offer = DeliveryOffer(
            offer_id=offer_id, work_id="movie:tmdb:100", edition_id=edition_id,
            rendition_id="h264-1080p", provider="jellyfin", provider_item_id=offer_id,
            principal_scope="viewer:user-1", source_revision="r1",
            readiness=OfferReadiness.ready, observed_at=now,
            width=1920, height=1080, video_codec="h264",
            verified_readiness_evidence=evidence,
        )
        offers.append(offer)
        index.put_delivery_offer(offer)
        index.put_offer_grant(OfferGrant(
            grant_id=f"grant-{offer_id}", offer_id=offer_id,
            principal_scope="viewer:user-1", permissions=frozenset({"playback.read"}),
        ))
    keypair = IdentityKeyPair.generate()
    state = AppState()
    app = build_app(
        state, ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), jwt_keypair=keypair,
    )
    app.state.media_catalog_runtime = (index, None, "viewer:user-1", "user-1")
    token = create_jwt(keypair, ["read"], subject="user-1")
    headers = {"Authorization": f"Bearer {token}"}

    with TestClient(app) as client:
        selected = client.get(
            "/api/v1/media/offers/select?work_id=movie%3Atmdb%3A100&edition_id=edition-director-cut",
            headers=headers,
        )
        assert selected.status_code == 200
        assert selected.json()["offer"]["offer_id"] == "offer-director-cut"
        missing = client.get(
            "/api/v1/media/offers/select?work_id=movie%3Atmdb%3A100&edition_id=edition-unavailable",
            headers=headers,
        )
        assert missing.status_code == 404


def test_watchlist_api_is_user_scoped_and_works_without_provider_config(tmp_path, monkeypatch):
    from fastapi.testclient import TestClient

    from api import build_app
    from auth import AuthConfig, create_jwt
    from scenarios import ScenarioManager
    from state import AppState
    from transport import IdentityKeyPair

    for name in (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_API_KEY", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_PRINCIPAL_SCOPE", "OZMA_MEDIA_PRINCIPAL_USER_ID",
    ):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(tmp_path / "watchlist.sqlite"))
    keypair = IdentityKeyPair.generate()
    state = AppState()
    app = build_app(
        state, ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), jwt_keypair=keypair,
    )
    alice = create_jwt(keypair, ["read", "write"], subject="alice")
    bob = create_jwt(keypair, ["read", "write"], subject="bob")
    anonymous = create_jwt(keypair, ["admin"])

    with TestClient(app) as client:
        added = client.post(
            "/api/v1/media/watchlist",
            headers={"Authorization": f"Bearer {alice}"},
            json={"work_id": "tmdb:101", "title": "Unavailable film", "media_type": "movie"},
        )
        assert added.status_code == 201
        assert client.post(
            "/api/v1/media/watchlist",
            headers={"Authorization": f"Bearer {alice}"},
            json={"work_id": "tmdb:101", "title": "Unavailable film", "media_type": "movie"},
        ).status_code == 200
        assert client.get(
            "/api/v1/media/watchlist", headers={"Authorization": f"Bearer {alice}"},
        ).json()["entries"][0]["work_id"] == "tmdb:101"
        assert client.get(
            "/api/v1/media/watchlist", headers={"Authorization": f"Bearer {bob}"},
        ).json()["entries"] == []
        assert client.get(
            "/api/v1/media/watchlist", headers={"Authorization": f"Bearer {anonymous}"},
        ).status_code == 403
        removed = client.delete(
            "/api/v1/media/watchlist?entry_id=" + added.json()["entry"]["entry_id"],
            headers={"Authorization": f"Bearer {alice}"},
        )
        assert removed.status_code == 200
        assert client.get(
            "/api/v1/media/watchlist", headers={"Authorization": f"Bearer {alice}"},
        ).json()["entries"] == []


def test_movie_watch_api_lists_and_cancels_only_for_its_mapped_user(tmp_path):
    from fastapi.testclient import TestClient

    from api import build_app
    from auth import AuthConfig, create_jwt
    from scenarios import ScenarioManager
    from state import AppState
    from transport import IdentityKeyPair
    from controller.voice_terminal import VoiceConfig, pending_for

    config = VoiceConfig.model_validate({
        "nemo_origin": "http://127.0.0.1:18030",
        "pending_movies": str(tmp_path / "watches.sqlite"),
        "seerr": {"origin": "http://127.0.0.1:5055", "user_id": 7},
        "jellyfin": {
            "origin": "http://127.0.0.1:8096", "user_id": "jf-7",
            "display_socket": str(tmp_path / "mpv.sock"),
        },
    })
    store = pending_for(config)
    assert store is not None
    movie = PendingMovie(101, "Arrival", "2016", time.time() + 3600, 0,
                         occurrence="watch-101")
    import asyncio
    asyncio.run(store.remember(movie))

    keypair = IdentityKeyPair.generate()
    state = AppState()
    app = build_app(
        state, ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), jwt_keypair=keypair,
    )
    app.state.movie_watch_runtime = (config, "alice")
    acquisition_index = MediaIndex(tmp_path / "acquisition-index.sqlite")
    now = datetime.now(timezone.utc)
    acquisition_index.begin_acquisition(AcquisitionRecord(
        acquisition_id="watch-101", idempotency_key="watch-101",
        principal_scope="user:alice", work_id="movie:tmdb:101", provider="seerr",
        state=AcquisitionState.submitting, created_at=now, updated_at=now,
    ))
    acquisition_index.transition_acquisition(
        "watch-101", "user:alice", AcquisitionState.accepted,
        provider_request_id="seerr-55", evidence="Seerr confirmed the request.",
    )
    app.state.media_index = acquisition_index
    alice_read = create_jwt(keypair, ["read"], subject="alice")
    alice_write = create_jwt(keypair, ["read", "write"], subject="alice")
    bob = create_jwt(keypair, ["read", "write"], subject="bob")

    with TestClient(app) as client:
        assert client.get("/api/v1/media/movie-watches").status_code == 401
        assert client.get(
            "/api/v1/media/movie-watches",
            headers={"Authorization": f"Bearer {bob}"},
        ).status_code == 403
        listed = client.get(
            "/api/v1/media/movie-watches",
            headers={"Authorization": f"Bearer {alice_read}"},
        )
        assert listed.status_code == 200
        assert listed.json()["watches"] == [{
            "watch_id": "watch-101", "work_id": "movie:tmdb:101",
            "title": "Arrival", "year": "2016",
            "status": "watching", "cancellable": True,
            "acquisition": {
                "state": "accepted", "provider": "seerr",
                "provider_request_id": "seerr-55",
                "updated_at": acquisition_index.list_acquisitions("user:alice")[0].updated_at.isoformat(),
            },
        }]
        acquisitions = client.get(
            "/api/v1/media/acquisitions?work_id=movie:tmdb:101",
            headers={"Authorization": f"Bearer {alice_read}"},
        )
        assert acquisitions.status_code == 200
        assert acquisitions.json()["acquisitions"][0]["state"] == "accepted"
        assert client.get(
            "/api/v1/media/acquisitions",
            headers={"Authorization": f"Bearer {bob}"},
        ).json()["acquisitions"] == []
        cancelled = client.post(
            "/api/v1/media/movie-watches/watch-101/cancel",
            headers={"Authorization": f"Bearer {alice_write}"},
        )
        assert cancelled.status_code == 200
        assert cancelled.json()["cancelled"] is True
        denied_write = client.post(
            "/api/v1/media/movie-watches/watch-101/cancel",
            headers={"Authorization": f"Bearer {alice_read}"},
        )
        assert denied_write.status_code == 403
        conflict = client.post(
            "/api/v1/media/movie-watches/watch-101/cancel",
            headers={"Authorization": f"Bearer {alice_write}"},
        )
        assert conflict.status_code == 409
        assert client.get(
            "/api/v1/media/movie-watches",
            headers={"Authorization": f"Bearer {alice_read}"},
        ).json()["watches"] == []
        assert client.get(
            "/api/v1/media/acquisitions?work_id=movie:tmdb:101",
            headers={"Authorization": f"Bearer {alice_read}"},
        ).json()["acquisitions"][0]["state"] == "accepted"
    assert asyncio.run(store.state(movie))[0] == "cancelled"


def test_seerr_discovery_is_read_only_stable_and_viewer_bound(tmp_path, monkeypatch):
    from fastapi.testclient import TestClient

    from api import build_app
    from auth import AuthConfig, create_jwt
    from scenarios import ScenarioManager
    from state import AppState
    from transport import IdentityKeyPair
    from controller.voice_seerr import Movie, Seerr
    from controller.voice_terminal import VoiceConfig

    config = VoiceConfig.model_validate({
        "nemo_origin": "http://127.0.0.1:18030",
        "pending_movies": str(tmp_path / "watches.sqlite"),
        "seerr": {"origin": "http://127.0.0.1:5055", "user_id": 7},
        "jellyfin": {
            "origin": "http://127.0.0.1:8096", "user_id": "jf-7",
            "display_socket": str(tmp_path / "mpv.sock"),
        },
    })
    monkeypatch.setenv("OZMA_SEERR_API_KEY", "test-seerr-key")
    calls = []

    async def find(_self, query):
        calls.append(query)
        return [Movie(329865, "Arrival", "2016")]

    monkeypatch.setattr(Seerr, "find", find)
    keypair = IdentityKeyPair.generate()
    state = AppState()
    app = build_app(
        state, ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), jwt_keypair=keypair,
    )
    app.state.movie_watch_runtime = (config, "alice")
    alice = create_jwt(keypair, ["read"], subject="alice")
    bob = create_jwt(keypair, ["read"], subject="bob")

    with TestClient(app) as client:
        assert client.get("/api/v1/media/discovery/seerr?q=Arrival").status_code == 401
        assert client.get(
            "/api/v1/media/discovery/seerr?q=Arrival",
            headers={"Authorization": f"Bearer {bob}"},
        ).status_code == 403
        discovery_response = client.get(
            "/api/v1/media/discovery/seerr?q=Arrival",
            headers={"Authorization": f"Bearer {alice}"},
        ).json()
        assert discovery_response["items"] == [{
            "work_id": "movie:tmdb:329865", "title": "Arrival",
            "release_year": 2016, "media_type": "movie", "availability": "not_checked",
            "catalog_items": [],
        }]
        assert discovery_response["catalog_projection"] == "unconfigured"
        assert client.get(
            "/api/v1/media/discovery/seerr?q=",
            headers={"Authorization": f"Bearer {alice}"},
        ).status_code == 422
    assert calls == ["Arrival"]


def test_seerr_discovery_joins_only_fresh_same_work_catalog_records_and_offers(tmp_path, monkeypatch):
    from fastapi.testclient import TestClient

    from api import build_app
    from auth import AuthConfig, create_jwt
    from scenarios import ScenarioManager
    from state import AppState
    from transport import IdentityKeyPair
    from controller.voice_seerr import Movie, Seerr
    from controller.voice_terminal import VoiceConfig

    scope = "viewer:alice"
    index = MediaIndex(tmp_path / "index.sqlite")
    matched = ProviderMediaItem(
        provider="jellyfin", provider_item_id="jf-arrival", principal_scope=scope,
        title="Arrival", media_type="movie", release_year=2016,
        provider_ids={"Tmdb": "329865", "Imdb": "tt2543164"},
        raw_reference={"Id": "jf-arrival"}, source_revision="rev-1",
    )
    same_title_other_work = ProviderMediaItem(
        provider="jellyfin", provider_item_id="jf-other", principal_scope=scope,
        title="Arrival", media_type="movie", release_year=2016,
        provider_ids={"Tmdb": "999999"},
        raw_reference={"Id": "jf-other"}, source_revision="rev-other",
    )
    stale_match = ProviderMediaItem(
        provider="plex", provider_item_id="plex-arrival", principal_scope=scope,
        title="Arrival", media_type="movie", release_year=2016,
        provider_ids={"tmdb": "329865"},
        raw_reference={"ratingKey": "plex-arrival"}, source_revision="rev-stale",
    )
    other_scope_match = ProviderMediaItem(
        provider="jellyfin", provider_item_id="jf-bob", principal_scope="viewer:bob",
        title="Arrival", media_type="movie", release_year=2016,
        provider_ids={"Tmdb": "329865"},
        raw_reference={"Id": "jf-bob"}, source_revision="rev-bob",
    )
    index.sync("jellyfin", scope, [matched, same_title_other_work], cursor=None, completed=True)
    index.sync("plex", scope, [stale_match], cursor=None, completed=True)
    index.sync("plex", scope, [], cursor=None, completed=True, full_scan=True)
    index.sync("jellyfin", "viewer:bob", [other_scope_match], cursor=None, completed=True)

    now = datetime.now(timezone.utc)
    offer = DeliveryOffer(
        offer_id="offer:arrival", work_id="movie:tmdb:329865", edition_id="jellyfin:jf-arrival",
        rendition_id="1080p", provider="jellyfin", provider_item_id="jf-arrival",
        principal_scope=scope, source_revision="rev-1", readiness=OfferReadiness.ready,
        observed_at=now, width=1920, height=1080, video_codec="h264",
        verified_readiness_evidence=OfferEvidence(
            kind=OfferEvidenceKind.destination_readback, source_revision="rev-1",
            observed_at=now, reference="jellyfin:jf-arrival", location_id="jellyfin-local",
            provider_item_id="jf-arrival", content_sha256="a" * 64,
            destination_path_sha256="b" * 64,
        ),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(OfferGrant(
        grant_id="grant:arrival", offer_id=offer.offer_id, principal_scope=scope,
        permissions=frozenset({"playback.read"}),
    ))

    config = VoiceConfig.model_validate({
        "nemo_origin": "http://127.0.0.1:18030",
        "pending_movies": str(tmp_path / "watches.sqlite"),
        "seerr": {"origin": "http://127.0.0.1:5055", "user_id": 7},
        "jellyfin": {
            "origin": "http://127.0.0.1:8096", "user_id": "jf-7",
            "display_socket": str(tmp_path / "mpv.sock"),
        },
    })
    monkeypatch.setenv("OZMA_SEERR_API_KEY", "test-seerr-key")
    calls = []

    async def find(_self, query):
        calls.append(("find", query))
        return [Movie(329865, "Arrival", "2016")]

    async def request(_self, movie):
        calls.append(("request", movie.id))

    monkeypatch.setattr(Seerr, "find", find)
    monkeypatch.setattr(Seerr, "request", request)
    keypair = IdentityKeyPair.generate()
    state = AppState()
    app = build_app(
        state, ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), jwt_keypair=keypair,
    )
    app.state.movie_watch_runtime = (config, "alice")
    app.state.media_index = index
    app.state.media_catalog_runtime = (index, object(), scope, "alice")
    alice = create_jwt(keypair, ["read"], subject="alice")

    with TestClient(app) as client:
        response = client.get(
            "/api/v1/media/discovery/seerr?q=Arrival",
            headers={"Authorization": f"Bearer {alice}"},
        )
        app.state.media_catalog_runtime = (index, object(), scope, "bob")
        mismatched_catalog = client.get(
            "/api/v1/media/discovery/seerr?q=Arrival",
            headers={"Authorization": f"Bearer {alice}"},
        )
    assert response.status_code == 200
    result = response.json()
    assert result["catalog_projection"] == "joined"
    assert result["items"][0]["availability"] == "not_checked"
    assert result["items"][0]["catalog_items"] == [{
        "provider": "jellyfin", "provider_item_id": "jf-arrival",
        "provider_ids": {"Imdb": "tt2543164", "Tmdb": "329865"},
        "media_identity": {
            "work_id": "movie:tmdb:329865", "edition_id": "jellyfin:jf-arrival",
            "identity_namespace": "tmdb", "identity_value": "329865",
        },
        "source_revision": "rev-1", "observed_at": matched.observed_at,
        "freshness": "fresh", "offers": [{
            "offer_id": "offer:arrival", "edition_id": "jellyfin:jf-arrival",
            "rendition_id": "1080p", "readiness_observed": "ready",
            "observed_at": now.isoformat(), "playback_authorized": True,
        }],
    }]
    assert mismatched_catalog.json()["catalog_projection"] == "not_bound"
    assert mismatched_catalog.json()["items"][0]["catalog_items"] == []
    assert calls == [("find", "Arrival"), ("find", "Arrival")]


def test_native_media_offer_serves_authenticated_single_byte_ranges(tmp_path, monkeypatch):
    from fastapi.testclient import TestClient

    from api import build_app
    from auth import AuthConfig, create_jwt
    from scenarios import ScenarioManager
    from state import AppState
    from transport import IdentityKeyPair

    for name in (
        "OZMA_MEDIA_INDEX_PATH", "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_API_KEY",
        "OZMA_JELLYFIN_USER_ID", "OZMA_MEDIA_PRINCIPAL_SCOPE",
        "OZMA_MEDIA_PRINCIPAL_USER_ID",
    ):
        monkeypatch.delenv(name, raising=False)
    root = tmp_path / "media"
    root.mkdir()
    media_path = root / "Arrival.mp4"
    subtitle_file = root / "Arrival.srt"
    subtitle_file.write_text(
        "1\n00:00:00,500 --> 00:00:07,500\nARRIVAL CAPTION\n", encoding="utf-8",
    )
    ffmpeg = shutil.which("ffmpeg")
    if ffmpeg is None:
        pytest.skip("FFmpeg is required for the end-to-end HLS API qualification.")
    subprocess.run([
        ffmpeg, "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=24",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
        "-f", "lavfi", "-i", "sine=frequency=880:sample_rate=48000",
        "-i", str(subtitle_file),
        "-t", "8", "-map", "0:v:0", "-map", "1:a:0", "-map", "2:a:0", "-map", "3:s:0",
        "-vf", "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv",
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "28",
        "-pix_fmt", "yuv420p", "-color_primaries", "bt709", "-color_trc", "bt709",
        "-colorspace", "bt709", "-color_range", "tv", "-c:a", "aac", "-b:a", "96k", "-c:s", "mov_text",
        "-metadata:s:s:0", "language=eng",
        "-metadata:s:a:0", "language=eng", "-metadata:s:a:1", "language=jpn",
        "-movflags", "+faststart", "-y", str(media_path),
    ], check=True, timeout=60)
    content = media_path.read_bytes()
    media_path.write_bytes(content)
    content_hash = hashlib.sha256(content).hexdigest()
    path_hash = hashlib.sha256(str(media_path.resolve()).encode()).hexdigest()
    index = MediaIndex(tmp_path / "index.sqlite")
    index.sync("jellyfin", "viewer-a", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="jf-1", principal_scope="viewer-a",
        title="Arrival", media_type="movie", source_revision="r1",
        provider_ids={"tmdb": "329865"}, raw_reference={
            "Id": "jf-1", "UserData": {"Played": False, "PlaybackPositionTicks": 42_000_000},
            "RunTimeTicks": 120_000_000,
        },
    )], cursor="c1", completed=True)
    imported_row = index.get_catalog_item("viewer-a", "jellyfin", "jf-1")
    index.record_migration_import(
        "33333333-3333-4333-8333-333333333333", "b" * 64,
        [{
            "provider_user_id": "11111111-1111-4111-8111-111111111111",
            "ozma_user_id": "22222222-2222-4222-8222-222222222222",
            "principal_scope": "viewer-a",
        }],
        [{
            "principal_scope": "viewer-a", "provider_item_id": "jf-1", "root_id": "movies",
            "relative_path": media_path.name, "size_bytes": len(content),
            "source_revision": "r1", "content_sha256": content_hash,
        }],
        [{key: imported_row[key] for key in (
            "principal_scope", "provider_item_id", "title", "media_type", "release_year",
            "provider_ids", "raw_reference", "source_revision", "observed_at",
        )}],
        [{"principal_scope": "viewer-a", "root_id": "movies", "local_root": str(root)}],
        [],
    )
    now = datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback, source_revision="r1", observed_at=now,
        reference="jellyfin:jf-1:source-1", provider_item_id="jf-1",
        content_sha256=content_hash, destination_path_sha256=path_hash,
        video_codec="h264", width=1280, height=720,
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

    class Adapter:
        async def resolve_local_item_path(self, *, item_id, allowed_roots):
            raise AssertionError("Imported media should resolve from its adopted path record.")

    monkeypatch.setenv("OZMA_MEDIA_SOURCE_ROOTS", json.dumps([str(root)]))
    keypair = IdentityKeyPair.generate()
    state = AppState()
    app = build_app(
        state, ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), jwt_keypair=keypair,
    )
    app.state.media_catalog_runtime = (index, Adapter(), "viewer-a", "alice")
    alice = create_jwt(keypair, ["read", "write"], subject="alice")
    bob = create_jwt(keypair, ["read"], subject="bob")

    with TestClient(app) as client:
        url = "/api/v1/media/offers/offer:direct/content"
        assert client.get(url).status_code == 401
        assert client.get(url, headers={"Authorization": f"Bearer {bob}"}).status_code == 403

        headers = {"Authorization": f"Bearer {alice}"}
        monkeypatch.setenv("OZMA_MEDIA_SOURCE_ROOTS", json.dumps([str(tmp_path)]))
        outside_root = client.get(url, headers=headers)
        assert outside_root.status_code == 404
        monkeypatch.setenv("OZMA_MEDIA_SOURCE_ROOTS", json.dumps([str(root)]))
        selected = client.get(
            "/api/v1/media/offers/select?work_id=movie%3Atmdb%3A329865", headers=headers,
        )
        assert selected.status_code == 200
        assert selected.json()["offer"]["offer_id"] == "offer:direct"
        assert selected.json()["content_url"].endswith("offer%3Adirect/content")
        assert client.get(
            "/api/v1/media/offers/select?work_id=movie%3Atmdb%3A329865&min_width=1920",
            headers=headers,
        ).status_code == 404
        assert client.get(
            "/api/v1/media/offers/select?work_id=movie%3Atmdb%3A329865&preferred_width=1280",
            headers=headers,
        ).status_code == 422
        ranged = client.get(url, headers={**headers, "Range": "bytes=2-5"})
        assert ranged.status_code == 206
        assert ranged.content == content[2:6]
        assert ranged.headers["Content-Range"] == f"bytes 2-5/{len(content)}"
        assert ranged.headers["Accept-Ranges"] == "bytes"
        assert ranged.headers["Cache-Control"] == "private, no-store"

        full = client.get(url, headers={**headers, "If-Range": '"stale-etag"', "Range": "bytes=2-5"})
        assert full.status_code == 200
        assert full.content == content
        invalid = client.get(url, headers={**headers, "Range": "bytes=0-1,4-5"})
        assert invalid.status_code == 416
        assert invalid.headers["Content-Range"] == f"bytes */{len(content)}"

        original_grant_check = index.offer_grant_is_active
        checks = 0

        def revoke_during_transfer(*args, **kwargs):
            nonlocal checks
            checks += 1
            if checks == 2:
                assert index.revoke_offer_grant("viewer-a", grant.grant_id)
            return original_grant_check(*args, **kwargs)

        monkeypatch.setattr(index, "offer_grant_is_active", revoke_during_transfer)
        interrupted = client.get(
            url, headers={**headers, "Range": "bytes=0-131071"},
        )
        assert interrupted.status_code == 206
        assert interrupted.content == content[:64 * 1024]
        assert checks == 2
        monkeypatch.setattr(index, "offer_grant_is_active", original_grant_check)
        grant = replace(grant, grant_id="grant:direct:renewed")
        index.put_offer_grant(grant)

        # Exercise real FFmpeg packaging through the authenticated HTTP path.
        hls_root = tmp_path / "hls"
        hls_root.mkdir(mode=0o700)
        hls_root.chmod(0o700)
        monkeypatch.setenv("OZMA_MEDIA_HLS_ROOT", str(hls_root))
        monkeypatch.setenv("OZMA_MEDIA_HLS_VIDEO_ENCODER", "libx264")
        tracks = client.get(
            "/api/v1/media/offers/offer%3Adirect/tracks", headers={"Authorization": f"Bearer {alice}"},
        )
        assert tracks.status_code == 200, tracks.text
        assert client.get(
            "/api/v1/media/offers/offer%3Adirect/tracks",
            headers={"Authorization": f"Bearer {bob}"},
        ).status_code == 403
        audio_tracks = tracks.json()["audio_tracks"]
        subtitle_tracks = tracks.json()["subtitle_tracks"]
        assert [track["language"] for track in audio_tracks] == ["eng", "jpn"]
        assert len(subtitle_tracks) == 1 and subtitle_tracks[0]["kind"] == "text"
        assert subtitle_tracks[0]["hls_burn_in_supported"] is True
        assert subtitle_tracks[0]["hls_burn_in_reason"] is None
        invalid_track = client.post(
            "/api/v1/media/offers/offer%3Adirect/hls",
            headers={"Authorization": f"Bearer {alice}"},
            json={"audio_stream_index": 100_000},
        )
        assert invalid_track.status_code == 422
        invalid_subtitle = client.post(
            "/api/v1/media/offers/offer%3Adirect/hls",
            headers={"Authorization": f"Bearer {alice}"},
            json={"subtitle_stream_index": 100_000},
        )
        assert invalid_subtitle.status_code == 422
        created = client.post(
            "/api/v1/media/offers/offer%3Adirect/hls", headers={"Authorization": f"Bearer {alice}"},
            json={"audio_stream_index": audio_tracks[1]["stream_index"],
                  "subtitle_stream_index": subtitle_tracks[0]["stream_index"]},
        )
        assert created.status_code == 201, created.text
        hls = created.json()
        assert hls["audio_language"] == "jpn"
        assert hls["audio_stream_index"] == audio_tracks[1]["stream_index"]
        assert hls["subtitle_stream_index"] == subtitle_tracks[0]["stream_index"]
        assert hls["subtitle_language"] == "eng"
        assert hls["subtitle_kind"] == "text"
        reused = client.post(
            "/api/v1/media/offers/offer%3Adirect/hls",
            headers={"Authorization": f"Bearer {alice}"},
            json={"audio_stream_index": audio_tracks[1]["stream_index"],
                  "subtitle_stream_index": subtitle_tracks[0]["stream_index"]},
        )
        assert reused.status_code == 200, reused.text
        assert reused.json()["session_id"] == hls["session_id"]
        progress_body = {
            "session_id": hls["session_id"], "position_ms": 3_500, "duration_ms": 8_000,
        }
        saved_progress = client.post(
            "/api/v1/media/progress", headers={"Authorization": f"Bearer {alice}"},
            json=progress_body,
        )
        assert saved_progress.status_code == 200, saved_progress.text
        assert saved_progress.json()["progress"]["position_ms"] == 3_500
        assert saved_progress.json()["progress"]["watched"] is False
        progress_url = (
            "/api/v1/media/progress?work_id=movie%3Atmdb%3A329865&edition_id=edition%3Ajf-1"
            "&provider_item_id=jf-1"
        )
        returned_progress = client.get(
            progress_url, headers={"Authorization": f"Bearer {alice}"},
        )
        assert returned_progress.json()["progress"]["position_ms"] == 3_500
        assert returned_progress.json()["provider_progress"]["position_ms"] == 4_200
        assert returned_progress.json()["provider_progress"]["duration_ms"] == 12_000
        assert returned_progress.json()["provider_progress"]["source"] == "jellyfin"
        assert client.post(
            "/api/v1/media/progress", headers={"Authorization": f"Bearer {bob}"},
            json=progress_body,
        ).status_code == 403
        assert client.get(hls["master_url"], headers={"Authorization": f"Bearer {bob}"}).status_code == 403
        # Reopening the index models a controller restart; HLS session state is durable.
        restarted_index = MediaIndex(tmp_path / "index.sqlite")
        durable_session = restarted_index.get_hls_session(hls["session_id"], "viewer-a")
        assert durable_session is not None
        assert durable_session.audio_stream_index == audio_tracks[1]["stream_index"]
        assert durable_session.audio_language == "jpn"
        assert durable_session.subtitle_stream_index == subtitle_tracks[0]["stream_index"]
        assert durable_session.subtitle_kind == "text"
        assert restarted_index.get_playback_progress(
            "viewer-a", "movie:tmdb:329865", "edition:jf-1",
        )["position_ms"] == 3_500
        app.state.media_catalog_runtime = (restarted_index, Adapter(), "viewer-a", "alice")
        hls_headers = {"Authorization": f"Bearer {alice}"}
        master = client.get(hls["master_url"], headers=hls_headers)
        assert master.status_code == 200 and b"360p/index.m3u8" in master.content
        variant = client.get(hls["variants"][0]["playlist_url"], headers=hls_headers)
        assert variant.status_code == 200 and b"segment_00000.ts" in variant.content
        variant_name = hls["variants"][0]["name"]
        playlist_path = hls_root / hls["session_id"] / variant_name / "index.m3u8"
        decoded_audio = subprocess.run([
            ffmpeg, "-hide_banner", "-loglevel", "error", "-i", str(playlist_path),
            "-map", "0:a:0", "-ar", "48000", "-ac", "1", "-f", "s16le", "pipe:1",
        ], check=True, capture_output=True, timeout=30).stdout
        pcm = array("h")
        pcm.frombytes(decoded_audio[:len(decoded_audio) - len(decoded_audio) % 2])
        positive_crossings = sum(1 for left, right in zip(pcm, pcm[1:]) if left <= 0 < right)
        decoded_frequency = positive_crossings * 48_000 / max(1, len(pcm) - 1)
        assert 850 <= decoded_frequency <= 910, decoded_frequency
        segment_url = f"/api/v1/media/hls/{hls['session_id']}/{variant_name}/segment_00000.ts"
        segment = client.get(segment_url, headers=hls_headers)
        assert segment.status_code == 200 and segment.content.startswith(b"\x47")

        # Revoke after the request-level authorization check. The stream checks
        # again before yielding a segment chunk, so no bytes escape afterward.
        original_hls_grant_check = restarted_index.offer_grant_is_active
        hls_checks = 0

        def revoke_before_segment_chunk(*args, **kwargs):
            nonlocal hls_checks
            hls_checks += 1
            if hls_checks == 2:
                assert restarted_index.revoke_offer_grant("viewer-a", grant.grant_id)
            return original_hls_grant_check(*args, **kwargs)

        monkeypatch.setattr(restarted_index, "offer_grant_is_active", revoke_before_segment_chunk)
        interrupted_segment = client.get(segment_url, headers=hls_headers)
        assert interrupted_segment.status_code == 200
        assert interrupted_segment.content == b""
        assert hls_checks == 2
        revoked_progress = client.post(
            "/api/v1/media/progress", headers=hls_headers,
            json={**progress_body, "position_ms": 7_000},
        )
        assert revoked_progress.status_code == 403
        assert restarted_index.get_playback_progress(
            "viewer-a", "movie:tmdb:329865", "edition:jf-1",
        )["position_ms"] == 3_500
        monkeypatch.setattr(restarted_index, "offer_grant_is_active", original_hls_grant_check)

        grant = replace(grant, grant_id="grant:direct:final")
        index.put_offer_grant(grant)
        assert index.revoke_offer_grant("viewer-a", grant.grant_id, at=now)
        assert client.get(url, headers=headers).status_code == 404
        assert client.get(
            "/api/v1/media/offers/offer%3Adirect/tracks", headers=headers,
        ).status_code == 404
        assert client.get(hls["master_url"], headers=headers).status_code == 404
