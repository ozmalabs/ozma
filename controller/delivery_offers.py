# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Grant-aware selection across ready and activatable media renditions.

This module plans from observations only. It never wakes a source, copies
bytes, refreshes grants, or upgrades a playing session.
"""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from enum import StrEnum
import re
from typing import Iterable


class OfferReadiness(StrEnum):
    ready = "ready"
    activatable = "activatable"
    starting = "starting"
    unavailable = "unavailable"
    unknown = "unknown"


class OfferEvidenceKind(StrEnum):
    provider_playback_info = "provider_playback_info"
    destination_readback = "destination_readback"
    receiver_observed = "receiver_observed"
    activation_estimate = "activation_estimate"


@dataclass(frozen=True)
class OfferEvidence:
    kind: OfferEvidenceKind
    source_revision: str
    observed_at: datetime
    reference: str
    location_id: str | None = None
    estimate_ms: int | None = None
    provider_item_id: str | None = None
    content_sha256: str | None = None
    destination_path_sha256: str | None = None
    video_codec: str | None = None
    width: int | None = None
    height: int | None = None

    def __post_init__(self) -> None:
        if not self.source_revision.strip() or not self.reference.strip():
            raise ValueError("Offer evidence requires a source revision and reference.")
        if self.observed_at.tzinfo is None or self.observed_at.utcoffset() is None:
            raise ValueError("Offer evidence timestamps must be timezone-aware.")
        if self.kind == OfferEvidenceKind.activation_estimate:
            if self.estimate_ms is None or self.estimate_ms < 0:
                raise ValueError("Activation evidence requires a non-negative estimate.")
        elif self.estimate_ms is not None:
            raise ValueError("Only activation evidence may declare an estimate.")
        if self.provider_item_id is not None and not self.provider_item_id.strip():
            raise ValueError("Offer evidence provider item ID cannot be empty.")
        for digest in (self.content_sha256, self.destination_path_sha256):
            if digest is not None and not re.fullmatch(r"[0-9a-f]{64}", digest):
                raise ValueError("Offer evidence hashes must be lowercase SHA-256 digests.")
        video_fields = (self.video_codec, self.width, self.height)
        if any(value is not None for value in video_fields) and (
            not self.video_codec or self.width is None or self.height is None
            or self.width <= 0 or self.height <= 0
        ):
            raise ValueError("Offer evidence video facts must include codec and positive dimensions.")

    def to_dict(self) -> dict[str, object]:
        return {
            "kind": self.kind.value,
            "source_revision": self.source_revision,
            "observed_at": self.observed_at.isoformat(),
            "reference": self.reference,
            "location_id": self.location_id,
            "estimate_ms": self.estimate_ms,
            "provider_item_id": self.provider_item_id,
            "content_sha256": self.content_sha256,
            "destination_path_sha256": self.destination_path_sha256,
            "video_codec": self.video_codec,
            "width": self.width,
            "height": self.height,
        }

    @classmethod
    def from_dict(cls, payload: dict[str, object]) -> OfferEvidence:
        data = dict(payload)
        data["kind"] = OfferEvidenceKind(data["kind"])
        data["observed_at"] = datetime.fromisoformat(str(data["observed_at"]))
        return cls(**data)


@dataclass(frozen=True)
class DeliveryOffer:
    offer_id: str
    work_id: str
    edition_id: str
    rendition_id: str
    provider: str
    provider_item_id: str
    principal_scope: str
    source_revision: str
    readiness: OfferReadiness
    observed_at: datetime
    width: int
    height: int
    video_codec: str
    audio_track_ids: tuple[str, ...] = ()
    subtitle_track_ids: tuple[str, ...] = ()
    verified_readiness_evidence: OfferEvidence | None = None
    activation_time_ms: int | None = None
    activation_estimate_evidence: OfferEvidence | None = None

    def __post_init__(self) -> None:
        if not all(value.strip() for value in (
            self.offer_id, self.work_id, self.edition_id, self.rendition_id,
            self.provider, self.provider_item_id, self.principal_scope,
            self.source_revision, self.video_codec,
        )):
            raise ValueError("Delivery offers require stable identity, scope, revision, and codec.")
        if self.observed_at.tzinfo is None or self.observed_at.utcoffset() is None:
            raise ValueError("Offer observations must use timezone-aware timestamps.")
        if self.width <= 0 or self.height <= 0:
            raise ValueError("Offer resolution must be positive.")
        if self.readiness == OfferReadiness.ready and self.verified_readiness_evidence is None:
            raise ValueError("A ready offer requires verified destination-readiness evidence.")
        if self.verified_readiness_evidence is not None:
            if (
                self.verified_readiness_evidence.kind == OfferEvidenceKind.activation_estimate
                or self.verified_readiness_evidence.source_revision != self.source_revision
            ):
                raise ValueError("Readiness evidence must prove the offer's current source revision.")
        if self.readiness == OfferReadiness.activatable:
            if (
                self.activation_time_ms is None or self.activation_time_ms < 0
                or self.activation_estimate_evidence is None
                or self.activation_estimate_evidence.kind != OfferEvidenceKind.activation_estimate
                or self.activation_estimate_evidence.source_revision != self.source_revision
                or self.activation_estimate_evidence.estimate_ms != self.activation_time_ms
            ):
                raise ValueError("An activatable offer requires a startup estimate and its evidence.")
        elif self.activation_time_ms is not None or self.activation_estimate_evidence is not None:
            raise ValueError("Startup estimates and evidence apply only to activatable offers.")

    def to_dict(self) -> dict[str, object]:
        return {
            "offer_id": self.offer_id,
            "work_id": self.work_id,
            "edition_id": self.edition_id,
            "rendition_id": self.rendition_id,
            "provider": self.provider,
            "provider_item_id": self.provider_item_id,
            "principal_scope": self.principal_scope,
            "source_revision": self.source_revision,
            "readiness": self.readiness.value,
            "observed_at": self.observed_at.isoformat(),
            "width": self.width,
            "height": self.height,
            "video_codec": self.video_codec,
            "audio_track_ids": list(self.audio_track_ids),
            "subtitle_track_ids": list(self.subtitle_track_ids),
            "verified_readiness_evidence": (
                self.verified_readiness_evidence.to_dict() if self.verified_readiness_evidence else None
            ),
            "activation_time_ms": self.activation_time_ms,
            "activation_estimate_evidence": (
                self.activation_estimate_evidence.to_dict() if self.activation_estimate_evidence else None
            ),
        }

    @classmethod
    def from_dict(cls, payload: dict[str, object]) -> DeliveryOffer:
        data = dict(payload)
        data["readiness"] = OfferReadiness(data["readiness"])
        data["observed_at"] = datetime.fromisoformat(str(data["observed_at"]))
        data["audio_track_ids"] = tuple(data.get("audio_track_ids") or ())
        data["subtitle_track_ids"] = tuple(data.get("subtitle_track_ids") or ())
        for name in ("verified_readiness_evidence", "activation_estimate_evidence"):
            if data.get(name) is not None:
                data[name] = OfferEvidence.from_dict(data[name])
        return cls(**data)


@dataclass(frozen=True)
class OfferGrant:
    grant_id: str
    offer_id: str
    principal_scope: str
    permissions: frozenset[str]
    valid_from: datetime | None = None
    valid_until: datetime | None = None
    revoked_at: datetime | None = None

    def __post_init__(self) -> None:
        if not self.grant_id.strip() or not self.offer_id.strip() or not self.principal_scope.strip():
            raise ValueError("Offer grants require an identity, offer, and principal scope.")
        for timestamp in (self.valid_from, self.valid_until, self.revoked_at):
            if timestamp is not None and (timestamp.tzinfo is None or timestamp.utcoffset() is None):
                raise ValueError("Grant timestamps must be timezone-aware.")
        if (
            self.valid_from is not None and self.valid_until is not None
            and self.valid_from >= self.valid_until
        ):
            raise ValueError("Grant validity window must have a positive duration.")

    def allows_playback(self, offer: DeliveryOffer, principal_scope: str, at: datetime) -> bool:
        return (
            self.offer_id == offer.offer_id
            and self.principal_scope == principal_scope == offer.principal_scope
            and "playback.read" in self.permissions
            and (self.valid_from is None or at >= self.valid_from)
            and (self.valid_until is None or at < self.valid_until)
            and (self.revoked_at is None or at < self.revoked_at)
        )

    def to_dict(self) -> dict[str, object]:
        return {
            "grant_id": self.grant_id,
            "offer_id": self.offer_id,
            "principal_scope": self.principal_scope,
            "permissions": sorted(self.permissions),
            "valid_from": self.valid_from.isoformat() if self.valid_from else None,
            "valid_until": self.valid_until.isoformat() if self.valid_until else None,
            "revoked_at": self.revoked_at.isoformat() if self.revoked_at else None,
        }

    @classmethod
    def from_dict(cls, payload: dict[str, object]) -> OfferGrant:
        data = dict(payload)
        data["permissions"] = frozenset(data["permissions"])
        for name in ("valid_from", "valid_until", "revoked_at"):
            if data.get(name) is not None:
                data[name] = datetime.fromisoformat(str(data[name]))
        return cls(**data)

@dataclass(frozen=True)
class OfferRequest:
    work_id: str
    principal_scope: str
    edition_id: str | None = None
    minimum_resolution: tuple[int, int] = (1, 1)
    preferred_resolution: tuple[int, int] | None = None
    required_audio_track_ids: frozenset[str] = frozenset()
    required_subtitle_track_ids: frozenset[str] = frozenset()
    allow_activation: bool = False
    maximum_activation_time_ms: int | None = None
    maximum_observation_age_ms: int = 300_000

    def __post_init__(self) -> None:
        if not self.work_id.strip() or not self.principal_scope.strip():
            raise ValueError("Offer requests require a work and principal scope.")
        if self.edition_id is not None and not self.edition_id.strip():
            raise ValueError("A requested edition identity cannot be empty.")
        for resolution in (self.minimum_resolution, self.preferred_resolution):
            if resolution is not None and (len(resolution) != 2 or min(resolution) <= 0):
                raise ValueError("Requested resolutions must contain positive width and height.")
        if self.maximum_activation_time_ms is not None and self.maximum_activation_time_ms < 0:
            raise ValueError("Maximum activation time cannot be negative.")
        if self.maximum_observation_age_ms <= 0:
            raise ValueError("Maximum observation age must be positive.")


@dataclass(frozen=True)
class OfferSelection:
    offer: DeliveryOffer
    readiness: OfferReadiness
    expected_wait_ms: int
    evidence_observed_at: datetime
    grant_id: str


def select_delivery_offer(
    offers: Iterable[DeliveryOffer],
    grants: Iterable[OfferGrant],
    request: OfferRequest,
    *,
    at: datetime | None = None,
) -> OfferSelection | None:
    """Select an authorized offer from fresh observations without causing effects.

    A preferred, activatable rendition can be returned ahead of a ready minimum
    rendition only when the request permits activation and its estimate fits
    the wait limit. The returned state stays ``activatable``; this function
    does not dispatch a wake or promise that the estimate will be met.
    """
    now = at or datetime.now(timezone.utc)
    if now.tzinfo is None or now.utcoffset() is None:
        raise ValueError("Offer selection time must be timezone-aware.")
    fresh_after = now - timedelta(milliseconds=request.maximum_observation_age_ms)
    grants_by_offer: dict[str, list[OfferGrant]] = {}
    for grant in grants:
        grants_by_offer.setdefault(grant.offer_id, []).append(grant)
    eligible: list[DeliveryOffer] = []
    for offer in offers:
        # Native source files are rehashed and path-checked by the delivery,
        # track-probe, and HLS paths. Their offer does not need a poller to
        # refresh metadata every five minutes; the scoped grant bounds access.
        native_source = offer.provider == "ozma-local"
        if (
            offer.work_id != request.work_id
            or offer.principal_scope != request.principal_scope
            or (request.edition_id is not None and offer.edition_id != request.edition_id)
            or (not native_source and offer.observed_at < fresh_after)
            or not _meets_resolution(offer, request.minimum_resolution)
            or not request.required_audio_track_ids <= set(offer.audio_track_ids)
            or not request.required_subtitle_track_ids <= set(offer.subtitle_track_ids)
        ):
            continue
        if not any(
            grant.allows_playback(offer, request.principal_scope, now)
            for grant in grants_by_offer.get(offer.offer_id, ())
        ):
            continue
        readiness_evidence = offer.verified_readiness_evidence
        activation_evidence = offer.activation_estimate_evidence
        if (
            offer.readiness == OfferReadiness.ready
            and readiness_evidence is not None
            and (native_source or readiness_evidence.observed_at >= fresh_after)
        ):
            eligible.append(offer)
        elif (
            offer.readiness == OfferReadiness.activatable
            and request.allow_activation
            and request.maximum_activation_time_ms is not None
            and offer.activation_time_ms is not None
            and offer.activation_time_ms <= request.maximum_activation_time_ms
            and activation_evidence is not None
            and activation_evidence.observed_at >= fresh_after
        ):
            eligible.append(offer)

    preferred = request.preferred_resolution
    ready = [offer for offer in eligible if offer.readiness == OfferReadiness.ready]
    ready_preferred = [offer for offer in ready if preferred is not None and _meets_resolution(offer, preferred)]
    if ready_preferred:
        selected = _best(ready_preferred)
        assert selected.verified_readiness_evidence is not None
        return _selection(selected, 0, selected.verified_readiness_evidence.observed_at,
                          grants_by_offer[selected.offer_id], request, now)
    activatable = [offer for offer in eligible if offer.readiness == OfferReadiness.activatable]
    activatable_preferred = [
        offer for offer in activatable
        if preferred is not None and _meets_resolution(offer, preferred)
    ]
    if activatable_preferred:
        selected = _best(activatable_preferred)
        assert selected.activation_estimate_evidence is not None
        return _selection(
            selected, selected.activation_time_ms or 0,
            selected.activation_estimate_evidence.observed_at,
            grants_by_offer[selected.offer_id], request, now,
        )
    if ready:
        selected = _best(ready)
        assert selected.verified_readiness_evidence is not None
        return _selection(selected, 0, selected.verified_readiness_evidence.observed_at,
                          grants_by_offer[selected.offer_id], request, now)
    if activatable:
        selected = _best(activatable)
        assert selected.activation_estimate_evidence is not None
        return _selection(
            selected, selected.activation_time_ms or 0,
            selected.activation_estimate_evidence.observed_at,
            grants_by_offer[selected.offer_id], request, now,
        )
    return None


def _meets_resolution(offer: DeliveryOffer, resolution: tuple[int, int]) -> bool:
    return offer.width >= resolution[0] and offer.height >= resolution[1]


def _best(offers: list[DeliveryOffer]) -> DeliveryOffer:
    return max(offers, key=lambda offer: (offer.width * offer.height, offer.width, offer.height, offer.offer_id))


def _selection(
    offer: DeliveryOffer,
    wait_ms: int,
    evidence_at: datetime,
    grants: list[OfferGrant],
    request: OfferRequest,
    now: datetime,
) -> OfferSelection:
    active = sorted(
        grant.grant_id for grant in grants
        if grant.allows_playback(offer, request.principal_scope, now)
    )
    if not active:
        raise RuntimeError("Eligible offer lost its active playback grant during selection.")
    return OfferSelection(offer, offer.readiness, wait_ms, evidence_at, active[0])


