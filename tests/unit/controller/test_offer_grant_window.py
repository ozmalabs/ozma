from dataclasses import replace
from datetime import datetime, timedelta, timezone

import pytest

from controller.delivery_offers import (
    DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness,
)


def test_offer_grant_requires_nonempty_validity_window_and_exclusive_expiry():
    now = datetime(2026, 12, 18, tzinfo=timezone.utc)
    grant = OfferGrant(
        grant_id="grant:one", offer_id="offer:one", principal_scope="viewer:one",
        permissions=frozenset({"playback.read"}), valid_from=now,
        valid_until=now + timedelta(seconds=10),
    )
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback, source_revision="r1",
        observed_at=now, reference="readback:one", provider_item_id="item:one",
        content_sha256="a" * 64, destination_path_sha256="b" * 64,
    )
    offer = DeliveryOffer(
        offer_id="offer:one", work_id="work:one", edition_id="edition:one",
        rendition_id="rendition:one", provider="jellyfin", provider_item_id="item:one",
        principal_scope="viewer:one", source_revision="r1", readiness=OfferReadiness.ready,
        observed_at=now, width=1280, height=720, video_codec="h264",
        verified_readiness_evidence=evidence,
    )
    assert grant.allows_playback(
        offer, "viewer:one", grant.valid_until - timedelta(microseconds=1),
    )
    assert not grant.allows_playback(offer, "viewer:one", grant.valid_until)

    with pytest.raises(ValueError, match="positive duration"):
        replace(grant, valid_until=now)
    with pytest.raises(ValueError, match="positive duration"):
        replace(grant, valid_until=now - timedelta(seconds=1))
