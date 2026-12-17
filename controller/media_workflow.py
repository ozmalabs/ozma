# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Typed, least-authority definitions for media capture workflows.

Workflow definitions contain references to device/provider bindings and secret
handles, never credentials. Each step declares the scopes it needs; authority
is not inherited from earlier steps. Execution and durable job state are
implemented by the media workflow runtime.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone
from enum import StrEnum
import hashlib
import json
from math import isfinite
import re
from types import MappingProxyType
from typing import Any, Mapping
from urllib.parse import urlsplit


class MediaWorkflowError(ValueError):
    """A media workflow is malformed or exceeds its declared authority."""


class MediaWorkflowStepKind(StrEnum):
    capture = "capture"
    process = "process"
    index = "index"
    sharing = "sharing"
    serve = "serve"


class MediaCaptureKind(StrEnum):
    tuner_record = "tuner_record"
    provider_capture = "provider_capture"
    device_capture = "device_capture"


class MediaWorkflowJobState(StrEnum):
    planned = "planned"
    running = "running"
    partial = "partial"
    failed = "failed"
    cancelled = "cancelled"
    completed = "completed"


class MediaWorkflowStepState(StrEnum):
    running = "running"
    succeeded = "succeeded"
    partial = "partial"
    failed = "failed"
    cancelled = "cancelled"


@dataclass(frozen=True)
class MediaWorkflowArtifact:
    """A derived or captured asset with a content-addressed provenance edge."""

    artifact_id: str
    uri: str
    sha256: str
    size_bytes: int
    media_type: str
    source_binding_id: str
    source_revision: str
    parent_sha256s: tuple[str, ...] = ()
    created_at: datetime = field(default_factory=lambda: datetime.now(timezone.utc))

    def __post_init__(self) -> None:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}", self.artifact_id):
            raise MediaWorkflowError("Workflow artifact ID is invalid.")
        if not isinstance(self.uri, str) or not self.uri or len(self.uri) > 2048:
            raise MediaWorkflowError("Workflow artifact URI is invalid.")
        parsed_uri = urlsplit(self.uri)
        if (
            not parsed_uri.scheme or parsed_uri.username is not None or parsed_uri.password is not None
            or parsed_uri.query or parsed_uri.fragment
        ):
            raise MediaWorkflowError("Artifact URIs cannot embed credentials, query tokens, or fragments.")
        if not re.fullmatch(r"[0-9a-f]{64}", self.sha256):
            raise MediaWorkflowError("Workflow artifact SHA-256 is invalid.")
        if self.size_bytes < 0 or not self.media_type.strip() or not self.source_binding_id.strip() or not self.source_revision.strip():
            raise MediaWorkflowError("Workflow artifact size, media type and provenance are required.")
        object.__setattr__(self, "parent_sha256s", tuple(self.parent_sha256s))
        if any(not re.fullmatch(r"[0-9a-f]{64}", parent) for parent in self.parent_sha256s):
            raise MediaWorkflowError("Workflow artifact parent hash is invalid.")
        if self.created_at.tzinfo is None or self.created_at.utcoffset() is None:
            raise MediaWorkflowError("Workflow artifact timestamp must include a timezone.")

    def to_dict(self) -> dict[str, Any]:
        return {
            "artifact_id": self.artifact_id, "uri": self.uri, "sha256": self.sha256,
            "size_bytes": self.size_bytes, "media_type": self.media_type,
            "source_binding_id": self.source_binding_id, "source_revision": self.source_revision,
            "parent_sha256s": list(self.parent_sha256s), "created_at": self.created_at.isoformat(),
        }

    @classmethod
    def from_dict(cls, value: Mapping[str, Any]) -> "MediaWorkflowArtifact":
        data = dict(value)
        data["parent_sha256s"] = tuple(data.get("parent_sha256s", ()))
        data["created_at"] = datetime.fromisoformat(str(data["created_at"]))
        return cls(**data)


@dataclass(frozen=True)
class MediaWorkflowStepCheckpoint:
    """Persistable status, outputs, and evidence for one workflow operation."""

    step_id: str
    state: MediaWorkflowStepState
    attempt: int
    outputs: tuple[MediaWorkflowArtifact, ...] = ()
    evidence: Mapping[str, Any] = field(default_factory=dict)
    error: str | None = None
    updated_at: datetime = field(default_factory=lambda: datetime.now(timezone.utc))

    def __post_init__(self) -> None:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", self.step_id) or self.attempt < 1:
            raise MediaWorkflowError("Workflow checkpoint identity or attempt is invalid.")
        if not isinstance(self.state, MediaWorkflowStepState):
            raise MediaWorkflowError("Workflow checkpoint state is invalid.")
        if self.updated_at.tzinfo is None or self.updated_at.utcoffset() is None:
            raise MediaWorkflowError("Workflow checkpoint timestamp must include a timezone.")
        if self.state == MediaWorkflowStepState.succeeded and self.error:
            raise MediaWorkflowError("Successful workflow checkpoints cannot contain an error.")
        _reject_inline_credentials(self.evidence)
        object.__setattr__(self, "outputs", tuple(self.outputs))
        object.__setattr__(self, "evidence", _freeze_config(self.evidence))

    def to_dict(self) -> dict[str, Any]:
        return {
            "step_id": self.step_id, "state": self.state.value, "attempt": self.attempt,
            "outputs": [output.to_dict() for output in self.outputs],
            "evidence": _thaw_config(self.evidence), "error": self.error,
            "updated_at": self.updated_at.isoformat(),
        }

    @classmethod
    def from_dict(cls, value: Mapping[str, Any]) -> "MediaWorkflowStepCheckpoint":
        data = dict(value)
        data["state"] = MediaWorkflowStepState(data["state"])
        data["outputs"] = tuple(MediaWorkflowArtifact.from_dict(item) for item in data.get("outputs", ()))
        data["evidence"] = dict(data.get("evidence", {}))
        data["updated_at"] = datetime.fromisoformat(str(data["updated_at"]))
        return cls(**data)


@dataclass(frozen=True)
class MediaWorkflowJob:
    """Durable idempotent workflow execution and step checkpoints."""

    job_id: str
    idempotency_key: str
    principal_scope: str
    workflow: Mapping[str, Any]
    trigger_key: str
    state: MediaWorkflowJobState = MediaWorkflowJobState.planned
    next_step: int = 0
    checkpoints: tuple[MediaWorkflowStepCheckpoint, ...] = ()
    cancel_requested: bool = False
    revision: int = 0
    error: str | None = None
    created_at: datetime = field(default_factory=lambda: datetime.now(timezone.utc))
    updated_at: datetime = field(default_factory=lambda: datetime.now(timezone.utc))

    def __post_init__(self) -> None:
        if not re.fullmatch(r"[0-9a-f]{32}", self.job_id) or not re.fullmatch(r"[0-9a-f]{64}", self.idempotency_key):
            raise MediaWorkflowError("Workflow job identity is invalid.")
        if self.job_id != self.idempotency_key[:32] or not self.principal_scope.strip() or not self.trigger_key.strip():
            raise MediaWorkflowError("Workflow job identity fields do not agree.")
        if not isinstance(self.state, MediaWorkflowJobState) or not isinstance(self.cancel_requested, bool):
            raise MediaWorkflowError("Workflow job state or cancellation flag is invalid.")
        if self.next_step < 0 or self.revision < 0:
            raise MediaWorkflowError("Workflow job checkpoint position is invalid.")
        if any(value.tzinfo is None or value.utcoffset() is None for value in (self.created_at, self.updated_at)):
            raise MediaWorkflowError("Workflow job timestamps must include a timezone.")
        object.__setattr__(self, "checkpoints", tuple(self.checkpoints))
        definition = MediaWorkflowDefinition.from_dict(self.workflow)
        if definition.principal_scope != self.principal_scope:
            raise MediaWorkflowError("Workflow job principal does not match its definition.")
        if self.next_step > len(definition.steps) or len(self.checkpoints) > len(definition.steps):
            raise MediaWorkflowError("Workflow job checkpoint is beyond the definition.")
        expected_ids = tuple(step.step_id for step in definition.steps[:len(self.checkpoints)])
        if tuple(checkpoint.step_id for checkpoint in self.checkpoints) != expected_ids:
            raise MediaWorkflowError("Workflow job checkpoints do not match definition order.")
        if len(self.checkpoints) > self.next_step + 1:
            raise MediaWorkflowError("Workflow job contains checkpoints beyond its current step.")
        if any(
            checkpoint.state != MediaWorkflowStepState.succeeded
            for checkpoint in self.checkpoints[:self.next_step]
        ):
            raise MediaWorkflowError("Completed workflow checkpoints must form a succeeded prefix.")
        if self.state == MediaWorkflowJobState.completed and (
            self.next_step != len(definition.steps) or len(self.checkpoints) != self.next_step
        ):
            raise MediaWorkflowError("Completed workflow job has unfinished steps.")
        object.__setattr__(self, "workflow", _freeze_config(definition.to_dict()))

    def to_dict(self) -> dict[str, Any]:
        return {
            "job_id": self.job_id, "idempotency_key": self.idempotency_key,
            "principal_scope": self.principal_scope, "workflow": _thaw_config(self.workflow),
            "trigger_key": self.trigger_key, "state": self.state.value,
            "next_step": self.next_step,
            "checkpoints": [checkpoint.to_dict() for checkpoint in self.checkpoints],
            "cancel_requested": self.cancel_requested, "revision": self.revision,
            "error": self.error, "created_at": self.created_at.isoformat(),
            "updated_at": self.updated_at.isoformat(),
        }

    @classmethod
    def from_dict(cls, value: Mapping[str, Any]) -> "MediaWorkflowJob":
        data = dict(value)
        data["state"] = MediaWorkflowJobState(data["state"])
        data["checkpoints"] = tuple(MediaWorkflowStepCheckpoint.from_dict(item) for item in data.get("checkpoints", ()))
        data["created_at"] = datetime.fromisoformat(str(data["created_at"]))
        data["updated_at"] = datetime.fromisoformat(str(data["updated_at"]))
        return cls(**data)


def new_media_workflow_job(
    workflow: "MediaWorkflowDefinition", *, trigger_key: str,
    now: datetime | None = None,
) -> MediaWorkflowJob:
    """Build a stable one-off or scheduled execution identity."""
    if not trigger_key.strip() or len(trigger_key) > 256:
        raise MediaWorkflowError("Workflow trigger key is required and bounded.")
    identity = {
        "workflow_id": workflow.workflow_id, "revision": workflow.revision,
        "principal_scope": workflow.principal_scope, "trigger_key": trigger_key,
    }
    key = hashlib.sha256(json.dumps(identity, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    created = now or datetime.now(timezone.utc)
    if created.tzinfo is None or created.utcoffset() is None:
        raise MediaWorkflowError("Workflow job time must include a timezone.")
    timestamp = created.astimezone(timezone.utc)
    return MediaWorkflowJob(
        job_id=key[:32], idempotency_key=key, principal_scope=workflow.principal_scope,
        workflow=workflow.to_dict(), trigger_key=trigger_key,
        created_at=timestamp, updated_at=timestamp,
    )


@dataclass(frozen=True)
class MediaWorkflowBinding:
    """Operator-owned identity and maximum authority for one bound resource."""

    binding_id: str
    provider: str
    resource_id: str
    scopes: frozenset[str]
    credential_ref: str | None = None

    def __post_init__(self) -> None:
        object.__setattr__(self, "scopes", frozenset(self.scopes))
        for value, label in ((self.binding_id, "binding ID"), (self.provider, "provider"), (self.resource_id, "resource ID")):
            if not isinstance(value, str) or not value.strip() or len(value) > 200:
                raise MediaWorkflowError(f"Media workflow {label} is required and must be bounded.")
        if not self.scopes or any(not _valid_scope(scope) for scope in self.scopes):
            raise MediaWorkflowError("Media workflow binding scopes are invalid.")
        if self.credential_ref is not None and not _valid_opaque_reference(self.credential_ref, "secret"):
            raise MediaWorkflowError("Credentials must be named by an opaque secret:// reference.")

    def to_dict(self) -> dict[str, Any]:
        return {
            "binding_id": self.binding_id, "provider": self.provider,
            "resource_id": self.resource_id, "scopes": sorted(self.scopes),
            "credential_ref": self.credential_ref,
        }

    @classmethod
    def from_dict(cls, value: Mapping[str, Any]) -> "MediaWorkflowBinding":
        data = dict(value)
        data["scopes"] = frozenset(data["scopes"])
        return cls(**data)


@dataclass(frozen=True)
class MediaWorkflowStep:
    """One sequential operation with explicit resource and authority bounds."""

    step_id: str
    kind: MediaWorkflowStepKind
    action: str
    input_step_ids: tuple[str, ...] = ()
    binding_id: str | None = None
    required_scopes: frozenset[str] = frozenset()
    max_input_bytes: int = 0
    max_output_bytes: int = 0
    max_runtime_seconds: int = 0
    config: Mapping[str, Any] = field(default_factory=dict)
    sharing_policy_ref: str | None = None

    def __post_init__(self) -> None:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", self.step_id):
            raise MediaWorkflowError("Media workflow step ID is invalid.")
        if not isinstance(self.kind, MediaWorkflowStepKind):
            raise MediaWorkflowError("Media workflow step kind is invalid.")
        if not re.fullmatch(r"[a-z][a-z0-9_]{0,63}", self.action):
            raise MediaWorkflowError("Media workflow action is invalid.")
        if len(self.input_step_ids) > 32 or any(not isinstance(item, str) for item in self.input_step_ids):
            raise MediaWorkflowError("Media workflow step inputs are invalid.")
        if len(set(self.input_step_ids)) != len(self.input_step_ids):
            raise MediaWorkflowError("Media workflow step inputs contain duplicates.")
        if any(value < 0 for value in (self.max_input_bytes, self.max_output_bytes, self.max_runtime_seconds)):
            raise MediaWorkflowError("Media workflow resource limits cannot be negative.")
        if self.kind in {MediaWorkflowStepKind.capture, MediaWorkflowStepKind.process}:
            if self.max_output_bytes <= 0 or self.max_runtime_seconds <= 0:
                raise MediaWorkflowError("Capture and processing steps require output and runtime limits.")
            if not self.required_scopes or any(not _valid_scope(scope) for scope in self.required_scopes):
                raise MediaWorkflowError("Capture and processing steps require valid explicit scopes.")
        elif self.required_scopes and any(not _valid_scope(scope) for scope in self.required_scopes):
            raise MediaWorkflowError("Media workflow step scopes are invalid.")
        if not isinstance(self.config, Mapping):
            raise MediaWorkflowError("Workflow step config must be a JSON object.")
        if self.kind == MediaWorkflowStepKind.process and self.max_input_bytes <= 0:
            raise MediaWorkflowError("Processing steps require a bounded input size.")
        if self.kind == MediaWorkflowStepKind.sharing:
            if not self.sharing_policy_ref or not _valid_opaque_reference(self.sharing_policy_ref, "policy"):
                raise MediaWorkflowError("Sharing must name an independently evaluated policy reference.")
        elif self.sharing_policy_ref is not None:
            raise MediaWorkflowError("Only a sharing step may carry a sharing policy reference.")
        _reject_inline_credentials(self.config)
        object.__setattr__(self, "input_step_ids", tuple(self.input_step_ids))
        object.__setattr__(self, "required_scopes", frozenset(self.required_scopes))
        object.__setattr__(self, "config", _freeze_config(self.config))

    def to_dict(self) -> dict[str, Any]:
        return {
            "step_id": self.step_id, "kind": self.kind.value, "action": self.action,
            "input_step_ids": list(self.input_step_ids), "binding_id": self.binding_id,
            "required_scopes": sorted(self.required_scopes),
            "max_input_bytes": self.max_input_bytes, "max_output_bytes": self.max_output_bytes,
            "max_runtime_seconds": self.max_runtime_seconds, "config": _thaw_config(self.config),
            "sharing_policy_ref": self.sharing_policy_ref,
        }

    @classmethod
    def from_dict(cls, value: Mapping[str, Any]) -> "MediaWorkflowStep":
        data = dict(value)
        data["kind"] = MediaWorkflowStepKind(data["kind"])
        data["input_step_ids"] = tuple(data.get("input_step_ids", ()))
        data["required_scopes"] = frozenset(data.get("required_scopes", ()))
        data["config"] = dict(data.get("config", {}))
        return cls(**data)


@dataclass(frozen=True)
class MediaWorkflowDefinition:
    """Versioned workflow graph for capture, processing and delivery."""

    workflow_id: str
    revision: str
    principal_scope: str
    capture_kind: MediaCaptureKind
    bindings: tuple[MediaWorkflowBinding, ...]
    steps: tuple[MediaWorkflowStep, ...]
    version: int = 1

    def __post_init__(self) -> None:
        if self.version != 1:
            raise MediaWorkflowError("Unsupported media workflow definition version.")
        if not isinstance(self.capture_kind, MediaCaptureKind):
            raise MediaWorkflowError("Media workflow capture kind is invalid.")
        object.__setattr__(self, "bindings", tuple(self.bindings))
        object.__setattr__(self, "steps", tuple(self.steps))
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", self.workflow_id):
            raise MediaWorkflowError("Media workflow ID is invalid.")
        if not self.revision.strip() or not self.principal_scope.strip():
            raise MediaWorkflowError("Media workflow revision and principal scope are required.")
        if not self.steps or len(self.steps) > 64:
            raise MediaWorkflowError("A media workflow must contain 1 to 64 steps.")
        bindings = {binding.binding_id: binding for binding in self.bindings}
        if len(bindings) != len(self.bindings):
            raise MediaWorkflowError("Media workflow binding IDs must be unique.")
        steps = {step.step_id: step for step in self.steps}
        if len(steps) != len(self.steps):
            raise MediaWorkflowError("Media workflow step IDs must be unique.")
        capture_steps = [step for step in self.steps if step.kind == MediaWorkflowStepKind.capture]
        if len(capture_steps) != 1:
            raise MediaWorkflowError("A capture workflow must contain exactly one capture step.")
        capture = capture_steps[0]
        if self.capture_kind == MediaCaptureKind.tuner_record and capture.action != "tuner_record":
            raise MediaWorkflowError("Tuner workflows require an explicit tuner_record capture step.")
        if self.capture_kind != MediaCaptureKind.tuner_record and capture.action == "tuner_record":
            raise MediaWorkflowError("tuner_record actions require the tuner capture profile.")
        if self.capture_kind == MediaCaptureKind.tuner_record:
            tuner = bindings.get(capture.binding_id or "")
            if tuner is None or tuner.provider.casefold() != "tuner":
                raise MediaWorkflowError("Tuner recordings require a specifically bound tuner provider.")
            _validate_tuner_recording_request(capture)
        ordered: set[str] = set()
        kinds = [step.kind for step in self.steps]
        if kinds[0] != MediaWorkflowStepKind.capture:
            raise MediaWorkflowError("Capture must be the first workflow step.")
        for step in self.steps:
            if any(ref not in ordered for ref in step.input_step_ids):
                raise MediaWorkflowError("Workflow steps may use only outputs of earlier steps.")
            ordered.add(step.step_id)
            if step.kind in {MediaWorkflowStepKind.capture, MediaWorkflowStepKind.process}:
                if step.binding_id is None or step.binding_id not in bindings:
                    raise MediaWorkflowError("Capture and processing steps require an explicit binding.")
                binding = bindings[step.binding_id]
                if not step.required_scopes.issubset(binding.scopes):
                    raise MediaWorkflowError("A workflow step requests authority beyond its binding.")
            elif step.binding_id is not None:
                raise MediaWorkflowError("Indexing, sharing and serving steps cannot inherit a device binding.")
            if step.kind != MediaWorkflowStepKind.capture and not step.input_step_ids:
                raise MediaWorkflowError("Every non-capture step must name its input step.")
        if any(kinds.count(required) != 1 for required in (
            MediaWorkflowStepKind.index, MediaWorkflowStepKind.sharing, MediaWorkflowStepKind.serve,
        )):
            raise MediaWorkflowError("Capture workflows require separate index, sharing and serving steps.")
        if MediaWorkflowStepKind.process not in kinds:
            raise MediaWorkflowError("Capture workflows require a distinct processing step.")
        index_position = kinds.index(MediaWorkflowStepKind.index)
        if any(
            position > index_position
            for position, kind in enumerate(kinds)
            if kind == MediaWorkflowStepKind.process
        ):
            raise MediaWorkflowError("Media processing must finish before output indexing.")
        if kinds.index(MediaWorkflowStepKind.index) > kinds.index(MediaWorkflowStepKind.sharing):
            raise MediaWorkflowError("Sharing policy evaluation must follow indexing.")
        if kinds.index(MediaWorkflowStepKind.sharing) > kinds.index(MediaWorkflowStepKind.serve):
            raise MediaWorkflowError("Serving must follow independent sharing policy evaluation.")

    def to_dict(self) -> dict[str, Any]:
        return {
            "version": self.version, "workflow_id": self.workflow_id,
            "revision": self.revision, "principal_scope": self.principal_scope,
            "capture_kind": self.capture_kind.value,
            "bindings": [binding.to_dict() for binding in self.bindings],
            "steps": [step.to_dict() for step in self.steps],
        }

    @classmethod
    def from_dict(cls, value: Mapping[str, Any]) -> "MediaWorkflowDefinition":
        data = dict(value)
        data["capture_kind"] = MediaCaptureKind(data["capture_kind"])
        data["bindings"] = tuple(MediaWorkflowBinding.from_dict(item) for item in data["bindings"])
        data["steps"] = tuple(MediaWorkflowStep.from_dict(item) for item in data["steps"])
        return cls(**data)


def _valid_scope(scope: str) -> bool:
    return bool(re.fullmatch(r"[a-z][a-z0-9_.:-]{0,95}", scope))


def _valid_opaque_reference(value: str, scheme: str) -> bool:
    prefix = f"{scheme}://"
    if not value.startswith(prefix) or len(value) > 190:
        return False
    parts = value[len(prefix):].split("/")
    return bool(parts) and all(
        part not in {"", ".", ".."}
        and re.fullmatch(r"[A-Za-z0-9_-][A-Za-z0-9._-]{0,63}", part)
        for part in parts
    )


def _validate_tuner_recording_request(step: MediaWorkflowStep) -> None:
    config = step.config
    if "recurrence" in config or "series_rule" in config:
        raise MediaWorkflowError("This tuner profile supports one-off recordings only.")
    channel_id = config.get("channel_id")
    start_utc = config.get("start_utc")
    duration = config.get("duration_seconds")
    if not isinstance(channel_id, str) or not channel_id.strip() or len(channel_id) > 128:
        raise MediaWorkflowError("A tuner recording requires a mapped channel ID.")
    if not isinstance(start_utc, str):
        raise MediaWorkflowError("A tuner recording requires an absolute start_utc timestamp.")
    try:
        start = datetime.fromisoformat(start_utc.replace("Z", "+00:00"))
    except ValueError as exc:
        raise MediaWorkflowError("Tuner start_utc must be an ISO-8601 timestamp.") from exc
    if start.tzinfo is None or start.utcoffset() is None or start.utcoffset().total_seconds() != 0:
        raise MediaWorkflowError("Tuner start_utc must be expressed in UTC.")
    if isinstance(duration, bool) or not isinstance(duration, int) or not 1 <= duration <= 86_400:
        raise MediaWorkflowError("Tuner recording duration must be from 1 to 86400 seconds.")
    guide_revision = config.get("guide_revision")
    if guide_revision is not None and (
        not isinstance(guide_revision, str) or not guide_revision.strip() or len(guide_revision) > 128
    ):
        raise MediaWorkflowError("Tuner guide revision must be a bounded non-empty string.")
    retention = config.get("retention_until_utc")
    if retention is not None:
        if not isinstance(retention, str):
            raise MediaWorkflowError("Recording retention_until_utc must be an ISO-8601 timestamp.")
        try:
            retention_at = datetime.fromisoformat(retention.replace("Z", "+00:00"))
        except ValueError as exc:
            raise MediaWorkflowError("Recording retention_until_utc must be an ISO-8601 timestamp.") from exc
        if (
            retention_at.tzinfo is None or retention_at.utcoffset() is None
            or retention_at.utcoffset().total_seconds() != 0
            or retention_at <= start + timedelta(seconds=duration)
        ):
            raise MediaWorkflowError("Recording retention must be UTC and follow its scheduled end.")


def _reject_inline_credentials(value: Any, key: str = "") -> None:
    if isinstance(value, Mapping):
        for child_key, child in value.items():
            normalized = str(child_key).casefold().replace("-", "_")
            if any(part in normalized for part in ("password", "token", "api_key", "secret", "credential", "private_key")):
                raise MediaWorkflowError("Workflow configuration cannot contain credential material.")
            _reject_inline_credentials(child, normalized)
    elif isinstance(value, (list, tuple)):
        for child in value:
            _reject_inline_credentials(child, key)
    elif isinstance(value, str) and key and any(part in key for part in ("password", "token", "api_key", "secret", "credential", "private_key")):
        raise MediaWorkflowError("Workflow configuration cannot contain credential material.")


def _freeze_config(value: Any) -> Any:
    if isinstance(value, Mapping):
        if any(not isinstance(key, str) for key in value):
            raise MediaWorkflowError("Workflow configuration keys must be strings.")
        return MappingProxyType({key: _freeze_config(child) for key, child in value.items()})
    if isinstance(value, (list, tuple)):
        return tuple(_freeze_config(child) for child in value)
    if value is None or isinstance(value, (str, bool, int)):
        return value
    if isinstance(value, float) and isfinite(value):
        return value
    raise MediaWorkflowError("Workflow configuration must contain only finite JSON values.")


def _thaw_config(value: Any) -> Any:
    if isinstance(value, Mapping):
        return {key: _thaw_config(child) for key, child in value.items()}
    if isinstance(value, tuple):
        return [_thaw_config(child) for child in value]
    return value
