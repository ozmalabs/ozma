from dataclasses import replace
from datetime import datetime, timedelta, timezone
from threading import Barrier
from concurrent.futures import ThreadPoolExecutor

import pytest

from controller.media_workflow import (
    MediaCaptureKind,
    MediaWorkflowArtifact,
    MediaWorkflowBinding,
    MediaWorkflowDefinition,
    MediaWorkflowError,
    MediaWorkflowJobState,
    MediaWorkflowStepCheckpoint,
    MediaWorkflowStepState,
    MediaWorkflowStep,
    MediaWorkflowStepKind as Kind,
    new_media_workflow_job,
)
from controller.media_index import CatalogError, MediaIndex
from controller.media_tuner import TunerReservationState
from controller.media_workflow_runtime import (
    MediaWorkflowPartialError,
    RuntimeMediaBinding,
    MediaWorkflowStepResult,
    resume_media_workflow_job,
    run_media_workflow_job,
)


def definition():
    return MediaWorkflowDefinition(
        workflow_id="news-recording",
        revision="rev-1",
        principal_scope="household:alpha",
        capture_kind=MediaCaptureKind.tuner_record,
        bindings=(
            MediaWorkflowBinding(
                binding_id="living-room-tuner", provider="tuner",
                resource_id="dvb://adapter-0/frontend-1", scopes=frozenset({"tuner:record"}),
                credential_ref="secret://household/tuners/living-room",
            ),
            MediaWorkflowBinding(
                binding_id="software-worker", provider="ffmpeg",
                resource_id="worker:transcode-0", scopes=frozenset({"media:process"}),
            ),
        ),
        steps=(
            MediaWorkflowStep(
                step_id="record", kind=Kind.capture, action="tuner_record",
                binding_id="living-room-tuner", required_scopes=frozenset({"tuner:record"}),
                max_output_bytes=2_000_000_000, max_runtime_seconds=7200,
                config={
                    "channel_id": "channel-7", "guide_revision": "guide-rev-4",
                    "start_utc": "2026-12-14T08:00:00Z", "duration_seconds": 1800,
                    "retention_until_utc": "2027-01-14T08:30:00Z",
                },
            ),
            MediaWorkflowStep(
                step_id="normalize", kind=Kind.process, action="remux",
                input_step_ids=("record",), binding_id="software-worker",
                required_scopes=frozenset({"media:process"}), max_input_bytes=2_000_000_000,
                max_output_bytes=2_100_000_000, max_runtime_seconds=3600,
            ),
            MediaWorkflowStep(
                step_id="catalog", kind=Kind.index, action="publish_asset",
                input_step_ids=("normalize",),
            ),
            MediaWorkflowStep(
                step_id="authorize", kind=Kind.sharing, action="evaluate_policy",
                input_step_ids=("catalog",), sharing_policy_ref="policy://household/recordings",
            ),
            MediaWorkflowStep(
                step_id="deliver", kind=Kind.serve, action="publish_offer",
                input_step_ids=("authorize",),
            ),
        ),
    )


def create_scheduled_tuner_job(index, *, scope="household:alpha", trigger="recording:default", start="2026-12-14T08:00:00Z", duration=1800):
    original = definition()
    steps = list(original.steps)
    config = dict(steps[0].config)
    config["start_utc"] = start
    config["duration_seconds"] = duration
    steps[0] = replace(steps[0], config=config)
    workflow = replace(original, principal_scope=scope, steps=tuple(steps))
    return index.create_media_workflow_job(
        new_media_workflow_job(workflow, trigger_key=trigger),
    )


def test_tuner_workflow_is_typed_and_keeps_credentials_as_references():
    workflow = definition()

    encoded = workflow.to_dict()
    assert encoded["capture_kind"] == "tuner_record"
    assert encoded["bindings"][0]["credential_ref"] == "secret://household/tuners/living-room"
    assert "password" not in repr(encoded)
    assert [step["kind"] for step in encoded["steps"]] == [
        "capture", "process", "index", "sharing", "serve",
    ]


def test_workflow_rejects_a_step_that_escalates_its_bound_scopes():
    original = definition()
    steps = list(original.steps)
    steps[0] = replace(steps[0], required_scopes=frozenset({"tuner:record", "tuner:configure"}))

    with pytest.raises(MediaWorkflowError, match="beyond its binding"):
        replace(original, steps=tuple(steps))


def test_workflow_rejects_inline_provider_credentials():
    step = definition().steps[0]
    with pytest.raises(MediaWorkflowError, match="credential material"):
        replace(
            step,
            config={"channel_id": "channel-7", "api_token": "secret-value"},
        )


def test_workflow_rejects_implicit_sharing_and_non_tuner_capture():
    original = definition()
    with pytest.raises(MediaWorkflowError, match="independently evaluated"):
        replace(original.steps[3], sharing_policy_ref=None)

    with pytest.raises(MediaWorkflowError, match="tuner capture profile"):
        replace(original, capture_kind=MediaCaptureKind.device_capture)


def test_workflow_rejects_forward_or_missing_step_inputs():
    original = definition()
    steps = list(original.steps)
    steps[1] = replace(steps[1], input_step_ids=("catalog",))

    with pytest.raises(MediaWorkflowError, match="earlier steps"):
        replace(original, steps=tuple(steps))


def test_tuner_workflow_requires_one_off_utc_recording_request():
    original = definition()
    steps = list(original.steps)
    steps[0] = replace(steps[0], config={"channel_id": "channel-7", "duration_seconds": 1800})
    with pytest.raises(MediaWorkflowError, match="start_utc"):
        replace(original, steps=tuple(steps))

    steps[0] = replace(original.steps[0], config={
        "channel_id": "channel-7", "start_utc": "2026-12-14T08:00:00Z",
        "duration_seconds": 1800, "recurrence": "daily",
    })
    with pytest.raises(MediaWorkflowError, match="one-off"):
        replace(original, steps=tuple(steps))


def test_workflow_config_is_deeply_immutable_and_copied_on_input():
    original = definition()
    mutable_config = {"channel_id": "channel-7", "metadata": {"tags": ["news"]}}
    capture = replace(original.steps[0], config=mutable_config)
    mutable_config["metadata"]["tags"].append("changed")

    assert capture.to_dict()["config"]["metadata"]["tags"] == ["news"]
    with pytest.raises(TypeError):
        capture.config["channel_id"] = "other-channel"


def test_workflow_job_is_idempotent_durable_and_scope_checked(tmp_path):
    index = MediaIndex(tmp_path / "media.sqlite")
    workflow = definition()
    job = new_media_workflow_job(workflow, trigger_key="recording:channel-7:2026-12-14T08:00Z")
    persisted = index.create_media_workflow_job(job)
    assert index.create_media_workflow_job(job) == persisted

    artifact = MediaWorkflowArtifact(
        artifact_id="capture-1", uri="file:///media/capture.ts", sha256="a" * 64,
        size_bytes=1024, media_type="video/mp2t", source_binding_id="living-room-tuner",
        source_revision="capture:channel-7:2026-12-14T08:00Z",
    )
    checkpoint = MediaWorkflowStepCheckpoint(
        step_id="record", state=MediaWorkflowStepState.succeeded, attempt=1,
        outputs=(artifact,), evidence={"tuner_id": "adapter-0/frontend-1"},
    )
    advanced = replace(
        persisted, state=MediaWorkflowJobState.running, next_step=1,
        checkpoints=(checkpoint,), revision=persisted.revision + 1,
    )
    indexed = index.checkpoint_media_workflow_job(advanced, expected_revision=0)
    backup = index.backup(tmp_path / "media-backup.sqlite")
    restored = MediaIndex(backup).get_media_workflow_job(job.job_id)
    assert restored == indexed
    assert restored is not None and restored.checkpoints[0].outputs[0].sha256 == "a" * 64

    with pytest.raises(CatalogError, match="another worker"):
        index.checkpoint_media_workflow_job(advanced, expected_revision=0)
    with pytest.raises(CatalogError, match="principal scope"):
        index.request_media_workflow_cancel(job.job_id, principal_scope="household:other")
    cancelled = index.request_media_workflow_cancel(
        job.job_id, principal_scope=workflow.principal_scope,
    )
    assert cancelled.cancel_requested and cancelled.revision == 2


class FakeRuntime:
    def __init__(self):
        self.available = True
        self.deny_step = None
        self.deny_policy = False
        self.exhaust = False
        self.authorized = []
        self.executed = []
        self.evaluated_policies = []
        self.released = []
        self.partial_step = None
        self.cancel_on = None
        self.index = None

    def resolve_binding(self, binding_id):
        source = next(binding for binding in definition().bindings if binding.binding_id == binding_id)
        return RuntimeMediaBinding(
            source.binding_id, source.provider, source.resource_id, source.scopes,
            revision="device-rev-1", available=self.available,
        )

    def authorize_step(self, principal_scope, step, binding):
        self.authorized.append(step.step_id)
        return step.step_id != self.deny_step

    def admit_resources(self, step, *, input_bytes):
        return not self.exhaust

    def execute_step(self, job_id, step, inputs, binding, *, deadline_monotonic, cancelled):
        self.executed.append(step.step_id)
        if step.step_id == self.partial_step:
            raise MediaWorkflowPartialError(
                "encoder stopped after staging a recoverable partial output",
                outputs=inputs, evidence={"partial_bytes": sum(item.size_bytes for item in inputs)},
            )
        if step.step_id == "record":
            output = MediaWorkflowArtifact(
                artifact_id="capture-1", uri="file:///media/capture.ts", sha256="a" * 64,
                size_bytes=1024, media_type="video/mp2t", source_binding_id=binding.binding_id,
                source_revision=binding.revision,
            )
            if self.cancel_on == step.step_id:
                self.index.request_media_workflow_cancel(
                    job_id, principal_scope="household:alpha",
                )
            return MediaWorkflowStepResult((output,), {"tuner_revision": binding.revision})
        if step.step_id == "normalize":
            output = MediaWorkflowArtifact(
                artifact_id="normalized-1", uri="file:///media/capture.mp4", sha256="b" * 64,
                size_bytes=900, media_type="video/mp4", source_binding_id=inputs[0].source_binding_id,
                source_revision=inputs[0].source_revision, parent_sha256s=(inputs[0].sha256,),
            )
            return MediaWorkflowStepResult((output,), {"transform": "remux"})
        return MediaWorkflowStepResult(inputs, {"published_step": step.step_id})

    def evaluate_sharing_policy(self, principal_scope, policy_ref, artifacts):
        self.evaluated_policies.append((principal_scope, policy_ref))
        return not self.deny_policy

    def release_resources(self, job_id, step_id):
        self.released.append(step_id)


def test_workflow_runtime_executes_and_checkpoints_each_stage(tmp_path):
    index = MediaIndex(tmp_path / "media.sqlite")
    workflow = definition()
    job = index.create_media_workflow_job(
        new_media_workflow_job(workflow, trigger_key="recording:run-1"),
    )
    runtime = FakeRuntime()

    completed = run_media_workflow_job(
        index, job.job_id, runtime, principal_scope=workflow.principal_scope,
    )

    assert completed.state == MediaWorkflowJobState.completed, completed.error
    assert completed.next_step == len(workflow.steps)
    assert [item.state for item in completed.checkpoints] == [
        MediaWorkflowStepState.succeeded,
    ] * 5
    assert runtime.executed == [step.step_id for step in workflow.steps]
    assert runtime.evaluated_policies == [
        (workflow.principal_scope, "policy://household/recordings"),
    ]
    assert MediaIndex(index.path).get_media_workflow_job(job.job_id) == completed


def test_workflow_runtime_resumes_unavailable_bound_tuner_without_replaying_checkpoint(tmp_path):
    index = MediaIndex(tmp_path / "media.sqlite")
    workflow = definition()
    job = index.create_media_workflow_job(
        new_media_workflow_job(workflow, trigger_key="recording:run-2"),
    )
    runtime = FakeRuntime()
    runtime.available = False

    partial = run_media_workflow_job(
        index, job.job_id, runtime, principal_scope=workflow.principal_scope,
    )
    assert partial.state == MediaWorkflowJobState.partial
    assert partial.next_step == 0
    assert partial.checkpoints[0].state == MediaWorkflowStepState.partial
    assert runtime.executed == []

    runtime.available = True
    resumed = resume_media_workflow_job(
        index, job.job_id, principal_scope=workflow.principal_scope,
    )
    completed = run_media_workflow_job(
        index, resumed.job_id, runtime, principal_scope=workflow.principal_scope,
    )
    assert completed.state == MediaWorkflowJobState.completed, completed.error
    assert completed.checkpoints[0].attempt == 2
    assert runtime.executed[0] == "record"


def test_workflow_runtime_stops_before_output_when_independent_authorization_denies(tmp_path):
    index = MediaIndex(tmp_path / "media.sqlite")
    workflow = definition()
    job = index.create_media_workflow_job(
        new_media_workflow_job(workflow, trigger_key="recording:run-3"),
    )
    runtime = FakeRuntime()
    runtime.deny_step = "authorize"

    failed = run_media_workflow_job(
        index, job.job_id, runtime, principal_scope=workflow.principal_scope,
    )
    assert failed.state == MediaWorkflowJobState.failed, failed.error
    assert failed.next_step == 3
    assert runtime.executed == ["record", "normalize", "catalog"]
    assert runtime.evaluated_policies == []
    assert "deliver" not in runtime.executed


def test_workflow_runtime_stops_when_the_separate_sharing_policy_denies(tmp_path):
    index = MediaIndex(tmp_path / "media.sqlite")
    workflow = definition()
    job = index.create_media_workflow_job(
        new_media_workflow_job(workflow, trigger_key="recording:run-policy-denied"),
    )
    runtime = FakeRuntime()
    runtime.deny_policy = True

    failed = run_media_workflow_job(
        index, job.job_id, runtime, principal_scope=workflow.principal_scope,
    )

    assert failed.state == MediaWorkflowJobState.failed
    assert runtime.evaluated_policies == [
        (workflow.principal_scope, "policy://household/recordings"),
    ]
    assert "deliver" not in runtime.executed


def test_workflow_artifacts_cannot_persist_signed_or_credentialed_uris():
    with pytest.raises(MediaWorkflowError, match="query tokens"):
        MediaWorkflowArtifact(
            artifact_id="signed", uri="https://media.invalid/file.m3u8?token=secret",
            sha256="a" * 64, size_bytes=1, media_type="application/vnd.apple.mpegurl",
            source_binding_id="provider", source_revision="rev-1",
        )


def test_single_tuner_overlap_is_durable_visible_and_never_preempts(tmp_path):
    index = MediaIndex(tmp_path / "media.sqlite")
    first = create_scheduled_tuner_job(index, trigger="recording:first")
    second = create_scheduled_tuner_job(
        index, scope="household:beta", trigger="recording:second",
        start="2026-12-14T08:15:00Z",
    )
    scheduled_at = datetime.fromisoformat("2026-12-13T23:00:00+00:00")

    accepted = index.reserve_tuner_for_workflow_job(
        first.job_id, principal_scope=first.principal_scope, at=scheduled_at,
    )
    conflict = index.reserve_tuner_for_workflow_job(
        second.job_id, principal_scope=second.principal_scope, at=scheduled_at,
    )

    assert accepted.state == TunerReservationState.scheduled
    assert accepted.guide_revision == "guide-rev-4"
    assert accepted.retention_until == datetime.fromisoformat("2027-01-14T08:30:00+00:00")
    assert conflict.state == TunerReservationState.conflict
    assert conflict.conflict_count == 1
    assert index.reserve_tuner_for_workflow_job(
        second.job_id, principal_scope=second.principal_scope, at=scheduled_at,
    ) == conflict
    assert [item.state for item in index.list_tuner_reservations(
        accepted.tuner_id, start=accepted.start_utc, end=conflict.end_utc,
    )] == [TunerReservationState.scheduled, TunerReservationState.conflict]
    assert len(index.list_tuner_reservations(
        accepted.tuner_id, start=accepted.start_utc, end=conflict.end_utc,
        principal_scope=first.principal_scope,
    )) == 1
    snapshot = index.backup(tmp_path / "tuner-backup.sqlite")
    restored = MediaIndex(snapshot)
    assert [item.state for item in restored.list_tuner_reservations(
        accepted.tuner_id, start=accepted.start_utc, end=conflict.end_utc,
    )] == [TunerReservationState.scheduled, TunerReservationState.conflict]

    cancelled_job = index.request_media_workflow_cancel(
        first.job_id, principal_scope=first.principal_scope, at=scheduled_at,
    )
    cancelled = index.get_tuner_reservation(first.job_id, principal_scope=first.principal_scope)
    reconsidered = index.reconsider_tuner_conflict(
        second.job_id, principal_scope=second.principal_scope,
        expected_revision=0, at=scheduled_at,
    )
    assert cancelled_job.state == MediaWorkflowJobState.cancelled
    assert cancelled is not None and cancelled.state == TunerReservationState.cancelled
    assert reconsidered.state == TunerReservationState.scheduled
    assert reconsidered.conflict_count == 0


def test_tuner_recording_transitions_enforce_window_and_report_missed_job(tmp_path):
    index = MediaIndex(tmp_path / "media.sqlite")
    job = create_scheduled_tuner_job(index, trigger="recording:window")
    reservation = index.reserve_tuner_for_workflow_job(
        job.job_id, principal_scope=job.principal_scope,
        at=datetime.fromisoformat("2026-12-13T23:00:00+00:00"),
    )
    remapped = index.update_tuner_reservation_guide(
        job.job_id, principal_scope=job.principal_scope,
        channel_id="channel-7-new", guide_revision="guide-rev-5",
        expected_revision=reservation.revision,
        at=datetime.fromisoformat("2026-12-14T07:00:00+00:00"),
    )
    assert remapped.channel_id == "channel-7-new"
    assert remapped.guide_revision == "guide-rev-5"
    with pytest.raises(CatalogError, match="scheduled window"):
        index.transition_tuner_reservation(
            job.job_id, principal_scope=job.principal_scope,
            state=TunerReservationState.recording, expected_revision=remapped.revision,
            at=datetime.fromisoformat("2026-12-14T07:59:59+00:00"),
        )
    started = index.transition_tuner_reservation(
        job.job_id, principal_scope=job.principal_scope,
        state=TunerReservationState.recording, expected_revision=remapped.revision,
        at=remapped.start_utc,
    )
    with pytest.raises(CatalogError, match="before a scheduled recording starts"):
        index.update_tuner_reservation_guide(
            job.job_id, principal_scope=job.principal_scope,
            channel_id="channel-7-late", guide_revision="guide-rev-6",
            expected_revision=started.revision, at=started.start_utc,
        )
    completed = index.transition_tuner_reservation(
        job.job_id, principal_scope=job.principal_scope,
        state=TunerReservationState.completed, expected_revision=started.revision,
        at=remapped.end_utc,
    )
    assert completed.state == TunerReservationState.completed
    assert index.list_tuner_retention_due(
        at=datetime.fromisoformat("2027-01-14T08:29:59+00:00"),
        principal_scope=job.principal_scope,
    ) == []
    assert index.list_tuner_retention_due(
        at=datetime.fromisoformat("2027-01-14T08:30:00+00:00"),
        principal_scope=job.principal_scope,
    ) == [completed]

    missed_job = create_scheduled_tuner_job(index, trigger="recording:missed", start="2026-12-15T08:00:00Z")
    missed_reservation = index.reserve_tuner_for_workflow_job(
        missed_job.job_id, principal_scope=missed_job.principal_scope,
        at=datetime.fromisoformat("2026-12-13T23:00:00+00:00"),
    )
    missed = index.transition_tuner_reservation(
        missed_job.job_id, principal_scope=missed_job.principal_scope,
        state=TunerReservationState.missed, expected_revision=missed_reservation.revision,
        at=datetime.fromisoformat("2026-12-15T08:30:00+00:00"),
    )
    assert missed.state == TunerReservationState.missed


def test_single_tuner_concurrent_requests_have_one_winner(tmp_path):
    index = MediaIndex(tmp_path / "media.sqlite")
    first = create_scheduled_tuner_job(index, trigger="recording:concurrent-a")
    second = create_scheduled_tuner_job(
        index, trigger="recording:concurrent-b", start="2026-12-14T08:10:00Z",
    )
    barrier = Barrier(2)

    def reserve(job):
        barrier.wait(timeout=3)
        return index.reserve_tuner_for_workflow_job(
            job.job_id, principal_scope=job.principal_scope,
            at=datetime.fromisoformat("2026-12-13T23:00:00+00:00"),
        )

    with ThreadPoolExecutor(max_workers=2) as workers:
        results = list(workers.map(reserve, (first, second)))
    assert sorted(item.state.value for item in results) == ["conflict", "scheduled"]


def test_workflow_runtime_checkpoints_partial_processing_for_explicit_resume(tmp_path):
    index = MediaIndex(tmp_path / "media.sqlite")
    workflow = definition()
    job = index.create_media_workflow_job(
        new_media_workflow_job(workflow, trigger_key="recording:run-4"),
    )
    runtime = FakeRuntime()
    runtime.partial_step = "normalize"

    partial = run_media_workflow_job(
        index, job.job_id, runtime, principal_scope=workflow.principal_scope,
    )
    assert partial.state == MediaWorkflowJobState.partial
    assert partial.next_step == 1
    assert partial.checkpoints[1].state == MediaWorkflowStepState.partial
    assert partial.checkpoints[1].outputs[0].sha256 == "a" * 64

    runtime.partial_step = None
    resumed = resume_media_workflow_job(index, job.job_id, principal_scope=workflow.principal_scope)
    completed = run_media_workflow_job(
        index, resumed.job_id, runtime, principal_scope=workflow.principal_scope,
    )
    assert completed.state == MediaWorkflowJobState.completed
    assert completed.checkpoints[1].attempt == 2


def test_workflow_runtime_records_resource_exhaustion_and_cancellation(tmp_path):
    workflow = definition()
    index = MediaIndex(tmp_path / "media.sqlite")
    job = index.create_media_workflow_job(
        new_media_workflow_job(workflow, trigger_key="recording:run-5"),
    )
    runtime = FakeRuntime()
    runtime.exhaust = True
    partial = run_media_workflow_job(index, job.job_id, runtime, principal_scope=workflow.principal_scope)
    assert partial.state == MediaWorkflowJobState.partial
    assert "budget" in partial.error
    assert runtime.executed == []

    cancel_index = MediaIndex(tmp_path / "cancel.sqlite")
    capture_start = datetime.now(timezone.utc) - timedelta(seconds=5)
    cancel_job = create_scheduled_tuner_job(
        cancel_index, trigger="recording:run-6", start=capture_start.isoformat(),
    )
    reservation = cancel_index.reserve_tuner_for_workflow_job(
        cancel_job.job_id, principal_scope=workflow.principal_scope,
        at=capture_start - timedelta(days=1),
    )
    cancel_index.transition_tuner_reservation(
        cancel_job.job_id, principal_scope=workflow.principal_scope,
        state=TunerReservationState.recording, expected_revision=reservation.revision,
        at=reservation.start_utc,
    )
    cancelling_runtime = FakeRuntime()
    cancelling_runtime.cancel_on = "record"
    cancelling_runtime.index = cancel_index
    cancelled = run_media_workflow_job(
        cancel_index, cancel_job.job_id, cancelling_runtime,
        principal_scope=workflow.principal_scope,
    )
    assert cancelled.state == MediaWorkflowJobState.cancelled
    assert cancelled.checkpoints[0].state == MediaWorkflowStepState.succeeded
    assert cancelled.cancel_requested
    assert cancel_index.get_tuner_reservation(
        cancel_job.job_id, principal_scope=workflow.principal_scope,
    ).state == TunerReservationState.completed


def test_media_workflow_scheduler_finds_due_jobs_and_marks_expired_reservations(tmp_path):
    index = MediaIndex(tmp_path / "scheduler.sqlite")
    due = create_scheduled_tuner_job(
        index, trigger="recording:due", start="2026-12-14T08:00:00Z",
    )
    due_reservation = index.reserve_tuner_for_workflow_job(
        due.job_id, principal_scope=due.principal_scope,
        at=datetime.fromisoformat("2026-12-13T23:00:00+00:00"),
    )
    conflicted = create_scheduled_tuner_job(
        index, trigger="recording:conflicted", start="2026-12-14T08:00:00Z",
    )
    conflict_reservation = index.reserve_tuner_for_workflow_job(
        conflicted.job_id, principal_scope=conflicted.principal_scope,
        at=datetime.fromisoformat("2026-12-13T23:00:00+00:00"),
    )
    assert conflict_reservation.state == TunerReservationState.conflict

    jobs = index.runnable_media_workflow_jobs(
        at=datetime.fromisoformat("2026-12-14T08:01:00+00:00"),
    )
    assert [job.job_id for job in jobs] == [due.job_id]

    running = replace(
        due, state=MediaWorkflowJobState.running, revision=due.revision + 1,
    )
    index.checkpoint_media_workflow_job(running, expected_revision=due.revision)
    assert [job.job_id for job in index.runnable_media_workflow_jobs(
        at=datetime.fromisoformat("2026-12-13T23:00:00+00:00"),
    )] == [due.job_id]

    recovered = index.runnable_media_workflow_jobs(
        at=datetime.fromisoformat("2026-12-14T08:31:00+00:00"),
    )
    assert [job.job_id for job in recovered] == [due.job_id]
    assert index.get_tuner_reservation(
        due.job_id, principal_scope=due.principal_scope,
    ).state == TunerReservationState.missed
    assert index.get_tuner_reservation(
        conflicted.job_id, principal_scope=conflicted.principal_scope,
    ).state == TunerReservationState.conflict


def test_media_workflow_worker_lease_serializes_workers_and_recovers_after_expiry(tmp_path):
    index = MediaIndex(tmp_path / "leases.sqlite")
    job = index.create_media_workflow_job(
        new_media_workflow_job(definition(), trigger_key="recording:leased"),
    )
    acquired_at = datetime.fromisoformat("2026-12-13T23:00:00+00:00")

    assert index.acquire_media_workflow_lease(
        job.job_id, owner_id="worker-a", at=acquired_at,
    )
    assert not index.acquire_media_workflow_lease(
        job.job_id, owner_id="worker-b", at=acquired_at + timedelta(seconds=30),
    )
    assert index.renew_media_workflow_lease(
        job.job_id, owner_id="worker-a", at=acquired_at + timedelta(seconds=30),
    )
    reopened = MediaIndex(index.path)
    assert not reopened.acquire_media_workflow_lease(
        job.job_id, owner_id="worker-b", at=acquired_at + timedelta(seconds=30),
    )
    assert not reopened.renew_media_workflow_lease(
        job.job_id, owner_id="worker-b", at=acquired_at + timedelta(seconds=30),
    )
    assert reopened.acquire_media_workflow_lease(
        job.job_id, owner_id="worker-b", at=acquired_at + timedelta(seconds=91),
    )
    assert not reopened.release_media_workflow_lease(job.job_id, owner_id="worker-a")
    assert reopened.release_media_workflow_lease(job.job_id, owner_id="worker-b")


def test_media_workflow_worker_lease_has_one_concurrent_owner(tmp_path):
    index = MediaIndex(tmp_path / "lease-race.sqlite")
    job = index.create_media_workflow_job(
        new_media_workflow_job(definition(), trigger_key="recording:lease-race"),
    )
    barrier = Barrier(2)
    acquired_at = datetime.fromisoformat("2026-12-13T23:00:00+00:00")

    def acquire(owner):
        barrier.wait(timeout=3)
        return index.acquire_media_workflow_lease(
            job.job_id, owner_id=owner, at=acquired_at,
        )

    with ThreadPoolExecutor(max_workers=2) as workers:
        results = list(workers.map(acquire, ("worker-a", "worker-b")))
    assert sorted(results) == [False, True]


def test_boundary_mediaworkflowartifact_size_bytes():
    value = MediaWorkflowArtifact(artifact_id='capture-1', uri='file:///media/capture.ts', sha256='aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', media_type='video/mp2t', source_binding_id='living-room-tuner', source_revision='capture:channel-7:2026-12-14T08:00Z', size_bytes=0)
    assert value.size_bytes == 0
    with pytest.raises(ValueError):
        MediaWorkflowArtifact(artifact_id='capture-1', uri='file:///media/capture.ts', sha256='aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', media_type='video/mp2t', source_binding_id='living-room-tuner', source_revision='capture:channel-7:2026-12-14T08:00Z', size_bytes=-1)
