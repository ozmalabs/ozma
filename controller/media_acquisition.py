# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Provider-neutral acquisition observations, separate from playback watches."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime, timezone
from enum import StrEnum


class AcquisitionState(StrEnum):
    submitting = "submitting"
    accepted = "accepted"
    queued = "queued"
    imported = "imported"
    playable = "playable"
    unknown = "unknown"
    rejected = "rejected"


@dataclass(frozen=True)
class AcquisitionRecord:
    acquisition_id: str
    idempotency_key: str
    principal_scope: str
    work_id: str
    provider: str
    state: AcquisitionState
    created_at: datetime
    updated_at: datetime
    provider_request_id: str | None = None
    evidence: str | None = None

    def __post_init__(self) -> None:
        if not all(value.strip() for value in (
            self.acquisition_id, self.idempotency_key, self.principal_scope,
            self.work_id, self.provider,
        )):
            raise ValueError("Acquisition records require stable identity, scope, work, and provider.")
        for value in (self.created_at, self.updated_at):
            if value.tzinfo is None or value.utcoffset() is None:
                raise ValueError("Acquisition timestamps must include a timezone.")
        if self.updated_at.astimezone(timezone.utc) < self.created_at.astimezone(timezone.utc):
            raise ValueError("Acquisition update time cannot predate its creation time.")
        if self.provider_request_id is not None and (
            not isinstance(self.provider_request_id, str)
            or not self.provider_request_id.strip()
            or len(self.provider_request_id) > 128
        ):
            raise ValueError("Provider request identity is invalid.")
        if self.evidence is not None and (
            not isinstance(self.evidence, str) or len(self.evidence) > 1000
        ):
            raise ValueError("Acquisition evidence exceeds the supported size.")

    def to_dict(self) -> dict[str, str | None]:
        return {
            "acquisition_id": self.acquisition_id,
            "idempotency_key": self.idempotency_key,
            "principal_scope": self.principal_scope,
            "work_id": self.work_id,
            "provider": self.provider,
            "state": self.state.value,
            "created_at": self.created_at.isoformat(),
            "updated_at": self.updated_at.isoformat(),
            "provider_request_id": self.provider_request_id,
            "evidence": self.evidence,
        }

    @classmethod
    def from_dict(cls, payload: dict[str, object]) -> AcquisitionRecord:
        data = dict(payload)
        data["state"] = AcquisitionState(data["state"])
        data["created_at"] = datetime.fromisoformat(str(data["created_at"]))
        data["updated_at"] = datetime.fromisoformat(str(data["updated_at"]))
        return cls(**data)
