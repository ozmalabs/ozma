# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Evidence-based admission of an offline media optimization candidate."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime, timezone
from enum import StrEnum
import hashlib
import json
import math
from pathlib import Path, PurePosixPath
import re
import stat


class OptimizationDisposition(StrEnum):
    accepted = "accepted"
    skipped = "skipped"
    rejected = "rejected"


class OptimizationJobState(StrEnum):
    planned = "planned"
    running = "running"
    qualified = "qualified"
    published = "published"
    skipped = "skipped"
    rejected = "rejected"
    failed = "failed"
    cancelled = "cancelled"


@dataclass(frozen=True)
class OptimizationPolicy:
    """Viewer-scoped, durable input and resource policy for offline encodes."""

    policy_id: str
    principal_scope: str
    staging_root: Path
    destination_root: Path
    allowed_source_roots: tuple[Path, ...]
    capacity_bytes: int
    minimum_free_bytes: int = 64 * 1024 * 1024
    source_video_codec: str = "h264"
    source_width: int = 1920
    source_height: int = 1080
    target_video_codec: str = "av1"
    minimum_savings_fraction: float = 0.25
    minimum_mean_vmaf: float = 95.0
    max_jobs_per_run: int = 10
    enabled: bool = True

    def __post_init__(self) -> None:
        if not re.fullmatch(r"[A-Za-z0-9._-]{1,128}", self.policy_id) or self.policy_id in {".", ".."}:
            raise ValueError("Optimization policy ID is invalid.")
        if not self.principal_scope.strip():
            raise ValueError("Optimization policy requires an exact viewer scope.")
        roots = (self.staging_root, self.destination_root, *self.allowed_source_roots)
        if not self.allowed_source_roots or any(not path.is_absolute() for path in roots):
            raise ValueError("Optimization policy roots must be absolute and include source roots.")
        if self.capacity_bytes <= 0 or not 0 <= self.minimum_free_bytes < self.capacity_bytes:
            raise ValueError("Optimization capacity and free-space reserve are invalid.")
        if self.source_video_codec.casefold() != "h264" or self.target_video_codec.casefold() != "av1":
            raise ValueError("This optimization profile supports H.264-to-AV1 only.")
        if self.source_width != 1920 or self.source_height != 1080:
            raise ValueError("This optimization profile supports 1920x1080 inputs only.")
        if not 0 <= self.minimum_savings_fraction < 1 or not math.isfinite(self.minimum_savings_fraction):
            raise ValueError("Optimization savings threshold is invalid.")
        if not 0 <= self.minimum_mean_vmaf <= 100 or not math.isfinite(self.minimum_mean_vmaf):
            raise ValueError("Optimization VMAF threshold is invalid.")
        if not 1 <= self.max_jobs_per_run <= 100:
            raise ValueError("Optimization policy batch must contain 1 to 100 jobs.")

    def to_dict(self) -> dict[str, object]:
        return {
            "policy_id": self.policy_id, "principal_scope": self.principal_scope,
            "staging_root": str(self.staging_root), "destination_root": str(self.destination_root),
            "allowed_source_roots": [str(path) for path in self.allowed_source_roots],
            "capacity_bytes": self.capacity_bytes, "minimum_free_bytes": self.minimum_free_bytes,
            "source_video_codec": self.source_video_codec, "source_width": self.source_width,
            "source_height": self.source_height, "target_video_codec": self.target_video_codec,
            "minimum_savings_fraction": self.minimum_savings_fraction,
            "minimum_mean_vmaf": self.minimum_mean_vmaf,
            "max_jobs_per_run": self.max_jobs_per_run, "enabled": self.enabled,
        }

    @classmethod
    def from_dict(cls, payload: dict[str, object]) -> "OptimizationPolicy":
        data = dict(payload)
        for name in ("staging_root", "destination_root"):
            data[name] = Path(str(data[name]))
        data["allowed_source_roots"] = tuple(Path(str(path)) for path in data["allowed_source_roots"])
        return cls(**data)


@dataclass(frozen=True)
class OptimizationJob:
    """Durable identity and checkpoints for one policy-scoped rendition job."""

    job_id: str
    idempotency_key: str
    principal_scope: str
    work_id: str
    policy_id: str
    policy_revision: str
    source_revision: str
    source_path: Path
    source_sha256: str
    expected_size_bytes: int
    max_output_bytes: int
    staging_root: Path
    destination_root: Path
    relative_destination: str
    source_offer_id: str | None = None
    source_grant_id: str | None = None
    target_video_codec: str = "av1"
    minimum_savings_fraction: float = 0.25
    minimum_mean_vmaf: float = 95.0
    minimum_free_bytes: int = 64 * 1024 * 1024
    state: OptimizationJobState = OptimizationJobState.planned
    attempts: int = 0
    cancel_requested: bool = False
    assessment: dict[str, object] | None = None
    candidate_sha256: str | None = None
    error: str | None = None
    created_at: datetime | None = None
    updated_at: datetime | None = None

    def __post_init__(self) -> None:
        if (
            not re.fullmatch(r"[0-9a-f]{32}", self.job_id)
            or not re.fullmatch(r"[0-9a-f]{64}", self.idempotency_key)
            or self.job_id != self.idempotency_key[:32]
        ):
            raise ValueError("Optimization job identity is invalid.")
        if not all(value.strip() for value in (
            self.principal_scope, self.work_id, self.policy_id,
            self.policy_revision, self.source_revision,
        )):
            raise ValueError("Optimization job requires scope, work, policy, and source revision.")
        if (self.source_offer_id is None) != (self.source_grant_id is None):
            raise ValueError("Optimization source offer and grant must be bound together.")
        if self.source_offer_id is not None and not all((
            self.source_offer_id.strip(), self.source_grant_id.strip(),  # type: ignore[union-attr]
        )):
            raise ValueError("Optimization source offer and grant IDs cannot be empty.")
        if not re.fullmatch(r"[0-9a-f]{64}", self.source_sha256):
            raise ValueError("Optimization source hash is invalid.")
        if self.candidate_sha256 is not None and not re.fullmatch(r"[0-9a-f]{64}", self.candidate_sha256):
            raise ValueError("Optimization candidate hash is invalid.")
        if (
            self.expected_size_bytes <= 0 or not 0 < self.max_output_bytes < self.expected_size_bytes
            or self.minimum_free_bytes < 0 or self.attempts < 0
        ):
            raise ValueError("Optimization source size or attempt count is invalid.")
        if not self.source_path.is_absolute() or not self.staging_root.is_absolute() or not self.destination_root.is_absolute():
            raise ValueError("Optimization job paths must be absolute.")
        relative = PurePosixPath(self.relative_destination)
        if (
            not self.relative_destination or relative.is_absolute()
            or relative.as_posix() != self.relative_destination
            or "\\" in self.relative_destination
            or any(part in {"", ".", ".."} for part in relative.parts)
        ):
            raise ValueError("Optimization destination must be normalized and traversal-free.")
        if not self.target_video_codec.strip():
            raise ValueError("Optimization target codec is required.")
        if not math.isfinite(self.minimum_savings_fraction) or not 0 <= self.minimum_savings_fraction < 1:
            raise ValueError("Optimization savings threshold is invalid.")
        if not math.isfinite(self.minimum_mean_vmaf) or not 0 <= self.minimum_mean_vmaf <= 100:
            raise ValueError("Optimization VMAF threshold is invalid.")
        if self.state == OptimizationJobState.qualified and (
            self.assessment is None or self.candidate_sha256 is None
        ):
            raise ValueError("A qualified optimization job requires assessment and candidate hash.")
        if self.state == OptimizationJobState.published and self.candidate_sha256 is None:
            raise ValueError("A published optimization job requires its candidate hash.")
        for timestamp in (self.created_at, self.updated_at):
            if timestamp is not None and (timestamp.tzinfo is None or timestamp.utcoffset() is None):
                raise ValueError("Optimization job timestamps must be timezone-aware.")

    def to_dict(self) -> dict[str, object]:
        return {
            "job_id": self.job_id, "idempotency_key": self.idempotency_key,
            "principal_scope": self.principal_scope, "work_id": self.work_id,
            "policy_id": self.policy_id, "policy_revision": self.policy_revision,
            "source_revision": self.source_revision, "source_path": str(self.source_path),
            "source_sha256": self.source_sha256, "expected_size_bytes": self.expected_size_bytes,
            "max_output_bytes": self.max_output_bytes,
            "staging_root": str(self.staging_root), "destination_root": str(self.destination_root),
            "relative_destination": self.relative_destination,
            "source_offer_id": self.source_offer_id, "source_grant_id": self.source_grant_id,
            "target_video_codec": self.target_video_codec,
            "minimum_savings_fraction": self.minimum_savings_fraction,
            "minimum_mean_vmaf": self.minimum_mean_vmaf,
            "minimum_free_bytes": self.minimum_free_bytes, "state": self.state.value,
            "attempts": self.attempts, "cancel_requested": self.cancel_requested,
            "assessment": self.assessment,
            "candidate_sha256": self.candidate_sha256, "error": self.error,
            "created_at": self.created_at.isoformat() if self.created_at else None,
            "updated_at": self.updated_at.isoformat() if self.updated_at else None,
        }

    @classmethod
    def from_dict(cls, payload: dict[str, object]) -> "OptimizationJob":
        data = dict(payload)
        for name in ("source_path", "staging_root", "destination_root"):
            data[name] = Path(str(data[name]))
        data["state"] = OptimizationJobState(data["state"])
        for name in ("created_at", "updated_at"):
            if data.get(name) is not None:
                data[name] = datetime.fromisoformat(str(data[name]))
        return cls(**data)


def new_optimization_job(
    *, principal_scope: str, work_id: str, policy_id: str, policy_revision: str,
    source_revision: str, source_path: str | Path, source_sha256: str,
    staging_root: str | Path, destination_root: str | Path, relative_destination: str,
    target_video_codec: str = "av1", minimum_savings_fraction: float = 0.25,
    minimum_mean_vmaf: float = 95.0, minimum_free_bytes: int = 64 * 1024 * 1024,
    source_offer_id: str | None = None, source_grant_id: str | None = None,
    now: datetime | None = None,
) -> OptimizationJob:
    """Create a deterministic job key from source revision, policy and target."""
    source, staging, destination = Path(source_path), Path(staging_root), Path(destination_root)
    if not all(value.strip() for value in (
        principal_scope, work_id, policy_id, policy_revision, source_revision,
    )):
        raise ValueError("Optimization job identity fields are required.")
    if not re.fullmatch(r"[0-9a-fA-F]{64}", source_sha256):
        raise ValueError("Optimization source hash must be SHA-256.")
    try:
        info = source.lstat()
    except OSError as exc:
        raise ValueError("Optimization source must exist before a job is planned.") from exc
    if not stat.S_ISREG(info.st_mode) or info.st_size <= 0:
        raise ValueError("Optimization source must be a non-empty regular file.")
    identity = {
        "principal_scope": principal_scope, "work_id": work_id,
        "policy_id": policy_id, "policy_revision": policy_revision,
        "source_revision": source_revision, "source_sha256": source_sha256.casefold(),
        "target_video_codec": target_video_codec.casefold(),
        "destination_root": str(destination), "relative_destination": relative_destination,
        "minimum_savings_fraction": minimum_savings_fraction,
        "minimum_mean_vmaf": minimum_mean_vmaf,
        "minimum_free_bytes": minimum_free_bytes,
    }
    if source_offer_id is not None:
        identity["source_offer_id"] = source_offer_id
        identity["source_grant_id"] = source_grant_id
    key = hashlib.sha256(json.dumps(identity, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    timestamp = now or datetime.now(timezone.utc)
    if timestamp.tzinfo is None or timestamp.utcoffset() is None:
        raise ValueError("Optimization job time must include a timezone.")
    return OptimizationJob(
        job_id=key[:32], idempotency_key=key, principal_scope=principal_scope,
        work_id=work_id, policy_id=policy_id, policy_revision=policy_revision,
        source_revision=source_revision, source_path=source,
        source_sha256=source_sha256.casefold(), expected_size_bytes=info.st_size,
        max_output_bytes=int(info.st_size * (1 - minimum_savings_fraction)),
        staging_root=staging, destination_root=destination,
        relative_destination=relative_destination, target_video_codec=target_video_codec,
        source_offer_id=source_offer_id, source_grant_id=source_grant_id,
        minimum_savings_fraction=minimum_savings_fraction,
        minimum_mean_vmaf=minimum_mean_vmaf, minimum_free_bytes=minimum_free_bytes,
        created_at=timestamp.astimezone(timezone.utc), updated_at=timestamp.astimezone(timezone.utc),
    )


@dataclass(frozen=True)
class TrackSignature:
    """Properties that an optimization policy requires a track to preserve."""

    codec: str
    language: str = ""
    role: str = ""
    channels: int | None = None
    sample_rate: int | None = None
    forced: bool = False
    hearing_impaired: bool = False


@dataclass(frozen=True)
class MediaSignature:
    """Measured file and playback properties used by the optimizer gate."""

    size_bytes: int
    video_codec: str
    width: int
    height: int
    pixel_format: str
    color_primaries: str
    transfer_characteristics: str
    matrix_coefficients: str
    color_range: str
    frame_rate: str
    duration_seconds: float | None = None
    audio_tracks: tuple[TrackSignature, ...] = ()
    subtitle_tracks: tuple[TrackSignature, ...] = ()
    chapter_fingerprint: str = ""


@dataclass(frozen=True)
class OptimizationAssessment:
    disposition: OptimizationDisposition
    size_savings_fraction: float
    mean_vmaf: float | None
    reasons: tuple[str, ...] = ()

    def to_dict(self) -> dict[str, object]:
        return {
            "disposition": self.disposition.value,
            "size_savings_fraction": self.size_savings_fraction,
            "mean_vmaf": self.mean_vmaf,
            "reasons": list(self.reasons),
        }


def assess_optimization_candidate(
    source: MediaSignature,
    candidate: MediaSignature,
    *,
    mean_vmaf: float | None,
    target_video_codec: str = "av1",
    minimum_savings_fraction: float = 0.25,
    minimum_mean_vmaf: float = 95.0,
) -> OptimizationAssessment:
    """Admit only a conforming and beneficial derived rendition.

    This is a pure quality/format gate. Callers must still stage and publish
    accepted candidates atomically and retain originals under source policy.
    """
    if not math.isfinite(minimum_savings_fraction) or not 0 <= minimum_savings_fraction < 1:
        raise ValueError("Minimum size savings must be finite and below one.")
    if not math.isfinite(minimum_mean_vmaf) or not 0 <= minimum_mean_vmaf <= 100:
        raise ValueError("Minimum mean VMAF must be between zero and one hundred.")

    saving = (
        (source.size_bytes - candidate.size_bytes) / source.size_bytes
        if source.size_bytes > 0 else 0.0
    )
    if source.video_codec.casefold() == target_video_codec.casefold():
        return OptimizationAssessment(
            OptimizationDisposition.skipped, saving, mean_vmaf,
            ("source_already_uses_target_codec",),
        )

    reasons: list[str] = []
    if source.size_bytes <= 0 or candidate.size_bytes <= 0:
        reasons.append("invalid_file_size")
    if source.video_codec.casefold() != "h264":
        reasons.append("source_video_codec_not_h264")
    if candidate.video_codec.casefold() != target_video_codec.casefold():
        reasons.append("candidate_video_codec_mismatch")
    if (source.width, source.height) != (1920, 1080):
        reasons.append("source_geometry_not_1080p")
    if (candidate.width, candidate.height) != (source.width, source.height):
        reasons.append("candidate_geometry_changed")
    if source.pixel_format != "yuv420p" or candidate.pixel_format != source.pixel_format:
        reasons.append("pixel_format_not_preserved")
    if (
        source.color_primaries != "bt709"
        or source.transfer_characteristics != "bt709"
        or source.matrix_coefficients != "bt709"
        or source.color_range != "tv"
    ):
        reasons.append("source_is_not_explicit_bt709_sdr")
    if (
        candidate.color_primaries != source.color_primaries
        or candidate.transfer_characteristics != source.transfer_characteristics
        or candidate.matrix_coefficients != source.matrix_coefficients
        or candidate.color_range != source.color_range
    ):
        reasons.append("color_properties_changed")
    if candidate.frame_rate != source.frame_rate:
        reasons.append("frame_rate_changed")
    if (
        source.duration_seconds is None or candidate.duration_seconds is None
        or not math.isfinite(source.duration_seconds)
        or not math.isfinite(candidate.duration_seconds)
        or source.duration_seconds <= 0 or candidate.duration_seconds <= 0
    ):
        reasons.append("duration_unavailable")
    elif abs(candidate.duration_seconds - source.duration_seconds) > 0.05:
        reasons.append("duration_changed")
    if candidate.audio_tracks != source.audio_tracks:
        reasons.append("audio_tracks_changed")
    if candidate.subtitle_tracks != source.subtitle_tracks:
        reasons.append("subtitle_tracks_changed")
    if candidate.chapter_fingerprint != source.chapter_fingerprint:
        reasons.append("chapters_changed")
    if saving < minimum_savings_fraction:
        reasons.append("minimum_size_savings_not_met")
    if mean_vmaf is None or not math.isfinite(mean_vmaf) or not 0 <= mean_vmaf <= 100:
        reasons.append("mean_vmaf_unavailable")
    elif mean_vmaf < minimum_mean_vmaf:
        reasons.append("minimum_mean_vmaf_not_met")

    return OptimizationAssessment(
        OptimizationDisposition.rejected if reasons else OptimizationDisposition.accepted,
        saving,
        mean_vmaf,
        tuple(reasons),
    )
