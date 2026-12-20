from dataclasses import replace
from datetime import datetime, timedelta, timezone

import pytest

from controller.media_index import CatalogError, MediaIndex
from controller.delivery_offers import (
    DeliveryOffer,
    OfferEvidence,
    OfferEvidenceKind,
    OfferGrant,
    OfferReadiness,
    OfferRequest,
    select_delivery_offer,
)


NOW = datetime(2026, 12, 12, 12, 0, tzinfo=timezone.utc)


def offer(identity, scope, readiness, width, height, **kwargs):
    observed_at = kwargs.pop("observed_at", NOW)
    readiness_evidence_at = kwargs.pop("readiness_evidence_at", NOW)
    activation_evidence_at = kwargs.pop("activation_evidence_at", NOW)
    activation_time_ms = kwargs.pop("activation_time_ms", None)
    edition_id = kwargs.pop("edition_id", "edition-1")
    return DeliveryOffer(
        offer_id=identity,
        work_id="work-1",
        edition_id=edition_id,
        rendition_id=f"rendition-{identity}",
        provider="jellyfin",
        provider_item_id=identity,
        principal_scope=scope,
        source_revision="revision-1",
        readiness=readiness,
        observed_at=observed_at,
        width=width,
        height=height,
        video_codec="h264",
        verified_readiness_evidence=(
            OfferEvidence(
                OfferEvidenceKind.destination_readback, "revision-1", readiness_evidence_at,
                "readback:copy-1", location_id="small-store",
            ) if readiness == OfferReadiness.ready else None
        ),
        activation_time_ms=activation_time_ms,
        activation_estimate_evidence=(
            OfferEvidence(
                OfferEvidenceKind.activation_estimate, "revision-1", activation_evidence_at,
                "activation:sample-1", location_id="bulk-store",
                estimate_ms=activation_time_ms,
            ) if readiness == OfferReadiness.activatable else None
        ),
        **kwargs,
    )


def grant(identity, scope="viewer-1", **kwargs):
    return OfferGrant(
        grant_id=f"grant-{identity}", offer_id=identity, principal_scope=scope,
        permissions=frozenset({"playback.read"}), **kwargs,
    )


def test_preferred_quality_can_select_activatable_rendition_with_bounded_wait():
    offers = [
        offer("small-ready", "viewer-1", OfferReadiness.ready, 1280, 720),
        offer("bulk-preferred", "viewer-1", OfferReadiness.activatable, 3840, 2160,
              activation_time_ms=300_000),
    ]
    request = OfferRequest(
        "work-1", "viewer-1", minimum_resolution=(1280, 720),
        preferred_resolution=(3840, 2160), allow_activation=True,
        maximum_activation_time_ms=300_000,
    )

    selection = select_delivery_offer(
        offers, [grant("small-ready"), grant("bulk-preferred")], request, at=NOW,
    )

    assert selection is not None
    assert selection.offer.offer_id == "bulk-preferred"
    assert selection.readiness == OfferReadiness.activatable
    assert selection.expected_wait_ms == 300_000


def test_ready_minimum_wins_when_activation_exceeds_user_wait_limit():
    offers = [
        offer("small-ready", "viewer-1", OfferReadiness.ready, 1280, 720),
        offer("bulk-preferred", "viewer-1", OfferReadiness.activatable, 3840, 2160,
              activation_time_ms=300_001),
    ]
    request = OfferRequest(
        "work-1", "viewer-1", minimum_resolution=(1280, 720),
        preferred_resolution=(3840, 2160), allow_activation=True,
        maximum_activation_time_ms=300_000,
    )

    selection = select_delivery_offer(
        offers, [grant("small-ready"), grant("bulk-preferred")], request, at=NOW,
    )

    assert selection is not None
    assert selection.offer.offer_id == "small-ready"
    assert selection.readiness == OfferReadiness.ready
    assert selection.expected_wait_ms == 0


def test_selector_does_not_disclose_an_offer_without_an_active_scoped_grant():
    bulk = offer("bulk", "viewer-1", OfferReadiness.ready, 3840, 2160)
    request = OfferRequest("work-1", "viewer-2", minimum_resolution=(1280, 720))
    grants = [
        grant("bulk", scope="viewer-1"),
        grant("bulk", scope="viewer-2", valid_until=NOW),
    ]

    assert select_delivery_offer([bulk], grants, request, at=NOW) is None


def test_selector_can_pin_one_edition_when_a_work_has_multiple_editions():
    theatrical = offer("theatrical", "viewer-1", OfferReadiness.ready, 1920, 1080)
    director_cut = offer(
        "director-cut", "viewer-1", OfferReadiness.ready, 1920, 1080,
        edition_id="edition-director-cut",
    )

    selection = select_delivery_offer(
        [theatrical, director_cut],
        [grant("theatrical"), grant("director-cut")],
        OfferRequest("work-1", "viewer-1", edition_id="edition-director-cut"),
        at=NOW,
    )

    assert selection is not None
    assert selection.offer.offer_id == "director-cut"


def test_selection_retains_a_deterministic_active_grant_id():
    ready = offer("small", "viewer-1", OfferReadiness.ready, 1280, 720)
    request = OfferRequest("work-1", "viewer-1")
    grants = [
        replace(grant("small"), grant_id="grant-z"),
        replace(grant("small"), grant_id="grant-a"),
    ]

    selection = select_delivery_offer([ready], grants, request, at=NOW)

    assert selection is not None
    assert selection.grant_id == "grant-a"


def test_stale_readiness_evidence_cannot_make_a_copy_ready():
    stale = offer(
        "small", "viewer-1", OfferReadiness.ready, 1280, 720,
        readiness_evidence_at=NOW - timedelta(minutes=10),
    )
    request = OfferRequest("work-1", "viewer-1", maximum_observation_age_ms=60_000)

    assert select_delivery_offer([stale], [grant("small")], request, at=NOW) is None


def test_stale_activation_estimate_cannot_admit_a_delayed_offer():
    stale = offer(
        "bulk", "viewer-1", OfferReadiness.activatable, 3840, 2160,
        activation_time_ms=60_000, activation_evidence_at=NOW - timedelta(minutes=10),
    )
    request = OfferRequest(
        "work-1", "viewer-1", preferred_resolution=(3840, 2160),
        allow_activation=True, maximum_activation_time_ms=120_000,
        maximum_observation_age_ms=60_000,
    )

    assert select_delivery_offer([stale], [grant("bulk")], request, at=NOW) is None


def test_offer_evidence_must_match_the_current_source_revision():
    ready = offer("small", "viewer-1", OfferReadiness.ready, 1280, 720)
    stale_evidence = replace(
        ready.verified_readiness_evidence, source_revision="older-revision",
    )

    with pytest.raises(ValueError, match="current source revision"):
        replace(ready, verified_readiness_evidence=stale_evidence)


def test_required_audio_and_subtitle_tracks_filter_renditions():
    rendition = offer(
        "small", "viewer-1", OfferReadiness.ready, 1280, 720,
        audio_track_ids=("en-stereo",), subtitle_track_ids=("en-forced",),
    )
    request = OfferRequest(
        "work-1", "viewer-1", minimum_resolution=(1280, 720),
        required_audio_track_ids=frozenset({"en-surround"}),
        required_subtitle_track_ids=frozenset({"en-forced"}),
    )

    assert select_delivery_offer([rendition], [grant("small")], request, at=NOW) is None


def test_media_index_persists_scoped_offers_and_terminal_grant_revocation(tmp_path):
    path = tmp_path / "catalog.db"
    index = MediaIndex(path)
    ready = offer("small-ready", "viewer-1", OfferReadiness.ready, 1280, 720)
    activatable = offer(
        "bulk-preferred", "viewer-1", OfferReadiness.activatable, 3840, 2160,
        activation_time_ms=300_000,
    )
    assert index.put_delivery_offer(ready)
    assert index.put_delivery_offer(activatable)
    index.put_offer_grant(grant("small-ready"))
    index.put_offer_grant(grant("bulk-preferred"))
    request = OfferRequest(
        "work-1", "viewer-1", minimum_resolution=(1280, 720),
        preferred_resolution=(3840, 2160), allow_activation=True,
        maximum_activation_time_ms=300_000,
    )

    reopened = MediaIndex(path)
    selected = reopened.select_delivery_offer(request, at=NOW)
    assert selected is not None and selected.offer.offer_id == "bulk-preferred"
    other_scope = replace(request, principal_scope="viewer-2")
    assert reopened.select_delivery_offer(other_scope, at=NOW) is None
    assert reopened.revoke_offer_grant("viewer-1", "grant-bulk-preferred", at=NOW)
    assert not reopened.revoke_offer_grant("viewer-1", "grant-bulk-preferred", at=NOW)
    selected_after_revocation = reopened.select_delivery_offer(request, at=NOW)
    assert selected_after_revocation is not None
    assert selected_after_revocation.offer.offer_id == "small-ready"

    old_time = NOW - timedelta(seconds=1)
    old_readiness = replace(
        ready.verified_readiness_evidence,
        source_revision="old-revision", observed_at=old_time,
    )
    older = replace(
        ready, source_revision="old-revision", observed_at=old_time,
        verified_readiness_evidence=old_readiness,
    )
    assert not reopened.put_delivery_offer(older)
    assert reopened.select_delivery_offer(request, at=NOW).offer.offer_id == "small-ready"


def test_media_index_rejects_grant_for_missing_or_other_scope_offer(tmp_path):
    index = MediaIndex(tmp_path / "catalog.db")
    with pytest.raises(CatalogError, match="scoped offer is unavailable"):
        index.put_offer_grant(grant("missing"))

    index.put_delivery_offer(offer("small", "viewer-1", OfferReadiness.ready, 1280, 720))
    with pytest.raises(CatalogError, match="scoped offer is unavailable"):
        index.put_offer_grant(grant("small", scope="viewer-2"))


def test_boundary_offerrequest_maximum_activation_time_ms():
    value = OfferRequest(work_id='work-1', principal_scope='viewer-1', maximum_activation_time_ms=0)
    assert value.maximum_activation_time_ms == 0
    with pytest.raises(ValueError):
        OfferRequest(work_id='work-1', principal_scope='viewer-1', maximum_activation_time_ms=-1)


def test_boundary_offerrequest_maximum_observation_age_ms():
    value = OfferRequest(work_id='work-1', principal_scope='viewer-1', maximum_observation_age_ms=1)
    assert value.maximum_observation_age_ms == 1
    with pytest.raises(ValueError):
        OfferRequest(work_id='work-1', principal_scope='viewer-1', maximum_observation_age_ms=0)
