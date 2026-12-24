from __future__ import annotations

from datetime import datetime, timedelta, timezone

import pytest

from controller.delivery_offers import (
    DeliveryOffer,
    OfferEvidence,
    OfferEvidenceKind,
    OfferGrant,
    OfferReadiness,
)
from controller.media_index import MediaIndex, ProviderMediaItem


def catalog_item(
    *,
    scope: str = "viewer-a",
    provider: str = "jellyfin",
    item_id: str = "jf-1",
    title: str = "Arrival",
    revision: str = "r1",
    media_type: str = "movie",
    provider_ids: dict[str, str] | None = None,
) -> ProviderMediaItem:
    return ProviderMediaItem(
        provider=provider,
        provider_item_id=item_id,
        principal_scope=scope,
        title=title,
        media_type=media_type,
        source_revision=revision,
        provider_ids=provider_ids if provider_ids is not None else {"tmdb": "329865"},
        raw_reference={"Id": item_id},
        observed_at="2026-12-20T00:00:00Z",
    )


def make_offer(
    *,
    scope: str = "viewer-a",
    provider: str = "jellyfin",
    item_id: str = "jf-1",
    work_id: str = "movie:tmdb:329865",
    edition_id: str = "jellyfin:jf-1",
    revision: str = "r1",
    offer_id: str | None = None,
    at: datetime | None = None,
) -> DeliveryOffer:
    now = at or datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=revision,
        observed_at=now,
        reference=f"{provider}:{item_id}:{revision}",
        provider_item_id=item_id,
        content_sha256="a" * 64,
        destination_path_sha256="b" * 64,
        video_codec="h264",
        width=1280,
        height=720,
    )
    return DeliveryOffer(
        offer_id=offer_id or f"offer:{scope}:{provider}:{item_id}",
        work_id=work_id,
        edition_id=edition_id,
        rendition_id="h264-720p",
        provider=provider,
        provider_item_id=item_id,
        principal_scope=scope,
        source_revision=revision,
        readiness=OfferReadiness.ready,
        observed_at=now,
        width=1280,
        height=720,
        video_codec="h264",
        verified_readiness_evidence=evidence,
    )


def make_grant(
    offer: DeliveryOffer,
    *,
    grant_id: str | None = None,
    permissions: frozenset[str] = frozenset({"playback.read"}),
    valid_from: datetime | None = None,
    valid_until: datetime | None = None,
    revoked_at: datetime | None = None,
) -> OfferGrant:
    return OfferGrant(
        grant_id=grant_id or f"grant:{offer.offer_id}",
        offer_id=offer.offer_id,
        principal_scope=offer.principal_scope,
        permissions=permissions,
        valid_from=valid_from,
        valid_until=valid_until,
        revoked_at=revoked_at,
    )


def publish(index: MediaIndex, offer: DeliveryOffer, **grant_kwargs) -> OfferGrant:
    grant = make_grant(offer, **grant_kwargs)
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)
    return grant


def test_continue_watching_is_fresh_scoped_bounded_and_most_recent_first(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    index.sync(
        "jellyfin",
        "viewer-a",
        [
            catalog_item(item_id="jf-1", title="Arrival", provider_ids={"tmdb": "329865"}),
            catalog_item(
                item_id="jf-2", title="Heat", revision="h1",
                provider_ids={"tmdb": "949"},
            ),
            catalog_item(
                item_id="jf-3", title="Dune", revision="d1",
                provider_ids={"tmdb": "438631"},
            ),
        ],
        cursor="c1",
        completed=True,
        full_scan=True,
    )
    offers = {
        "jf-1": make_offer(
            item_id="jf-1", work_id="movie:tmdb:329865", edition_id="jellyfin:jf-1",
        ),
        "jf-2": make_offer(
            item_id="jf-2", work_id="movie:tmdb:949", edition_id="jellyfin:jf-2",
            revision="h1",
        ),
        "jf-3": make_offer(
            item_id="jf-3", work_id="movie:tmdb:438631", edition_id="jellyfin:jf-3",
            revision="d1",
        ),
    }
    for offer in offers.values():
        publish(index, offer)

    index.save_playback_progress(
        "viewer-a", "movie:tmdb:329865", "jellyfin:jf-1",
        30_000, 120_000, at=now - timedelta(minutes=3),
    )
    index.save_playback_progress(
        "viewer-a", "movie:tmdb:949", "jellyfin:jf-2",
        50_000, 180_000, at=now - timedelta(minutes=1),
    )
    index.save_playback_progress(
        "viewer-a", "movie:tmdb:438631", "jellyfin:jf-3",
        10_000, 150_000, at=now - timedelta(minutes=2),
    )

    entries = index.list_continue_watching("viewer-a")
    assert [entry["title"] for entry in entries] == ["Heat", "Dune", "Arrival"]
    assert entries[0] == {
        "work_id": "movie:tmdb:949",
        "edition_id": "jellyfin:jf-2",
        "position_ms": 50_000,
        "duration_ms": 180_000,
        "updated_at": (now - timedelta(minutes=1)).astimezone(timezone.utc).isoformat(),
        "title": "Heat",
        "provider": "jellyfin",
        "provider_item_id": "jf-2",
        "media_type": "movie",
    }
    assert [entry["title"] for entry in index.list_continue_watching("viewer-a", limit=2)] == [
        "Heat", "Dune",
    ]
    assert index.list_continue_watching("viewer-a", limit=1)[0]["title"] == "Heat"
    assert index.list_continue_watching("viewer-b") == []
    assert index.list_continue_watching("") == []
    with pytest.raises(ValueError, match="limit"):
        index.list_continue_watching("viewer-a", limit=0)
    with pytest.raises(ValueError, match="limit"):
        index.list_continue_watching("viewer-a", limit=True)
    with pytest.raises(ValueError, match="limit"):
        index.list_continue_watching("viewer-a", limit=101)


def test_continue_watching_requires_positive_unwatched_progress(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    index.sync(
        "jellyfin",
        "viewer-a",
        [
            catalog_item(item_id="jf-1", title="Started", provider_ids={"tmdb": "1"}),
            catalog_item(item_id="jf-2", title="Watched", provider_ids={"tmdb": "2"}),
            catalog_item(item_id="jf-3", title="Unstarted", provider_ids={"tmdb": "3"}),
        ],
        cursor="c1",
        completed=True,
        full_scan=True,
    )
    for item_id, work_id in (("jf-1", "movie:tmdb:1"), ("jf-2", "movie:tmdb:2"), ("jf-3", "movie:tmdb:3")):
        publish(index, make_offer(
            item_id=item_id, work_id=work_id, edition_id=f"jellyfin:{item_id}",
        ))
        index.save_playback_progress(
            "viewer-a", work_id, f"jellyfin:{item_id}",
            1_000 if item_id == "jf-1" else 0,
            10_000,
            at=now,
        )
    index.save_playback_progress(
        "viewer-a", "movie:tmdb:1", "jellyfin:jf-1", 1_000, 10_000, at=now,
    )
    index.save_playback_progress(
        "viewer-a", "movie:tmdb:2", "jellyfin:jf-2", 9_500, 10_000,
        at=now + timedelta(seconds=1),
    )

    assert [entry["title"] for entry in index.list_continue_watching("viewer-a")] == ["Started"]


def test_continue_watching_excludes_stale_or_mismatched_catalog_identity(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    index.sync(
        "jellyfin",
        "viewer-a",
        [
            catalog_item(item_id="jf-fresh", title="Fresh", provider_ids={"tmdb": "1"}),
            catalog_item(item_id="jf-stale", title="Stale", provider_ids={"tmdb": "2"}),
            catalog_item(item_id="jf-review", title="Reviewed", provider_ids={"tmdb": "3"}),
        ],
        cursor="c1",
        completed=True,
        full_scan=True,
    )
    fresh_offer = make_offer(
        item_id="jf-fresh", work_id="movie:tmdb:1", edition_id="jellyfin:jf-fresh",
    )
    stale_offer = make_offer(
        item_id="jf-stale", work_id="movie:tmdb:2", edition_id="jellyfin:jf-stale",
    )
    review_offer = make_offer(
        item_id="jf-review", work_id="movie:tmdb:3", edition_id="jellyfin:jf-review",
    )
    for offer in (fresh_offer, stale_offer, review_offer):
        publish(index, offer)
    index.save_playback_progress(
        "viewer-a", "movie:tmdb:1", "jellyfin:jf-fresh", 2_000, 10_000, at=now,
    )
    index.save_playback_progress(
        "viewer-a", "movie:tmdb:2", "jellyfin:jf-stale", 2_000, 10_000, at=now,
    )
    index.save_playback_progress(
        "viewer-a", "movie:tmdb:3", "jellyfin:jf-other", 2_000, 10_000, at=now,
    )
    index.sync(
        "jellyfin",
        "viewer-a",
        [
            catalog_item(item_id="jf-fresh", title="Fresh", provider_ids={"tmdb": "1"}),
            catalog_item(item_id="jf-review", title="Reviewed", provider_ids={"tmdb": "3"}),
        ],
        cursor="c2",
        completed=True,
        full_scan=True,
    )

    assert [entry["title"] for entry in index.list_continue_watching("viewer-a")] == ["Fresh"]


def test_continue_watching_requires_active_grant_and_current_offer_identity(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)

    cases = {
        "active": {},
        "revoked": {"revoked_at": now - timedelta(seconds=1)},
        "expired": {"valid_until": now - timedelta(seconds=1)},
        "future": {"valid_from": now + timedelta(minutes=1)},
        "read-only": {"permissions": frozenset({"metadata.read"})},
    }
    items = [
        catalog_item(
            item_id=f"jf-{name}", title=name.title(), provider_ids={"tmdb": str(idx + 1)},
        )
        for idx, name in enumerate(cases)
    ]
    items.append(catalog_item(item_id="jf-revision", title="Revision", provider_ids={"tmdb": "99"}))
    items.append(catalog_item(item_id="jf-no-grant", title="No grant", provider_ids={"tmdb": "100"}))
    index.sync("jellyfin", "viewer-a", items, cursor="c1", completed=True, full_scan=True)

    for offset, (name, grant_kwargs) in enumerate(cases.items(), start=1):
        offer = make_offer(
            item_id=f"jf-{name}", work_id=f"movie:tmdb:{offset}",
            edition_id=f"jellyfin:jf-{name}",
        )
        publish(index, offer, **grant_kwargs)
        index.save_playback_progress(
            "viewer-a", offer.work_id, offer.edition_id, 2_000, 10_000,
            at=now + timedelta(seconds=offset),
        )
    index.put_delivery_offer(make_offer(
        item_id="jf-revision", work_id="movie:tmdb:99",
        edition_id="jellyfin:jf-revision", revision="old-revision",
    ))
    index.put_offer_grant(make_grant(make_offer(
        item_id="jf-revision", work_id="movie:tmdb:99",
        edition_id="jellyfin:jf-revision", revision="old-revision",
    )))
    index.save_playback_progress(
        "viewer-a", "movie:tmdb:99", "jellyfin:jf-revision", 2_000, 10_000, at=now,
    )
    index.save_playback_progress(
        "viewer-a", "movie:tmdb:100", "jellyfin:jf-no-grant", 2_000, 10_000, at=now,
    )

    assert [entry["title"] for entry in index.list_continue_watching("viewer-a")] == ["Active"]


def test_continue_watching_does_not_cross_viewer_scopes(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    index.sync(
        "jellyfin",
        "viewer-a",
        [catalog_item(scope="viewer-a", item_id="shared-id", title="Alice title")],
        cursor="a1",
        completed=True,
        full_scan=True,
    )
    index.sync(
        "jellyfin",
        "viewer-b",
        [catalog_item(scope="viewer-b", item_id="shared-id", title="Bob title")],
        cursor="b1",
        completed=True,
        full_scan=True,
    )
    alice_offer = make_offer(
        scope="viewer-a", item_id="shared-id",
        work_id="movie:tmdb:329865", edition_id="jellyfin:shared-id",
    )
    bob_offer = make_offer(
        scope="viewer-b", item_id="shared-id",
        work_id="movie:tmdb:329865", edition_id="jellyfin:shared-id",
    )
    publish(index, alice_offer)
    index.put_delivery_offer(bob_offer)
    index.save_playback_progress(
        "viewer-a", alice_offer.work_id, alice_offer.edition_id, 4_000, 10_000, at=now,
    )
    index.save_playback_progress(
        "viewer-b", bob_offer.work_id, bob_offer.edition_id, 6_000, 10_000, at=now,
    )

    assert index.list_continue_watching("viewer-a") == [{
        "work_id": "movie:tmdb:329865",
        "edition_id": "jellyfin:shared-id",
        "position_ms": 4_000,
        "duration_ms": 10_000,
        "updated_at": now.astimezone(timezone.utc).isoformat(),
        "title": "Alice title",
        "provider": "jellyfin",
        "provider_item_id": "shared-id",
        "media_type": "movie",
    }]
    assert index.list_continue_watching("viewer-b") == []
    assert index.list_continue_watching("viewer-c") == []

    publish(index, bob_offer)
    assert [entry["title"] for entry in index.list_continue_watching("viewer-b")] == [
        "Bob title",
    ]


def test_continue_watching_tracks_reviewed_native_identity_and_rejects_stale_review(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    native = ProviderMediaItem(
        provider="ozma-local",
        provider_item_id="native-1",
        principal_scope="viewer-a",
        title="Arrival local",
        media_type="movie",
        source_revision="sha256-r1",
        raw_reference={"root_index": 0, "relative_path": "Arrival.mp4"},
        observed_at="2026-12-20T00:00:00Z",
    )
    index.sync(
        "ozma-local", "viewer-a", [native], cursor=None, completed=True, full_scan=True,
    )
    initial = index.get_catalog_item("viewer-a", "ozma-local", "native-1")
    offer = make_offer(
        provider="ozma-local",
        item_id="native-1",
        work_id=initial["media_identity"]["work_id"],
        edition_id=initial["media_identity"]["edition_id"],
        revision="sha256-r1",
        at=now,
    )
    publish(index, offer)
    index.save_playback_progress(
        "viewer-a", offer.work_id, offer.edition_id, 5_000, 10_000, at=now,
    )
    assert index.list_continue_watching("viewer-a")[0]["work_id"].startswith(
        "asset:ozma-local:",
    )

    index.review_catalog_identity(
        "viewer-a", "ozma-local", "native-1", "tmdb", "329865",
        expected_source_revision="sha256-r1", reviewed_by="viewer-user", at=now,
    )
    entries = index.list_continue_watching("viewer-a")
    assert entries == [{
        "work_id": "movie:tmdb:329865",
        "edition_id": "ozma-local:native-1",
        "position_ms": 5_000,
        "duration_ms": 10_000,
        "updated_at": now.astimezone(timezone.utc).isoformat(),
        "title": "Arrival local",
        "provider": "ozma-local",
        "provider_item_id": "native-1",
        "media_type": "movie",
    }]

    changed = ProviderMediaItem(
        provider="ozma-local",
        provider_item_id="native-1",
        principal_scope="viewer-a",
        title="Arrival local",
        media_type="movie",
        source_revision="sha256-r2",
        raw_reference=native.raw_reference,
        observed_at="2026-12-20T00:01:00Z",
    )
    index.sync(
        "ozma-local", "viewer-a", [changed], cursor=None, completed=True, full_scan=True,
    )
    assert index.list_continue_watching("viewer-a") == []


def test_continue_watching_keeps_valid_provider_when_identity_collides(tmp_path):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    index.sync(
        "A", "viewer-a",
        [catalog_item(
            provider="A", item_id="shared", title="Upper", provider_ids={"tmdb": "77"},
        )],
        cursor="a1", completed=True, full_scan=True,
    )
    index.sync(
        "a", "viewer-a",
        [catalog_item(
            provider="a", item_id="shared", title="Lower", provider_ids={"tmdb": "77"},
        )],
        cursor="a2", completed=True, full_scan=True,
    )
    assert index.get_catalog_item("viewer-a", "A", "shared")["media_identity"] == {
        "work_id": "movie:tmdb:77",
        "edition_id": "a:shared",
        "identity_namespace": "tmdb",
        "identity_value": "77",
    }
    assert index.get_catalog_item("viewer-a", "a", "shared")["media_identity"] == {
        "work_id": "movie:tmdb:77",
        "edition_id": "a:shared",
        "identity_namespace": "tmdb",
        "identity_value": "77",
    }
    upper_offer = make_offer(
        provider="A", item_id="shared", work_id="movie:tmdb:77",
        edition_id="a:shared", offer_id="offer:upper",
    )
    lower_offer = make_offer(
        provider="a", item_id="shared", work_id="movie:tmdb:77",
        edition_id="a:shared", offer_id="offer:lower",
    )
    publish(index, upper_offer, revoked_at=now - timedelta(seconds=1))
    publish(index, lower_offer)
    index.save_playback_progress(
        "viewer-a", "movie:tmdb:77", "a:shared", 2_500, 10_000, at=now,
    )

    entries = index.list_continue_watching("viewer-a")
    assert len(entries) == 1
    assert entries[0]["title"] == "Lower"
    assert entries[0]["provider"] == "a"
    assert entries[0]["provider_item_id"] == "shared"


def test_continue_watching_streams_past_irrelevant_catalog_and_stops_at_limit(
    tmp_path, monkeypatch,
):
    index = MediaIndex(tmp_path / "catalog.sqlite")
    now = datetime.now(timezone.utc)
    noise = [
        catalog_item(
            item_id=f"noise-{idx}", title=f"Noise {idx}",
            provider_ids={"tmdb": str(10_000 + idx)},
        )
        for idx in range(300)
    ]
    targets = [
        catalog_item(
            item_id=f"target-{idx}", title=f"Recent {idx}",
            provider_ids={"tmdb": str(idx)},
        )
        for idx in range(1, 4)
    ]
    index.sync(
        "jellyfin", "viewer-a", [*noise, *targets],
        cursor="c1", completed=True, full_scan=True,
    )
    for idx in range(0, len(noise), 3):
        publish(index, make_offer(
            item_id=f"noise-{idx}", work_id=f"movie:tmdb:{10_000 + idx}",
            edition_id=f"jellyfin:noise-{idx}",
        ))
    for idx, target in enumerate(targets, start=1):
        publish(index, make_offer(
            item_id=target.provider_item_id,
            work_id=f"movie:tmdb:{idx}",
            edition_id=f"jellyfin:{target.provider_item_id}",
        ))
        index.save_playback_progress(
            "viewer-a", f"movie:tmdb:{idx}", f"jellyfin:{target.provider_item_id}",
            1_000 * idx, 10_000, at=now - timedelta(minutes=idx),
        )

    original_row_to_item = MediaIndex._row_to_item
    projected: list[str] = []

    def counted_row_to_item(row):
        projected.append(row[1])
        return original_row_to_item(row)

    monkeypatch.setattr(MediaIndex, "_row_to_item", staticmethod(counted_row_to_item))

    entries = index.list_continue_watching("viewer-a", limit=2)
    assert [entry["title"] for entry in entries] == ["Recent 1", "Recent 2"]
    assert projected == ["target-1", "target-2"]
