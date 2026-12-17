# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Durable one-tuner reservation records for scheduled media workflows."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
from enum import StrEnum
import re


class TunerReservationState(StrEnum):
    scheduled = "scheduled"
    conflict = "conflict"
    recording = "recording"
    completed = "completed"
    missed = "missed"
    cancelled = "cancelled"


@dataclass(frozen=True)
class TunerRecordingReservation:
    """One immutable channel/time request with an observable scheduling result."""

    reservation_id: str
    principal_scope: str
    workflow_job_id: str
    tuner_id: str
    channel_id: str
    start_utc: datetime
    end_utc: datetime
    state: TunerReservationState
    conflict_count: int
    revision: int
    guide_revision: str | None = None
    retention_until: datetime | None = None
    created_at: datetime | None = None
    updated_at: datetime | None = None

    def __post_init__(self) -> None:
        if not re.fullmatch(r"[0-9a-f]{32}", self.reservation_id):
            raise ValueError("Tuner reservation ID is invalid.")
        if not re.fullmatch(r"[0-9a-f]{32}", self.workflow_job_id):
            raise ValueError("Tuner reservation workflow job ID is invalid.")
        if not self.principal_scope.strip() or not self.tuner_id.strip() or not self.channel_id.strip():
            raise ValueError("Tuner reservation scope, device and channel are required.")
        if not isinstance(self.state, TunerReservationState):
            raise ValueError("Tuner reservation state is invalid.")
        times = (self.start_utc, self.end_utc)
        if any(value.tzinfo is None or value.utcoffset() is None for value in times):
            raise ValueError("Tuner reservation times must include a timezone.")
        if self.start_utc >= self.end_utc:
            raise ValueError("Tuner reservation end must follow its start.")
        if self.conflict_count < 0 or self.revision < 0:
            raise ValueError("Tuner reservation conflict count or revision is invalid.")
        for value in (self.retention_until, self.created_at, self.updated_at):
            if value is not None and (value.tzinfo is None or value.utcoffset() is None):
                raise ValueError("Tuner reservation timestamps must include a timezone.")
        if self.retention_until is not None and self.retention_until <= self.end_utc:
            raise ValueError("Tuner recording retention must follow its scheduled end.")
        if self.guide_revision is not None and (not self.guide_revision.strip() or len(self.guide_revision) > 128):
            raise ValueError("Tuner guide revision must be bounded and non-empty.")

    def retention_is_due(self, *, at: datetime) -> bool:
        if at.tzinfo is None or at.utcoffset() is None:
            raise ValueError("Retention check time must include a timezone.")
        return (
            self.state == TunerReservationState.completed
            and self.retention_until is not None
            and self.retention_until <= at
        )

    def to_dict(self) -> dict[str, object]:
        return {
            "reservation_id": self.reservation_id,
            "principal_scope": self.principal_scope,
            "workflow_job_id": self.workflow_job_id,
            "tuner_id": self.tuner_id,
            "channel_id": self.channel_id,
            "start_utc": self.start_utc.isoformat(),
            "end_utc": self.end_utc.isoformat(),
            "state": self.state.value,
            "conflict_count": self.conflict_count,
            "revision": self.revision,
            "guide_revision": self.guide_revision,
            "retention_until": self.retention_until.isoformat() if self.retention_until else None,
            "created_at": self.created_at.isoformat() if self.created_at else None,
            "updated_at": self.updated_at.isoformat() if self.updated_at else None,
        }

    @classmethod
    def from_dict(cls, value: dict[str, object]) -> "TunerRecordingReservation":
        data = dict(value)
        data["state"] = TunerReservationState(data["state"])
        for name in ("start_utc", "end_utc", "retention_until", "created_at", "updated_at"):
            if data.get(name) is not None:
                data[name] = datetime.fromisoformat(str(data[name]))
        return cls(**data)
