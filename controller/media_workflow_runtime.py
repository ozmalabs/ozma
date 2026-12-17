# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Checkpointed execution boundary for typed capture workflows.

Hardware/provider implementations are injected through ``MediaWorkflowRuntime``.
The engine owns idempotent step IDs, resource admission, per-step authorization,
independent sharing-policy evaluation, provenance validation, and persistence.
"""

from __future__ import annotations

from dataclasses import dataclass, replace
from datetime import datetime, timezone
import time
from typing import Callable, Protocol, Sequence

if __package__:
    from .media_index import CatalogError, MediaIndex
    from .media_tuner import TunerReservationState
    from .media_workflow import (
        MediaWorkflowArtifact,
        MediaWorkflowDefinition,
        MediaWorkflowError,
        MediaWorkflowJob,
        MediaWorkflowJobState,
        MediaWorkflowStep,
        MediaWorkflowStepCheckpoint,
        MediaWorkflowStepKind,
        MediaWorkflowStepState,
    )
else:
    from media_index import CatalogError, MediaIndex
    from media_tuner import TunerReservationState
    from media_workflow import (
        MediaWorkflowArtifact,
        MediaWorkflowDefinition,
        MediaWorkflowError,
        MediaWorkflowJob,
        MediaWorkflowJobState,
        MediaWorkflowStep,
        MediaWorkflowStepCheckpoint,
        MediaWorkflowStepKind,
        MediaWorkflowStepState,
    )


class MediaWorkflowExecutionError(RuntimeError):
    """A workflow step could not be executed under its declared contract."""


class MediaWorkflowAuthorizationDenied(MediaWorkflowExecutionError):
    """The current principal or device binding no longer authorizes a step."""


class MediaWorkflowUnavailable(MediaWorkflowExecutionError):
    """A bound provider or device is currently unavailable."""


class MediaWorkflowResourceExhausted(MediaWorkflowExecutionError):
    """A step could not reserve its declared runtime or storage budget."""

    def __init__(self, message: str, *, outputs: Sequence[MediaWorkflowArtifact] = ()):
        super().__init__(message)
        self.outputs = tuple(outputs)


@dataclass(frozen=True)
class RuntimeMediaBinding:
    binding_id: str
    provider: str
    resource_id: str
    scopes: frozenset[str]
    revision: str
    available: bool = True

    def __post_init__(self) -> None:
        object.__setattr__(self, "scopes", frozenset(self.scopes))


@dataclass(frozen=True)
class MediaWorkflowStepResult:
    outputs: tuple[MediaWorkflowArtifact, ...]
    evidence: dict[str, object]


class MediaWorkflowRuntime(Protocol):
    """Injected providers and policy engine; credentials stay in this layer."""

    def resolve_binding(self, binding_id: str) -> RuntimeMediaBinding | None: ...

    def authorize_step(
        self, principal_scope: str, step: MediaWorkflowStep,
        binding: RuntimeMediaBinding | None,
    ) -> bool: ...

    def admit_resources(
        self, step: MediaWorkflowStep, *, input_bytes: int,
    ) -> bool: ...

    def execute_step(
        self, job_id: str, step: MediaWorkflowStep,
        inputs: tuple[MediaWorkflowArtifact, ...],
        binding: RuntimeMediaBinding | None, *, deadline_monotonic: float,
        cancelled: Callable[[], bool],
    ) -> MediaWorkflowStepResult: ...

    def evaluate_sharing_policy(
        self, principal_scope: str, policy_ref: str,
        artifacts: tuple[MediaWorkflowArtifact, ...],
    ) -> bool: ...

    def release_resources(self, job_id: str, step_id: str) -> None: ...


class MediaWorkflowPartialError(MediaWorkflowExecutionError):
    """A step produced recoverable output but needs a retry or operator action."""

    def __init__(self, message: str, *, outputs: Sequence[MediaWorkflowArtifact] = (), evidence=None):
        super().__init__(message)
        self.outputs = tuple(outputs)
        self.evidence = dict(evidence or {})


def run_media_workflow_job(
    index: MediaIndex, job_id: str, runtime: MediaWorkflowRuntime, *,
    principal_scope: str,
) -> MediaWorkflowJob:
    """Execute until completion, cancellation, or a persisted recoverable stop.

    Providers must make ``execute_step(job_id, step, ...)`` idempotent because
    the worker may restart after dispatch and before recording its output.
    """
    job = index.get_media_workflow_job(job_id)
    if job is None or job.principal_scope != principal_scope:
        raise CatalogError("Media workflow job is unavailable in this principal scope.")
    if job.state in {MediaWorkflowJobState.completed, MediaWorkflowJobState.cancelled}:
        return job
    if job.state == MediaWorkflowJobState.failed:
        raise MediaWorkflowExecutionError("Failed workflow jobs require explicit resume before retry.")
    if job.state == MediaWorkflowJobState.partial:
        raise MediaWorkflowExecutionError("Partial workflow jobs require explicit resume before retry.")
    definition = MediaWorkflowDefinition.from_dict(job.workflow)
    if job.state != MediaWorkflowJobState.running:
        now = datetime.now(timezone.utc)
        job = _save(index, replace(
            job, state=MediaWorkflowJobState.running,
            revision=job.revision + 1, updated_at=now,
        ))

    while job.next_step < len(definition.steps):
        if job.cancel_requested:
            return _save(index, replace(
                job, state=MediaWorkflowJobState.cancelled,
                revision=job.revision + 1, updated_at=datetime.now(timezone.utc),
            ))
        step = definition.steps[job.next_step]
        inputs = _step_inputs(definition, job, step)
        prior = job.checkpoints[job.next_step] if len(job.checkpoints) > job.next_step else None
        attempt = (prior.attempt + 1) if prior is not None else 1
        now = datetime.now(timezone.utc)
        running_checkpoint = MediaWorkflowStepCheckpoint(
            step_id=step.step_id, state=MediaWorkflowStepState.running, attempt=attempt,
            outputs=prior.outputs if prior else (), evidence=prior.evidence if prior else {},
            updated_at=now,
        )
        checkpoints = list(job.checkpoints[:job.next_step]) + [running_checkpoint]
        job = _save(index, replace(
            job, state=MediaWorkflowJobState.running, checkpoints=tuple(checkpoints),
            revision=job.revision + 1, updated_at=now, error=None,
        ))
        input_bytes = sum(artifact.size_bytes for artifact in inputs)
        if step.max_input_bytes and input_bytes > step.max_input_bytes:
            return _stop_job(
                index, job, step, attempt, MediaWorkflowJobState.failed,
                f"Step input size {input_bytes} exceeds its {step.max_input_bytes}-byte limit.",
            )

        admitted = False
        try:
            binding = _resolve_binding(definition, step, runtime)
            if not runtime.authorize_step(principal_scope, step, binding):
                raise MediaWorkflowAuthorizationDenied("Authorization was denied for this workflow step.")
            if step.kind == MediaWorkflowStepKind.sharing:
                policy_ref = step.sharing_policy_ref
                if policy_ref is None or not runtime.evaluate_sharing_policy(principal_scope, policy_ref, inputs):
                    raise MediaWorkflowAuthorizationDenied("The independent sharing policy denied publication.")
            if not runtime.admit_resources(step, input_bytes=input_bytes):
                raise MediaWorkflowResourceExhausted("Step resource budget is currently unavailable.")
            admitted = True
            job = _merge_concurrent_cancel(index, job, principal_scope)
            if job.cancel_requested:
                return _cancel_at_step(index, job, step, attempt)
            if step.kind == MediaWorkflowStepKind.capture and step.action == "tuner_record":
                reservation = index.get_tuner_reservation(
                    job_id, principal_scope=principal_scope,
                )
                if reservation is not None:
                    if reservation.state == TunerReservationState.scheduled:
                        now_utc = datetime.now(timezone.utc)
                        if now_utc < reservation.start_utc or now_utc >= reservation.end_utc:
                            raise MediaWorkflowExecutionError(
                                "Tuner capture is outside its reserved UTC window."
                            )
                        reservation = index.transition_tuner_reservation(
                            job_id, principal_scope=principal_scope,
                            state=TunerReservationState.recording,
                            expected_revision=reservation.revision, at=now_utc,
                        )
                    elif reservation.state == TunerReservationState.recording:
                        now_utc = datetime.now(timezone.utc)
                        if now_utc >= reservation.end_utc:
                            index.transition_tuner_reservation(
                                job_id, principal_scope=principal_scope,
                                state=TunerReservationState.missed,
                                expected_revision=reservation.revision, at=now_utc,
                            )
                            raise MediaWorkflowExecutionError(
                                "Tuner capture window elapsed before the step could resume."
                            )
                    elif reservation.state not in {
                        TunerReservationState.completed,
                    }:
                        raise MediaWorkflowExecutionError(
                            "Tuner reservation is not available for capture."
                        )
            started = time.monotonic()
            deadline = started + step.max_runtime_seconds if step.max_runtime_seconds else started + 24 * 60 * 60
            result = runtime.execute_step(
                job_id, step, inputs, binding, deadline_monotonic=deadline,
                cancelled=lambda: _cancelled(index, job_id, principal_scope),
            )
            elapsed = time.monotonic() - started
            if step.max_runtime_seconds and elapsed > step.max_runtime_seconds:
                raise MediaWorkflowResourceExhausted(
                    "Step exceeded its declared runtime limit.", outputs=result.outputs,
                )
            outputs = result.outputs
            if step.kind in {MediaWorkflowStepKind.capture, MediaWorkflowStepKind.process} and not outputs:
                raise MediaWorkflowExecutionError("Capture and processing steps must produce an artifact.")
            if step.kind not in {MediaWorkflowStepKind.capture, MediaWorkflowStepKind.process} and not outputs:
                outputs = inputs
            _validate_step_outputs(step, inputs, outputs, binding)
            job = _merge_concurrent_cancel(index, job, principal_scope)
            if step.kind == MediaWorkflowStepKind.capture and step.action == "tuner_record":
                reservation = index.get_tuner_reservation(
                    job_id, principal_scope=principal_scope,
                )
                if reservation is not None and reservation.state == TunerReservationState.recording:
                    index.transition_tuner_reservation(
                        job_id, principal_scope=principal_scope,
                        state=TunerReservationState.completed,
                        expected_revision=reservation.revision,
                    )
            complete = MediaWorkflowStepCheckpoint(
                step_id=step.step_id, state=MediaWorkflowStepState.succeeded,
                attempt=attempt, outputs=tuple(outputs), evidence=result.evidence,
                updated_at=datetime.now(timezone.utc),
            )
            checkpoints = list(job.checkpoints)
            checkpoints[job.next_step] = complete
            job = _save(index, replace(
                job, state=MediaWorkflowJobState.running,
                next_step=job.next_step + 1, checkpoints=tuple(checkpoints),
                revision=job.revision + 1, updated_at=datetime.now(timezone.utc),
            ))
        except MediaWorkflowPartialError as exc:
            job = _merge_concurrent_cancel(index, job, principal_scope)
            if job.cancel_requested:
                return _cancel_at_step(index, job, step, attempt, outputs=exc.outputs)
            return _stop_job(
                index, job, step, attempt, MediaWorkflowJobState.partial,
                str(exc), outputs=exc.outputs, evidence=exc.evidence,
            )
        except MediaWorkflowUnavailable as exc:
            job = _merge_concurrent_cancel(index, job, principal_scope)
            if job.cancel_requested:
                return _cancel_at_step(index, job, step, attempt)
            return _stop_job(index, job, step, attempt, MediaWorkflowJobState.partial, str(exc))
        except MediaWorkflowResourceExhausted as exc:
            job = _merge_concurrent_cancel(index, job, principal_scope)
            if job.cancel_requested:
                return _cancel_at_step(index, job, step, attempt, outputs=exc.outputs)
            return _stop_job(
                index, job, step, attempt, MediaWorkflowJobState.partial,
                str(exc), outputs=exc.outputs,
            )
        except MediaWorkflowAuthorizationDenied as exc:
            job = _merge_concurrent_cancel(index, job, principal_scope)
            if job.cancel_requested:
                return _cancel_at_step(index, job, step, attempt)
            return _stop_job(index, job, step, attempt, MediaWorkflowJobState.failed, str(exc))
        except MediaWorkflowExecutionError as exc:
            job = _merge_concurrent_cancel(index, job, principal_scope)
            if job.cancel_requested:
                return _cancel_at_step(index, job, step, attempt)
            return _stop_job(index, job, step, attempt, MediaWorkflowJobState.failed, str(exc))
        finally:
            if admitted:
                runtime.release_resources(job_id, step.step_id)

        if _cancelled(index, job_id, principal_scope):
            refreshed = index.get_media_workflow_job(job_id)
            if refreshed is not None:
                job = refreshed

    return _save(index, replace(
        job, state=MediaWorkflowJobState.completed,
        revision=job.revision + 1, updated_at=datetime.now(timezone.utc),
    ))


def resume_media_workflow_job(
    index: MediaIndex, job_id: str, *, principal_scope: str,
) -> MediaWorkflowJob:
    """Explicitly resume an unavailable/partial or failed step."""
    job = index.get_media_workflow_job(job_id)
    if job is None or job.principal_scope != principal_scope:
        raise CatalogError("Media workflow job is unavailable in this principal scope.")
    if job.state not in {MediaWorkflowJobState.partial, MediaWorkflowJobState.failed}:
        raise CatalogError("Only partial or failed media workflow jobs may be resumed.")
    if job.cancel_requested:
        raise CatalogError("A cancelled workflow request cannot be resumed.")
    return _save(index, replace(
        job, state=MediaWorkflowJobState.planned, error=None,
        revision=job.revision + 1, updated_at=datetime.now(timezone.utc),
    ))


def _save(index: MediaIndex, job: MediaWorkflowJob) -> MediaWorkflowJob:
    return index.checkpoint_media_workflow_job(job, expected_revision=job.revision - 1)


def _cancelled(index: MediaIndex, job_id: str, principal_scope: str) -> bool:
    job = index.get_media_workflow_job(job_id)
    return job is None or job.principal_scope != principal_scope or job.cancel_requested


def _merge_concurrent_cancel(
    index: MediaIndex, job: MediaWorkflowJob, principal_scope: str,
) -> MediaWorkflowJob:
    """Merge a concurrent cancellation request without losing completed work."""
    latest = index.get_media_workflow_job(job.job_id)
    if latest is None or latest.principal_scope != principal_scope:
        raise CatalogError("Media workflow job was removed or left its principal scope.")
    if latest.revision == job.revision:
        return job
    if (
        latest.revision == job.revision + 1
        and latest.cancel_requested
        and latest.state == job.state
        and latest.next_step == job.next_step
        and latest.checkpoints == job.checkpoints
        and latest.workflow == job.workflow
    ):
        return latest
    raise CatalogError("Media workflow job changed concurrently during step execution.")


def _resolve_binding(
    definition: MediaWorkflowDefinition, step: MediaWorkflowStep,
    runtime: MediaWorkflowRuntime,
) -> RuntimeMediaBinding | None:
    if step.binding_id is None:
        return None
    declared = next((binding for binding in definition.bindings if binding.binding_id == step.binding_id), None)
    actual = runtime.resolve_binding(step.binding_id)
    if declared is None or actual is None or not actual.available:
        raise MediaWorkflowUnavailable("The explicitly bound workflow device or provider is unavailable.")
    if (
        actual.provider != declared.provider
        or actual.resource_id != declared.resource_id
        or not step.required_scopes.issubset(actual.scopes)
    ):
        raise MediaWorkflowAuthorizationDenied("The bound workflow resource or scopes changed.")
    return actual


def _step_inputs(
    definition: MediaWorkflowDefinition, job: MediaWorkflowJob, step: MediaWorkflowStep,
) -> tuple[MediaWorkflowArtifact, ...]:
    outputs = {checkpoint.step_id: checkpoint.outputs for checkpoint in job.checkpoints}
    result: list[MediaWorkflowArtifact] = []
    for step_id in step.input_step_ids:
        if step_id not in outputs:
            raise MediaWorkflowExecutionError("A required input checkpoint is unavailable.")
        result.extend(outputs[step_id])
    return tuple(result)


def _validate_step_outputs(
    step: MediaWorkflowStep, inputs: tuple[MediaWorkflowArtifact, ...],
    outputs: tuple[MediaWorkflowArtifact, ...], binding: RuntimeMediaBinding | None,
) -> None:
    if len(outputs) > 64:
        raise MediaWorkflowExecutionError("A workflow step produced too many artifacts.")
    total_output_bytes = sum(output.size_bytes for output in outputs)
    if step.max_output_bytes and total_output_bytes > step.max_output_bytes:
        raise MediaWorkflowResourceExhausted(
            "Step output exceeded its declared byte limit.", outputs=outputs,
        )
    if step.kind == MediaWorkflowStepKind.capture:
        if binding is None:
            raise MediaWorkflowExecutionError("Capture output has no authorized source binding.")
        if any(
            output.source_binding_id != binding.binding_id
            or output.source_revision != binding.revision
            or output.parent_sha256s
            for output in outputs
        ):
            raise MediaWorkflowExecutionError("Capture output provenance does not match its bound source.")
    elif step.kind == MediaWorkflowStepKind.process:
        if not inputs or binding is None:
            raise MediaWorkflowExecutionError("Processed output requires input artifacts and an executor binding.")
        parents = tuple(sorted({item.sha256 for item in inputs}))
        source_ids = {item.source_binding_id for item in inputs}
        source_revisions = {item.source_revision for item in inputs}
        if any(
            output.source_binding_id not in source_ids
            or output.source_revision not in source_revisions
            or tuple(sorted(output.parent_sha256s)) != parents
            for output in outputs
        ):
            raise MediaWorkflowExecutionError("Processed output provenance does not point to its complete input set.")
    elif tuple(output.to_dict() for output in outputs) != tuple(output.to_dict() for output in inputs):
        raise MediaWorkflowExecutionError("Metadata and policy steps cannot substitute or rewrite media artifacts.")


def _stop_job(
    index: MediaIndex, job: MediaWorkflowJob, step: MediaWorkflowStep,
    attempt: int, state: MediaWorkflowJobState, error: str, *,
    outputs: tuple[MediaWorkflowArtifact, ...] = (), evidence=None,
) -> MediaWorkflowJob:
    checkpoint_state = (
        MediaWorkflowStepState.partial if state == MediaWorkflowJobState.partial
        else MediaWorkflowStepState.failed
    )
    checkpoint = MediaWorkflowStepCheckpoint(
        step_id=step.step_id, state=checkpoint_state, attempt=attempt,
        outputs=outputs, evidence=dict(evidence or {}), error=error[:1000],
        updated_at=datetime.now(timezone.utc),
    )
    checkpoints = list(job.checkpoints[:job.next_step]) + [checkpoint]
    return _save(index, replace(
        job, state=state, checkpoints=tuple(checkpoints), error=error[:1000],
        revision=job.revision + 1, updated_at=datetime.now(timezone.utc),
    ))


def _cancel_at_step(
    index: MediaIndex, job: MediaWorkflowJob, step: MediaWorkflowStep,
    attempt: int, *, outputs: tuple[MediaWorkflowArtifact, ...] = (),
) -> MediaWorkflowJob:
    if step.kind == MediaWorkflowStepKind.capture and step.action == "tuner_record":
        reservation = index.get_tuner_reservation(job.job_id, principal_scope=job.principal_scope)
        if reservation is not None and reservation.state in {
            TunerReservationState.scheduled, TunerReservationState.recording,
            TunerReservationState.conflict,
        }:
            index.transition_tuner_reservation(
                job.job_id, principal_scope=job.principal_scope,
                state=TunerReservationState.cancelled,
                expected_revision=reservation.revision,
            )
    checkpoint = MediaWorkflowStepCheckpoint(
        step_id=step.step_id, state=MediaWorkflowStepState.cancelled,
        attempt=attempt, outputs=outputs,
        evidence={"cancelled_before_publish": True},
        updated_at=datetime.now(timezone.utc),
    )
    checkpoints = list(job.checkpoints[:job.next_step]) + [checkpoint]
    return _save(index, replace(
        job, state=MediaWorkflowJobState.cancelled, checkpoints=tuple(checkpoints),
        revision=job.revision + 1, updated_at=datetime.now(timezone.utc),
    ))
