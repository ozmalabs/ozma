from dataclasses import replace
from datetime import datetime, timedelta, timezone
import hashlib
import json
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace

import pytest

from controller.media_index import CatalogError, MediaIndex, ProviderMediaItem
from controller.delivery_offers import (
    DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness,
    OfferRequest,
)
from controller.media_optimization import (
    OptimizationJobState,
    new_optimization_job,
)
from controller.media_optimization_worker import run_optimization_job
from controller.media_optimization_worker import run_optimization_batch
from controller.media_optimization_worker import OptimizationCancelled


def make_job(tmp_path, *, codec_target="av1"):
    source = tmp_path / "source.mp4"
    source.write_bytes(b"source-media" * 10)
    staging = tmp_path / "staging"
    staging.mkdir()
    destination = tmp_path / "library"
    destination.mkdir()
    return new_optimization_job(
        principal_scope="viewer:test", work_id="work:one", policy_id="policy:small-centre",
        policy_revision="rev:4", source_revision="asset:revision:1", source_path=source,
        source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(), staging_root=staging,
        destination_root=destination, relative_destination="work/optimized.mp4",
        target_video_codec=codec_target,
    )


def make_index(database, job):
    index = MediaIndex(database)
    index.configure_placement_capacity(
        job.destination_root, capacity_bytes=job.max_output_bytes * 2,
    )
    return index


def make_authorized_job(tmp_path, *, grant_id="grant:source"):
    job = make_job(tmp_path)
    (job.destination_root / "work").mkdir()
    now = datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=job.source_revision,
        observed_at=now,
        reference="jellyfin:source-item:source-1",
        provider_item_id="source-item",
        content_sha256=job.source_sha256,
        destination_path_sha256=hashlib.sha256(str(job.source_path.resolve()).encode()).hexdigest(),
        video_codec="h264", width=1920, height=1080,
    )
    offer = DeliveryOffer(
        offer_id="offer:source", work_id=job.work_id, edition_id="edition:source",
        rendition_id="rendition:h264", provider="jellyfin", provider_item_id="source-item",
        principal_scope=job.principal_scope, source_revision=job.source_revision,
        readiness=OfferReadiness.ready, observed_at=now, width=1920, height=1080,
        video_codec="h264", verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id=grant_id, offer_id=offer.offer_id, principal_scope=job.principal_scope,
        permissions=frozenset({"playback.read"}),
    )
    job = new_optimization_job(
        principal_scope=job.principal_scope, work_id=job.work_id,
        policy_id=job.policy_id, policy_revision=job.policy_revision,
        source_revision=job.source_revision, source_path=job.source_path,
        source_sha256=job.source_sha256, source_offer_id=offer.offer_id,
        source_grant_id=grant.grant_id, staging_root=job.staging_root,
        destination_root=job.destination_root, relative_destination=job.relative_destination,
        target_video_codec=job.target_video_codec,
    )
    return job, offer, grant, now


def store_authorized_source(index, offer, grant, at):
    index.sync("jellyfin", offer.principal_scope, [ProviderMediaItem(
        provider="jellyfin", provider_item_id=offer.provider_item_id,
        principal_scope=offer.principal_scope, title="Source", media_type="movie",
        release_year=2025, provider_ids={}, raw_reference={"Id": offer.provider_item_id},
        source_revision=offer.source_revision, observed_at=at.isoformat(),
    )], cursor="source-snapshot", completed=True, full_scan=True)
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)


def test_bound_optimization_requires_current_source_grant_at_claim_and_heartbeat(tmp_path):
    job, offer, grant, now = make_authorized_job(tmp_path)
    index = make_index(tmp_path / "catalog.sqlite", job)
    store_authorized_source(index, offer, grant, now)
    index.create_optimization_job(job)
    running = index.mark_optimization_running(job.job_id, at=now)
    assert running.source_offer_id == offer.offer_id
    assert running.source_grant_id == grant.grant_id

    revoked_at = now + timedelta(seconds=1)
    assert index.revoke_offer_grant(job.principal_scope, grant.grant_id, at=revoked_at)
    with pytest.raises(CatalogError, match="stale, unauthorized"):
        index.touch_optimization_running(job.job_id, at=revoked_at + timedelta(seconds=1))


def test_revoked_source_grant_prevents_optimization_claim_and_publication(tmp_path):
    job, offer, grant, now = make_authorized_job(tmp_path)
    index = make_index(tmp_path / "catalog.sqlite", job)
    store_authorized_source(index, offer, grant, now)
    index.create_optimization_job(job)
    index.revoke_offer_grant(job.principal_scope, grant.grant_id, at=now)
    with pytest.raises(CatalogError, match="stale, unauthorized"):
        index.mark_optimization_running(job.job_id, at=now + timedelta(seconds=2))


def test_policy_batch_permanently_rejects_revoked_source_and_releases_unused_capacity(tmp_path):
    job, offer, grant, now = make_authorized_job(tmp_path)
    index = make_index(tmp_path / "catalog.sqlite", job)
    store_authorized_source(index, offer, grant, now)
    index.create_optimization_job(job)
    index.revoke_offer_grant(job.principal_scope, grant.grant_id, at=now)

    report = run_optimization_batch(
        index, ffmpeg=sys.executable, ffprobe=sys.executable,
        vmaf=sys.executable, model=sys.executable, now=now + timedelta(seconds=2),
    )
    assert report["rejected"] == 1
    rejected = index.get_optimization_job(job.job_id)
    assert rejected is not None and rejected.state == OptimizationJobState.rejected
    assert index.placement_capacity_usage(job.destination_root)["reserved_bytes"] == 0
    assert run_optimization_batch(
        index, ffmpeg=sys.executable, ffprobe=sys.executable,
        vmaf=sys.executable, model=sys.executable, now=now + timedelta(minutes=10),
    )["examined"] == 0


def test_durable_optimization_job_is_idempotent_and_published_only_after_hash_readback(tmp_path):
    job = make_job(tmp_path)
    index = make_index(tmp_path / "catalog.sqlite", job)
    created = index.create_optimization_job(job)
    assert index.create_optimization_job(job).job_id == created.job_id
    usage = index.placement_capacity_usage(job.destination_root)
    assert usage["reserved_bytes"] == job.max_output_bytes
    running = index.mark_optimization_running(created.job_id)
    assert running.attempts == 1
    candidate_bytes = b"candidate"
    (job.staging_root / f".{job.job_id}.candidate.mp4").write_bytes(candidate_bytes)
    qualified = index.record_optimization_assessment(
        created.job_id,
        {
            "disposition": "accepted",
            "size_savings_fraction": 1 - len(candidate_bytes) / job.expected_size_bytes,
            "mean_vmaf": 97.0,
        },
        candidate_sha256=hashlib.sha256(candidate_bytes).hexdigest(),
    )
    assert qualified.state == OptimizationJobState.qualified
    with pytest.raises(CatalogError, match="unavailable"):
        index.mark_optimization_published(created.job_id)

    destination = job.destination_root / job.relative_destination
    destination.parent.mkdir()
    destination.write_bytes(b"candidate")
    published = index.mark_optimization_published(created.job_id)
    assert published.state == OptimizationJobState.published
    assert published.candidate_sha256 == hashlib.sha256(b"candidate").hexdigest()
    usage = index.placement_capacity_usage(job.destination_root)
    assert usage["reserved_bytes"] == len(candidate_bytes)
    assert usage["committed_bytes"] == len(candidate_bytes)


def test_optimization_offer_requires_matching_readback_and_publishes_atomically(tmp_path):
    job = make_job(tmp_path)
    index = make_index(tmp_path / "catalog.sqlite", job)
    index.create_optimization_job(job)
    index.mark_optimization_running(job.job_id)
    candidate = b"published optimized rendition"
    candidate_hash = hashlib.sha256(candidate).hexdigest()
    (job.staging_root / f".{job.job_id}.candidate.mp4").write_bytes(candidate)
    index.record_optimization_assessment(
        job.job_id,
        {
            "disposition": "accepted",
            "size_savings_fraction": 1 - len(candidate) / job.expected_size_bytes,
            "mean_vmaf": 97.0,
        },
        candidate_sha256=candidate_hash,
    )
    destination = job.destination_root / job.relative_destination
    destination.parent.mkdir()
    destination.write_bytes(candidate)
    index.mark_optimization_published(job.job_id)

    now = datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=job.source_revision,
        observed_at=now,
        reference="jellyfin:item-1:source-1",
        location_id="http://jellyfin.local",
        provider_item_id="item-1",
        content_sha256=candidate_hash,
        destination_path_sha256=hashlib.sha256(str(destination.resolve()).encode()).hexdigest(),
        video_codec="av1", width=1920, height=1080,
    )
    offer = DeliveryOffer(
        offer_id="offer:optimized-1", work_id=job.work_id, edition_id="edition:1",
        rendition_id="rendition:av1-1080p", provider="jellyfin",
        provider_item_id="item-1", principal_scope=job.principal_scope,
        source_revision=job.source_revision, readiness=OfferReadiness.ready,
        observed_at=now, width=1920, height=1080, video_codec="av1",
        verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant:optimized-1", offer_id=offer.offer_id,
        principal_scope=job.principal_scope, permissions=frozenset({"playback.read"}),
    )

    wrong_evidence = replace(evidence, content_sha256="0" * 64)
    wrong_offer = replace(offer, verified_readiness_evidence=wrong_evidence)
    with pytest.raises(CatalogError, match="readback does not match"):
        index.publish_optimization_offer(job.job_id, wrong_evidence, wrong_offer, grant, at=now)
    request = OfferRequest(work_id=job.work_id, principal_scope=job.principal_scope)
    assert index.select_delivery_offer(request, at=now) is None

    published = index.publish_optimization_offer(job.job_id, evidence, offer, grant, at=now)
    assert published.state == OptimizationJobState.published
    assert index.publish_optimization_offer(job.job_id, evidence, offer, grant, at=now) == published
    selected = index.select_delivery_offer(request, at=now)
    assert selected is not None
    assert selected.offer.rendition_id == "rendition:av1-1080p"


def test_optimization_admission_reserves_capacity_and_rejects_overcommit(tmp_path):
    job = make_job(tmp_path)
    index = MediaIndex(tmp_path / "catalog.sqlite")
    index.configure_placement_capacity(
        job.destination_root, capacity_bytes=job.max_output_bytes - 1,
    )
    with pytest.raises(CatalogError, match="exceeds the configured destination capacity"):
        index.create_optimization_job(job)
    assert index.get_optimization_job(job.job_id) is None


def test_optimization_recovery_requires_an_explicit_stale_cutoff(tmp_path):
    job = make_job(tmp_path)
    index = make_index(tmp_path / "catalog.sqlite", job)
    index.create_optimization_job(job)
    started = datetime(2026, 12, 12, tzinfo=timezone.utc)
    index.mark_optimization_running(job.job_id, at=started)
    heartbeat_at = started + timedelta(minutes=5)
    index.touch_optimization_running(job.job_id, at=heartbeat_at)

    assert index.list_stale_optimization_jobs(before=started + timedelta(minutes=4)) == []
    assert index.list_stale_optimization_jobs(before=started + timedelta(minutes=6)) == [
        index.get_optimization_job(job.job_id)
    ]
    with pytest.raises(CatalogError, match="already active"):
        index.mark_optimization_running(job.job_id, at=started + timedelta(minutes=1))
    with pytest.raises(CatalogError, match="already active"):
        index.mark_optimization_running(
            job.job_id, at=started + timedelta(minutes=7),
            recover_before=started + timedelta(minutes=4),
        )
    recovered = index.mark_optimization_running(
        job.job_id, at=started + timedelta(minutes=7),
        recover_before=started + timedelta(minutes=6),
    )
    assert recovered.state == OptimizationJobState.running
    assert recovered.attempts == 2


def test_optimization_cancellation_is_limited_to_never_started_jobs(tmp_path, monkeypatch, capsys):
    job = make_job(tmp_path)
    database = tmp_path / "catalog.sqlite"
    index = make_index(database, job)
    index.create_optimization_job(job)
    import sys
    import controller.media_optimization_worker as worker

    monkeypatch.setattr(sys, "argv", [
        "media_optimization_worker", "--database", str(database),
        "--cancel-job-id", job.job_id,
    ])
    worker.main()
    assert '"cancel_requested": false' in capsys.readouterr().out
    cancelled = index.get_optimization_job(job.job_id)
    assert cancelled.state == OptimizationJobState.cancelled
    with pytest.raises(CatalogError, match="cancelled"):
        index.mark_optimization_running(job.job_id)

    second_root = tmp_path / "second"
    second_root.mkdir()
    active_job = make_job(second_root)
    index.configure_placement_capacity(
        active_job.destination_root, capacity_bytes=active_job.max_output_bytes * 2,
    )
    index.create_optimization_job(active_job)
    index.mark_optimization_running(active_job.job_id)
    with pytest.raises(CatalogError, match="never-started"):
        index.cancel_planned_optimization_job(active_job.job_id)


def test_cancellation_request_cleans_staging_before_releasing_capacity(tmp_path):
    index_job = make_job(tmp_path)
    index = make_index(tmp_path / "catalog.sqlite", index_job)
    (index_job.destination_root / "work").mkdir()
    index.create_optimization_job(index_job)
    old_start = datetime.now(timezone.utc) - timedelta(hours=1)
    index.mark_optimization_running(index_job.job_id, at=old_start)
    candidate = index_job.staging_root / f".{index_job.job_id}.candidate.mp4"
    candidate.write_bytes(b"partial candidate")
    scratch = index_job.staging_root / f".ozma-vmaf-{index_job.job_id}-interrupted"
    scratch.mkdir()
    (scratch / "partial.y4m").write_bytes(b"partial")

    requested = index.request_optimization_cancel(
        index_job.job_id, at=old_start + timedelta(minutes=1),
    )
    assert requested.state == OptimizationJobState.running
    assert requested.cancel_requested
    assert index.placement_capacity_usage(index_job.destination_root)["reserved_bytes"] == index_job.max_output_bytes

    result = run_optimization_job(
        index, index_job.job_id, ffmpeg="unused", ffprobe="unused",
        vmaf="unused", model="unused", recover_stale_after_seconds=60,
    )
    assert result.state == OptimizationJobState.cancelled
    assert not result.cancel_requested
    assert not candidate.exists()
    assert not scratch.exists()
    assert index.placement_capacity_usage(index_job.destination_root)["reserved_bytes"] == 0


def test_tool_runner_terminates_process_when_heartbeat_observes_cancellation(monkeypatch):
    import controller.media_optimization_worker as worker

    class Process:
        def __init__(self, *_args, **_kwargs):
            self.returncode = None
            self.terminated = False

        def communicate(self, timeout):
            raise worker.subprocess.TimeoutExpired("encode", timeout)

        def terminate(self):
            self.terminated = True
            self.returncode = -15

        def wait(self, timeout=None):
            return self.returncode

        def poll(self):
            return self.returncode

    process = Process()
    ticks = iter([0.0, 31.0])
    monkeypatch.setattr(worker.subprocess, "Popen", lambda *args, **kwargs: process)
    monkeypatch.setattr(worker.time, "monotonic", lambda: next(ticks))

    with pytest.raises(OptimizationCancelled):
        worker._run(["encode"], heartbeat=lambda: (_ for _ in ()).throw(OptimizationCancelled()))
    assert process.terminated
def test_ffprobe_rejects_malformed_stream_and_chapter_shapes(monkeypatch, tmp_path):
    import controller.media_optimization_worker as worker

    monkeypatch.setattr(worker, "_run", lambda *_args, **_kwargs: subprocess.CompletedProcess(
        ["ffprobe"], 0, stdout=json.dumps({
            "streams": [{
                "codec_type": "video", "codec_name": "h264", "width": 1920,
                "height": 1080, "tags": [], "disposition": "bad",
            }],
            "chapters": [], "format": {},
        }), stderr="",
    ))
    with pytest.raises(worker.OptimizationWorkerError, match="probe output.*malformed"):
        worker._probe("ffprobe", tmp_path / "source.mkv")

    malformed_outputs = (
        "[]",
        json.dumps({"streams": ["video"], "chapters": [], "format": {}}),
        json.dumps({"streams": [{"codec_type": "video"}], "chapters": [], "format": {}}),
        json.dumps({"streams": [], "chapters": [None], "format": {}}),
        json.dumps({"streams": [], "chapters": [], "format": []}),
        json.dumps({"streams": [{"codec_type": "audio", "codec_name": "aac"}], "chapters": [], "format": {}}),
    )
    for output in malformed_outputs:
        monkeypatch.setattr(worker, "_run", lambda *_args, _output=output, **_kwargs: (
            subprocess.CompletedProcess(["ffprobe"], 0, stdout=_output, stderr="")
        ))
        with pytest.raises(worker.OptimizationWorkerError, match="probe output.*malformed"):
            worker._probe("ffprobe", tmp_path / "source.mkv")



def test_scratch_estimate_rejects_nonfinite_or_malformed_probe_values():
    import controller.media_optimization_worker as worker

    base = {
        "streams": [{
            "codec_type": "video", "width": 1920, "height": 1080,
            "avg_frame_rate": "24/1", "duration": "4",
        }],
        "format": {"duration": "4"},
    }
    assert worker._estimated_scratch_bytes(base) > 0
    for duration, rate in (("nan", "24/1"), ("inf", "24/1"), ("4", "nan/1"), ("4", "inf/1")):
        probe = {**base, "format": {"duration": duration}}
        probe["streams"] = [{**base["streams"][0], "avg_frame_rate": rate}]
        with pytest.raises(worker.OptimizationWorkerError, match="unknown for scratch-space planning"):
            worker._estimated_scratch_bytes(probe)

    malformed = {**base, "streams": [{**base["streams"][0], "width": "not-an-integer"}]}
    with pytest.raises(worker.OptimizationWorkerError, match="unknown for scratch-space planning"):
        worker._estimated_scratch_bytes(malformed)
    malformed_bool = {**base, "streams": [{**base["streams"][0], "width": True}]}
    with pytest.raises(worker.OptimizationWorkerError, match="unknown for scratch-space planning"):
        worker._estimated_scratch_bytes(malformed_bool)
    for malformed in (
        {**base, "streams": []},
        {**base, "streams": None},
        {**base, "format": []},
    ):
        with pytest.raises(worker.OptimizationWorkerError, match="unknown for scratch-space planning"):
            worker._estimated_scratch_bytes(malformed)


def test_missing_video_probe_fails_job_without_touching_source(tmp_path, monkeypatch):
    import controller.media_optimization_worker as worker

    job = make_job(tmp_path)
    (job.destination_root / "work").mkdir()
    index = make_index(tmp_path / "catalog.sqlite", job)
    index.create_optimization_job(job)
    original = job.source_path.read_bytes()
    executables = []
    for name in ("ffmpeg", "ffprobe", "vmaf"):
        path = tmp_path / name
        path.write_text("#!/bin/sh\\nexit 99\\n")
        path.chmod(0o700)
        executables.append(path)
    model = tmp_path / "model.json"
    model.write_text("{}")
    monkeypatch.setattr(worker, "_run", lambda command, **_kwargs: subprocess.CompletedProcess(
        command, 0, stdout=json.dumps({
            "streams": [{"codec_type": "audio", "codec_name": "aac"}],
            "chapters": [], "format": {},
        }), stderr="",
    ))

    with pytest.raises(worker.OptimizationWorkerError, match="probe output.*malformed"):
        run_optimization_job(
            index, job.job_id, ffmpeg=executables[0], ffprobe=executables[1],
            vmaf=executables[2], model=model,
        )

    failed = index.get_optimization_job(job.job_id)
    assert failed is not None and failed.state == OptimizationJobState.failed
    assert job.source_path.read_bytes() == original
    assert index.placement_capacity_usage(job.destination_root)["reserved_bytes"] == job.max_output_bytes



def test_staging_space_exhaustion_fails_before_encoding_and_keeps_source(tmp_path, monkeypatch):
    import controller.media_optimization_worker as worker

    job = make_job(tmp_path)
    (job.destination_root / "work").mkdir()
    index = make_index(tmp_path / "catalog.sqlite", job)
    index.create_optimization_job(job)
    original = job.source_path.read_bytes()
    executables = []
    for name in ("ffmpeg", "ffprobe", "vmaf"):
        path = tmp_path / name
        path.write_text("#!/bin/sh\nexit 99\n")
        path.chmod(0o700)
        executables.append(path)
    model = tmp_path / "model.json"
    model.write_text("{}")
    monkeypatch.setattr(worker, "_probe", lambda _binary, _path, **_kwargs: {
        "streams": [{
            "codec_type": "video", "codec_name": "h264", "width": 1920,
            "height": 1080, "avg_frame_rate": "24/1", "duration": "4",
        }],
        "chapters": [], "format": {"duration": "4"},
    })
    monkeypatch.setattr(worker.shutil, "disk_usage", lambda _path: SimpleNamespace(free=0))
    monkeypatch.setattr(worker, "_run", lambda *_args, **_kwargs: pytest.fail("encoder should not start"))

    with pytest.raises(worker.OptimizationWorkerError, match="scratch-space headroom"):
        run_optimization_job(
            index, job.job_id, ffmpeg=executables[0], ffprobe=executables[1],
            vmaf=executables[2], model=model,
        )
    failed = index.get_optimization_job(job.job_id)
    assert failed.state == OptimizationJobState.failed
    assert job.source_path.read_bytes() == original
    assert not (job.staging_root / f".{job.job_id}.candidate.mp4").exists()
    assert index.placement_capacity_usage(job.destination_root)["reserved_bytes"] == job.max_output_bytes


def test_batch_publishes_only_qualifying_candidate_and_rerun_is_idempotent(tmp_path, monkeypatch):
    import controller.media_optimization_worker as worker

    scenarios = {
        "publish": {"size": 60, "vmaf": 97.0},
        "low-savings": {"size": 100, "vmaf": 99.0},
        "dropped-audio": {"size": 60, "vmaf": 97.0, "drop_audio": True},
        "low-vmaf": {"size": 60, "vmaf": 90.0},
        "already-av1": {"size": 60, "vmaf": None, "source_av1": True},
    }
    index = MediaIndex(tmp_path / "catalog.sqlite")
    jobs = {}
    for name in scenarios:
        root = tmp_path / name
        root.mkdir()
        job = make_job(root, codec_target="av1")
        (job.destination_root / "work").mkdir()
        index.configure_placement_capacity(job.destination_root, capacity_bytes=job.max_output_bytes * 2)
        index.create_optimization_job(job)
        jobs[job.job_id] = (name, job)

    executables = []
    for name in ("ffmpeg", "ffprobe", "vmaf"):
        path = tmp_path / name
        path.write_text("#!/bin/sh\nexit 99\n")
        path.chmod(0o700)
        executables.append(path)
    model = tmp_path / "model.json"
    model.write_text("{}")
    calls = []
    active_job_id = None

    def job_id_in_name(name):
        return next((job_id for job_id in jobs if job_id in name), "")

    def probe(_binary, path, **_kwargs):
        path = Path(path)
        job_id = job_id_in_name(path.name)
        if not job_id:
            job_id = next(key for key, (_name, job) in jobs.items() if path == job.source_path)
        scenario_name, _job = jobs[job_id]
        scenario = scenarios[scenario_name]
        is_candidate = ".candidate." in path.name
        codec = "av1" if is_candidate or scenario.get("source_av1") else "h264"
        streams = [{
            "codec_type": "video", "codec_name": codec, "width": 1920, "height": 1080,
            "pix_fmt": "yuv420p", "color_primaries": "bt709", "color_transfer": "bt709",
            "color_space": "bt709", "color_range": "tv", "avg_frame_rate": "24/1",
        }]
        if not (is_candidate and scenario.get("drop_audio")):
            streams.append({
                "codec_type": "audio", "codec_name": "aac", "channels": 2,
                "sample_rate": "48000", "tags": {"language": "eng"},
                "disposition": {"forced": 0, "hearing_impaired": 0},
            })
        return {"streams": streams, "chapters": [], "format": {"duration": "4"}}

    def fake_run(command, **_kwargs):
        nonlocal active_job_id
        calls.append(command)
        if "-i" in command:
            input_path = Path(command[command.index("-i") + 1])
            active_job_id = job_id_in_name(input_path.name)
            if not active_job_id:
                active_job_id = next(
                    key for key, (_name, job) in jobs.items() if input_path == job.source_path
                )
        if "--output" in command:
            output = Path(command[command.index("--output") + 1])
            name, _job = jobs[active_job_id]
            output.write_text(json.dumps({
                "pooled_metrics": {"vmaf": {"mean": scenarios[name]["vmaf"]}},
            }))
        elif "yuv4mpegpipe" in command:
            Path(command[-1]).write_bytes(b"y4m-fixture")
        else:
            output = Path(command[-1])
            job_id = job_id_in_name(output.name)
            name, _job = jobs[job_id]
            output.write_bytes(bytes([1]) * scenarios[name]["size"])
        return subprocess.CompletedProcess(command, 0, "", "")

    monkeypatch.setattr(worker, "_probe", probe)
    monkeypatch.setattr(worker, "_run", fake_run)
    report = run_optimization_batch(
        index, ffmpeg=executables[0], ffprobe=executables[1],
        vmaf=executables[2], model=model, batch_size=5,
    )
    assert report == {
        "examined": 5, "published": 1, "skipped": 1, "rejected": 3,
        "cancelled": 0, "failed": 0, "deferred": 0,
    }
    for job_id, (name, job) in jobs.items():
        state = index.get_optimization_job(job_id).state
        destination = job.destination_root / job.relative_destination
        if name == "publish":
            assert state == OptimizationJobState.published
            assert destination.stat().st_size == scenarios[name]["size"]
            assert index.placement_capacity_usage(job.destination_root)["committed_bytes"] == scenarios[name]["size"]
        elif name == "already-av1":
            assert state == OptimizationJobState.skipped
            assert not destination.exists()
        else:
            assert state == OptimizationJobState.rejected
            assert not destination.exists()
            assert index.placement_capacity_usage(job.destination_root)["reserved_bytes"] == 0
        assert job.source_path.exists()

    encoding_calls = sum("-c:v" in command for command in calls)
    assert encoding_calls == 4
    assert run_optimization_batch(
        index, ffmpeg=executables[0], ffprobe=executables[1],
        vmaf=executables[2], model=model, batch_size=5,
    ) == {
        "examined": 0, "published": 0, "skipped": 0, "rejected": 0,
        "cancelled": 0, "failed": 0, "deferred": 0,
    }
    assert sum("-c:v" in command for command in calls) == encoding_calls


def test_optimization_job_rejects_traversal_destination(tmp_path):
    job = make_job(tmp_path)
    with pytest.raises(ValueError, match="normalized"):
        replace(job, relative_destination="../escape.mp4")


def test_worker_skips_already_target_codec_before_encoding(tmp_path, monkeypatch):
    import controller.media_optimization_worker as worker

    job = make_job(tmp_path)
    index = make_index(tmp_path / "catalog.sqlite", job)
    (job.destination_root / "work").mkdir()
    index.create_optimization_job(job)
    executables = []
    for name in ("ffmpeg", "ffprobe", "vmaf"):
        path = tmp_path / name
        path.write_text("#!/bin/sh\nexit 99\n")
        path.chmod(0o700)
        executables.append(path)
    model = tmp_path / "model.json"
    model.write_text("{}")

    monkeypatch.setattr(worker, "_probe", lambda _binary, _path, **_kwargs: {
        "streams": [{"codec_type": "video", "codec_name": "av1"}],
        "chapters": [],
    })
    result = run_optimization_job(
        index, job.job_id, ffmpeg=executables[0], ffprobe=executables[1],
        vmaf=executables[2], model=model,
    )
    assert result.state == OptimizationJobState.skipped
    assert result.assessment["reasons"] == ["source_already_uses_target_codec"]
    assert result.attempts == 1
    assert not (job.destination_root / job.relative_destination).exists()
    assert index.placement_capacity_usage(job.destination_root)["reserved_bytes"] == 0


def test_worker_recovers_qualified_candidate_after_interruption(tmp_path):
    job = make_job(tmp_path)
    index = make_index(tmp_path / "catalog.sqlite", job)
    (job.destination_root / "work").mkdir()
    index.create_optimization_job(job)
    candidate = job.staging_root / f".{job.job_id}.candidate.mp4"
    candidate.write_bytes(b"verified-candidate")
    candidate_hash = hashlib.sha256(candidate.read_bytes()).hexdigest()
    index.mark_optimization_running(job.job_id)
    index.record_optimization_assessment(
        job.job_id,
        {
            "disposition": "accepted",
            "size_savings_fraction": 1 - candidate.stat().st_size / job.expected_size_bytes,
            "mean_vmaf": 97.0,
        },
        candidate_sha256=candidate_hash,
    )
    executables = []
    for name in ("ffmpeg", "ffprobe", "vmaf"):
        path = tmp_path / name
        path.write_text("#!/bin/sh\nexit 99\n")
        path.chmod(0o700)
        executables.append(path)
    model = tmp_path / "model.json"
    model.write_text("{}")

    result = run_optimization_job(
        index, job.job_id, ffmpeg=executables[0], ffprobe=executables[1],
        vmaf=executables[2], model=model,
    )
    destination = job.destination_root / job.relative_destination
    assert result.state == OptimizationJobState.published
    assert destination.read_bytes() == b"verified-candidate"
    assert not candidate.exists()


def test_batch_worker_processes_pending_and_stale_jobs_but_not_fresh_jobs(tmp_path, monkeypatch):
    import controller.media_optimization_worker as worker

    index = MediaIndex(tmp_path / "catalog.sqlite")
    old_time = datetime.now(timezone.utc) - timedelta(hours=1)
    jobs = []
    for name in ("pending", "stale", "failed", "fresh"):
        root = tmp_path / name
        root.mkdir()
        job = make_job(root)
        index.configure_placement_capacity(job.destination_root, capacity_bytes=job.max_output_bytes * 2)
        (job.destination_root / "work").mkdir()
        index.create_optimization_job(job)
        if name == "stale":
            index.mark_optimization_running(job.job_id, at=old_time)
        elif name == "failed":
            index.mark_optimization_running(job.job_id, at=old_time)
            index.mark_optimization_failed(job.job_id, "synthetic prior failure", at=old_time + timedelta(seconds=20))
        elif name == "fresh":
            index.mark_optimization_running(job.job_id, at=old_time + timedelta(seconds=100))
        jobs.append(job)

    executables = []
    for name in ("ffmpeg", "ffprobe", "vmaf"):
        path = tmp_path / name
        path.write_text("#!/bin/sh\nexit 99\n")
        path.chmod(0o700)
        executables.append(path)
    model = tmp_path / "model.json"
    model.write_text("{}")
    monkeypatch.setattr(worker, "_probe", lambda _binary, _path, **_kwargs: {
        "streams": [{"codec_type": "video", "codec_name": "av1"}],
        "chapters": [],
    })

    report = run_optimization_batch(
        index, ffmpeg=executables[0], ffprobe=executables[1],
        vmaf=executables[2], model=model, batch_size=3,
        stale_after_seconds=60, retry_failed_after_seconds=60,
        now=old_time + timedelta(minutes=2),
    )
    assert report == {
        "examined": 3, "published": 0, "skipped": 3,
        "rejected": 0, "cancelled": 0, "failed": 0, "deferred": 0,
    }
    assert index.get_optimization_job(jobs[0].job_id).state == OptimizationJobState.skipped
    assert index.get_optimization_job(jobs[1].job_id).state == OptimizationJobState.skipped
    assert index.get_optimization_job(jobs[2].job_id).state == OptimizationJobState.skipped
    assert index.get_optimization_job(jobs[3].job_id).state == OptimizationJobState.running
    assert index.get_optimization_job(jobs[1].job_id).attempts == 2
    assert index.get_optimization_job(jobs[2].job_id).attempts == 2
