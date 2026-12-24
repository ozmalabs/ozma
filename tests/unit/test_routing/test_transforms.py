from datetime import datetime
import json
import os
from pathlib import Path

from jsonschema import Draft202012Validator, FormatChecker
import pytest

from controller.routing.formats import EvidenceBasis, Format, PropertyEvidence, VideoFormat
from controller.routing.model import MediaType
from controller.routing.transforms import (
    TransformCapability,
    TransformEvidence,
    TransformPlanningError,
    plan_transforms,
)


def make_plan(source, target, capabilities, **kwargs):
    kwargs.setdefault("instance_resource_budgets", {
        "test-instance": {"memory_mib": 100_000, "cpu_cores": 100_000},
    })
    return plan_transforms(source, target, capabilities, **kwargs)


def video(codec: str) -> Format:
    return Format(media_type=MediaType.video, video=VideoFormat(codec=codec, hdr=False))


def capability(identity, input_format, output_format, *, loss=0.0, latency=0.0,
               resources=None, evidence=TransformEvidence.verified):
    observed_at = "2026-12-12T00:00:00Z"
    return TransformCapability(
        id=identity,
        provider="test-engine",
        revision="build-1",
        operation=identity,
        inputs=(input_format,),
        outputs=(output_format,),
        execution_instance_id="test-instance",
        quality_loss=loss,
        latency_ms=latency,
        resources=resources or {},
        evidence=evidence,
        latency_evidence=PropertyEvidence(EvidenceBasis.measured, "test-latency", observed_at=observed_at),
        verification_evidence=PropertyEvidence(EvidenceBasis.measured, "test-verification", observed_at=observed_at),
        verification_scope="synthetic-test",
        quality_loss_evidence=(PropertyEvidence(EvidenceBasis.measured, "test-quality", observed_at=observed_at)
                               if loss > 0 else None),
    )


def test_plan_composes_verified_transforms_and_reports_cost():
    source, intermediate, target = video("h264"), video("raw"), video("hevc")
    transforms = [
        capability("decode", source, intermediate, latency=2),
        capability("encode", intermediate, target, loss=0.1, latency=5),
    ]

    plan = make_plan(source, target, transforms, max_quality_loss=0.2)

    assert [step.id for step in plan.steps] == ["decode", "encode"]
    assert plan.total_quality_loss == 0.1
    assert plan.estimated_latency_ms == 7
    assert [step["operation"] for step in plan.to_dict()["steps"]] == ["decode", "encode"]


def test_plan_serializes_sdk_capability_and_converts_memory_units():
    source, target = video("h264"), video("hevc")
    transform = capability("video_encode", source, target, resources={"memory_mib": 8})
    plan = make_plan(source, target, [transform])

    document = plan.to_dict()
    profile = document["steps"][0]["sdk_profile"]

    assert profile["schema"] == "org.ozma.media-transform-capability/1"
    assert profile["resources"] == [{
        "resource_id": "test-instance:memory_bytes",
        "amount": 8 * 1024 * 1024,
        "unit": "memory_bytes",
    }]
    sdk_root = Path(os.environ.get("OZMA_SDK_COHERENCE", Path(__file__).resolve().parents[3] / "sdk"))
    plan_schema_path = sdk_root / "spec/schemas/media/transform-plan-v1.schema.json"
    capability_schema_path = plan_schema_path.with_name("transform-capability-v1.schema.json")
    plan_schema = json.loads(plan_schema_path.read_text())
    capability_schema = json.loads(capability_schema_path.read_text())
    Draft202012Validator(plan_schema, format_checker=FormatChecker()).validate(document["sdk_profile"])
    Draft202012Validator(capability_schema, format_checker=FormatChecker()).validate(profile)


def test_plan_uses_deterministic_shortest_path_before_latency():
    source, target, middle = video("h264"), video("hevc"), video("raw")
    transforms = [
        capability("slow-direct", source, target, latency=100),
        capability("decode", source, middle, latency=1),
        capability("encode", middle, target, latency=1),
    ]

    plan = make_plan(source, target, transforms)

    assert [step.id for step in plan.steps] == ["slow-direct"]


def test_plan_rejects_unverified_or_over_budget_paths():
    source, target = video("h264"), video("hevc")
    declared = capability("declared", source, target, evidence=TransformEvidence.discovered)
    lossy = capability("lossy", source, target, loss=0.5)

    for transforms, budget in (([declared], 1.0), ([lossy], 0.1)):
        try:
            make_plan(source, target, transforms, max_quality_loss=budget)
        except TransformPlanningError:
            pass
        else:
            raise AssertionError("an ineligible transform path was planned")


def test_identity_plan_needs_no_transform_provider():
    source = video("h264")
    plan = make_plan(source, source, [])
    assert plan.steps == ()
    assert plan.estimated_latency_ms == 0


def test_evidence_provenance_does_not_create_a_fake_format_conversion():
    evidence = PropertyEvidence(EvidenceBasis.probed, "ffprobe", confidence=1.0)
    source = video("h264")
    target = Format(
        media_type=MediaType.video,
        video=VideoFormat(codec="h264", hdr=False, evidence={"codec": evidence}),
    )

    plan = make_plan(source, target, [])

    assert plan.steps == ()


def test_transform_plan_rejects_unknown_hard_target_metadata():
    source = video("h264")
    target = Format(
        media_type=MediaType.video,
        video=VideoFormat(codec="hevc", hdr_format="hdr10"),
    )
    encoder = capability("encode", source, target)

    try:
        make_plan(source, target, [encoder], required_target_properties={"hdr_format": "hdr10"})
    except TransformPlanningError as error:
        assert "unknown" in str(error)
    else:
        raise AssertionError("a default HDR format without fresh evidence was accepted")


def test_transform_plan_accepts_fresh_required_target_metadata():
    source = video("h264")
    evidence = PropertyEvidence(
        EvidenceBasis.probed, "ffprobe", observed_at="2026-12-12T10:00:00Z",
        expires_at="2026-12-12T11:00:00Z",
    )
    target = Format(
        media_type=MediaType.video,
        video=VideoFormat(codec="hevc", hdr_format="hdr10", evidence={"hdr_format": evidence}),
    )
    encoder = capability("encode", source, target)

    plan = make_plan(
        source, target, [encoder], required_target_properties={"hdr_format": "hdr10"},
        at=datetime.fromisoformat("2026-12-12T10:30:00+00:00"),
    )

    assert [step.id for step in plan.steps] == ["encode"]


def test_plan_enforces_latency_and_peak_resource_budgets():
    source, target = video("h264"), video("hevc")
    transforms = [
        capability("fast-heavy", source, target, latency=2, resources={"memory_mib": 512}),
        capability("slow-light", source, target, latency=8, resources={"memory_mib": 128}),
    ]

    plan = make_plan(
        source, target, transforms, max_latency_ms=10,
        resource_budgets={"memory_mib": 256},
    )

    assert [step.id for step in plan.steps] == ["slow-light"]
    assert plan.total_resources == {"memory_mib": 128}
    assert plan.to_dict()["total_resources"] == {"memory_mib": 128}


def test_plan_keeps_resource_tradeoffs_in_frontier_until_target_is_reached():
    source, middle, target = video("h264"), video("raw"), video("hevc")
    transforms = [
        capability("fast-heavy", source, middle, latency=1, resources={"memory_mib": 9}),
        capability("slow-light", source, middle, latency=2, resources={"memory_mib": 1}),
        capability("finish", middle, target, latency=1, resources={"memory_mib": 1}),
    ]

    plan = make_plan(
        source, target, transforms, resource_budgets={"memory_mib": 5},
    )

    assert [step.id for step in plan.steps] == ["slow-light", "finish"]
    assert plan.total_resources == {"memory_mib": 1}


def test_plan_rejects_latency_capacity_and_output_bandwidth_violations():
    source = video("h264")
    target = Format(
        media_type=MediaType.video,
        video=VideoFormat(codec="hevc", width=1920, height=1080, framerate=24,
                          bitrate_bps=20_000_000, hdr=False),
    )
    encoder = capability(
        "encode", source, target, latency=100,
        resources={"cpu_cores": 4},
    )

    for options in (
        {"max_latency_ms": 50},
        {"resource_budgets": {"cpu_cores": 2}},
        {"max_output_bandwidth_bps": 10_000_000},
    ):
        with pytest.raises(TransformPlanningError):
            make_plan(source, target, [encoder], **options)

    unknown_rate_target = video("hevc")
    with pytest.raises(TransformPlanningError, match="bandwidth is unknown"):
        make_plan(
            source, unknown_rate_target,
            [capability("unknown-rate", source, unknown_rate_target)],
            max_output_bandwidth_bps=10_000_000,
        )


def test_plan_rejects_invalid_numeric_capacity_evidence():
    source, target = video("h264"), video("hevc")
    with pytest.raises(ValueError, match="finite and non-negative"):
        capability("invalid", source, target, resources={"cpu_cores": float("inf")})


def test_plan_can_require_budgets_for_every_declared_resource():
    source, target = video("h264"), video("hevc")
    encoder = capability("encode", source, target, resources={"cpu_cores": 2})

    with pytest.raises(TransformPlanningError):
        plan_transforms(
            source, target, [encoder], require_resource_budgets=True,
        )

    plan = make_plan(
        source, target, [encoder], require_resource_budgets=True,
        resource_budgets={"cpu_cores": 4},
    )
    assert [step.id for step in plan.steps] == ["encode"]


def test_plan_requires_capacity_for_the_capability_execution_instance():
    source, target = video("h264"), video("hevc")
    encoder = capability("encode", source, target, resources={"cpu_cores": 2})

    for capacities in (
        {},
        {"another-instance": {"cpu_cores": 8}},
        {"test-instance": {"cpu_cores": 1}},
    ):
        with pytest.raises(TransformPlanningError):
            plan_transforms(
                source, target, [encoder],
                instance_resource_budgets=capacities,
            )

    admitted = plan_transforms(
        source, target, [encoder],
        instance_resource_budgets={"test-instance": {"cpu_cores": 2}},
    )
    assert admitted.steps == (encoder,)
    assert admitted.to_dict()["steps"][0]["execution_instance_id"] == "test-instance"
