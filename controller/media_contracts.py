# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Versioned, provider-neutral declarations for media adapter capabilities."""

from __future__ import annotations

from dataclasses import dataclass
from enum import StrEnum
import math
from numbers import Real
from typing import Any


MEDIA_CONTRACT_VERSION = 1


class CapabilityStatus(StrEnum):
    supported = "supported"
    limited = "limited"
    delegated = "delegated"
    unintegrated = "unintegrated"
    unsupported = "unsupported"


class UpdateMode(StrEnum):
    event = "event"
    cursor = "cursor"
    poll = "poll"
    request = "request"
    none = "none"


class EvidenceKind(StrEnum):
    repository = "repository"
    automated_test = "automated_test"
    deployment = "deployment"
    client_qualification = "client_qualification"


@dataclass(frozen=True)
class CapabilityEvidence:
    kind: EvidenceKind
    reference: str
    observed_at: str | None = None

    def __post_init__(self) -> None:
        if not self.reference.strip():
            raise ValueError("Capability evidence must have a reference.")

    def to_dict(self) -> dict[str, str]:
        data = {"kind": self.kind.value, "reference": self.reference}
        if self.observed_at is not None:
            data["observed_at"] = self.observed_at
        return data


@dataclass(frozen=True)
class ProviderCapability:
    """One operation profile, with its authority and evidence made explicit."""

    operation: str
    status: CapabilityStatus
    profile: str = "default"
    media_types: tuple[str, ...] = ()
    auth_scopes: tuple[str, ...] = ()
    state_authority: str | None = None
    update_mode: UpdateMode = UpdateMode.none
    poll_interval_seconds: float | None = None
    requests_per_minute: int | None = None
    typical_latency_ms: float | None = None
    limitations: tuple[str, ...] = ()
    evidence: tuple[CapabilityEvidence, ...] = ()

    def __post_init__(self) -> None:
        if not self.operation.strip() or not self.profile.strip():
            raise ValueError("Capability operation and profile are required.")
        for value in (self.poll_interval_seconds, self.typical_latency_ms):
            if value is None:
                continue
            try:
                finite = math.isfinite(value)
            except (OverflowError, TypeError, ValueError):
                finite = False
            if (
                isinstance(value, bool) or not isinstance(value, Real)
                or not finite or value < 0
            ):
                raise ValueError("Capability timing values must be finite non-negative numbers.")
        if self.requests_per_minute is not None and (
            not isinstance(self.requests_per_minute, int)
            or isinstance(self.requests_per_minute, bool)
            or self.requests_per_minute < 1
        ):
            raise ValueError("Request limits must be positive integers when specified.")
        if self.update_mode == UpdateMode.poll and self.poll_interval_seconds is None:
            raise ValueError("Polling capabilities must declare their poll interval.")
        if self.update_mode != UpdateMode.poll and self.poll_interval_seconds is not None:
            raise ValueError("Poll interval is only valid for polling capabilities.")

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {
            "operation": self.operation,
            "profile": self.profile,
            "status": self.status.value,
            "media_types": list(self.media_types),
            "auth_scopes": list(self.auth_scopes),
            "update_mode": self.update_mode.value,
            "limitations": list(self.limitations),
            "evidence": [item.to_dict() for item in self.evidence],
        }
        optional = {
            "state_authority": self.state_authority,
            "poll_interval_seconds": self.poll_interval_seconds,
            "requests_per_minute": self.requests_per_minute,
            "typical_latency_ms": self.typical_latency_ms,
        }
        result.update({key: value for key, value in optional.items() if value is not None})
        return result


@dataclass(frozen=True)
class ProviderContract:
    """A provider namespace and the versioned set of operation profiles."""

    provider: str
    revision: str
    capabilities: tuple[ProviderCapability, ...]
    contract_version: int = MEDIA_CONTRACT_VERSION

    def __post_init__(self) -> None:
        if not self.provider.strip() or not self.revision.strip():
            raise ValueError("Provider namespace and revision are required.")
        if self.contract_version != MEDIA_CONTRACT_VERSION:
            raise ValueError(f"Unsupported media contract version: {self.contract_version}")
        keys = [(item.operation, item.profile) for item in self.capabilities]
        if len(keys) != len(set(keys)):
            raise ValueError("A provider contract cannot repeat an operation profile.")

    def to_dict(self) -> dict[str, Any]:
        return {
            "contract_version": self.contract_version,
            "provider": self.provider,
            "revision": self.revision,
            "capabilities": [item.to_dict() for item in self.capabilities],
        }


def repository_baseline_contracts() -> tuple[ProviderContract, ...]:
    """Capability declarations evidenced by current adapter code.

    These are repository claims only. They deliberately contain no deployment
    or client-qualification evidence until a qualification report is linked.
    """
    def capability(
        operation: str,
        status: CapabilityStatus,
        reference: str,
        *,
        media_types: tuple[str, ...] = (),
        auth_scopes: tuple[str, ...] = (),
        state_authority: str | None = None,
        update_mode: UpdateMode = UpdateMode.request,
        poll_interval_seconds: float | None = None,
        limitations: tuple[str, ...] = (),
    ) -> ProviderCapability:
        return ProviderCapability(
            operation=operation,
            status=status,
            media_types=media_types,
            auth_scopes=auth_scopes,
            state_authority=state_authority,
            update_mode=update_mode,
            poll_interval_seconds=poll_interval_seconds,
            limitations=limitations,
            evidence=(CapabilityEvidence(EvidenceKind.repository, reference),),
        )

    return (
        ProviderContract("jellyfin", "repository-baseline-1", (
            capability("search", CapabilityStatus.supported, "controller/media_router.py:search_jellyfin",
                       media_types=("movie", "series", "episode"), auth_scopes=("catalog.read",)),
            capability("read_catalog", CapabilityStatus.supported, "controller/jellyfin_catalog.py:JellyfinCatalogAdapter",
                       media_types=("movie", "series", "episode"), auth_scopes=("catalog.read",),
                       state_authority="jellyfin", update_mode=UpdateMode.cursor,
                       limitations=("Read-only, viewer-scoped full and timestamp-filtered sync; live filter, cadence, production load, and two-centre offer qualification remain open.",)),
            capability("read_availability", CapabilityStatus.limited, "controller/voice_jellyfin.py:movie_available",
                       media_types=("movie",), auth_scopes=("availability.read",), state_authority="jellyfin",
                       limitations=("TMDB identity check for movie availability only.",)),
            capability("play", CapabilityStatus.delegated, "controller/voice_jellyfin.py:play_movie_result",
                       media_types=("movie",), auth_scopes=("playback.read", "stream.read"), state_authority="jellyfin",
                       limitations=("Playback delegated to Jellyfin; receiver is selected by the local adapter.",)),
        )),
        ProviderContract("seerr", "repository-baseline-1", (
            capability("search", CapabilityStatus.supported, "controller/voice_seerr.py:Seerr.find",
                       media_types=("movie",), auth_scopes=("catalog.read",)),
            capability("request", CapabilityStatus.supported, "controller/voice_seerr.py:Seerr.request",
                       media_types=("movie",), auth_scopes=("request.create",), state_authority="seerr",
                       limitations=("Confirmation and duplicate check are provided by the calling workflow.",)),
            capability("read_job", CapabilityStatus.limited, "controller/voice_seerr.py:Seerr.requested_movies",
                       media_types=("movie",), auth_scopes=("request.read",), state_authority="seerr",
                       limitations=("Bounded feed of regular-quality requests for one configured user.",)),
        )),
        ProviderContract("radarr", "repository-baseline-1", (
            capability("read_job", CapabilityStatus.limited, "controller/voice_seerr.py:download_status",
                       media_types=("movie",), auth_scopes=("queue.read",), state_authority="radarr",
                       limitations=("Optional queue observation; no queue row is not proof of no acquisition.",)),
        )),
        ProviderContract("kodi", "repository-baseline-1", (
            capability("play", CapabilityStatus.delegated, "controller/media_router.py:play",
                       media_types=("movie", "episode", "music"), auth_scopes=("player.control",), state_authority="kodi"),
            capability("control", CapabilityStatus.limited, "controller/media_router.py:_stop_playback",
                       media_types=("video", "audio"), auth_scopes=("player.control",), state_authority="kodi",
                       limitations=("Only operations implemented by the configured JSON-RPC adapter are available.",)),
            capability("observe_session", CapabilityStatus.limited, "controller/media_router.py:_wait_for_playback",
                       media_types=("video", "audio"), auth_scopes=("player.read",), state_authority="kodi",
                       limitations=("Active-player readback does not prove a rendered frame.",)),
        )),
        ProviderContract("plex", "repository-baseline-1", (
            capability("read_catalog", CapabilityStatus.unsupported, "controller/integrations/media.py:PlexClient.status",
                       auth_scopes=("catalog.read",), limitations=("Status method is a placeholder; no API call is implemented.",)),
        )),
        ProviderContract("ffmpeg", "repository-baseline-1", (
            capability("transcode", CapabilityStatus.limited,
                       "controller/routing/ffmpeg_provider.py:discover_ffmpeg_build",
                       media_types=("video", "audio"), auth_scopes=("local.execute",),
                       state_authority="selected FFmpeg build",
                       limitations=("Verified remux, video encode, audio encode, and narrow 8-bit SDR colorspace fixtures; no HDR transform, broad pixel-reference or perceptual quality qualification, tone mapping, subtitle rendering, hardware path, or live capacity reservation.",)),
        )),
    )
