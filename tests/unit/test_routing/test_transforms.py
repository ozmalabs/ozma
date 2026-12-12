from datetime import datetime

from controller.routing.formats import EvidenceBasis, Format, PropertyEvidence, VideoFormat
from controller.routing.model import MediaType
from controller.routing.transforms import (
    TransformCapability,
    TransformEvidence,
    TransformPlanningError,
    plan_transforms,
)


def video(codec: str) -> Format:
    return Format(media_type=MediaType.video, video=VideoFormat(codec=codec, hdr=False))


def capability(identity, input_format, output_format, *, loss=0.0, latency=0.0, evidence=TransformEvidence.verified):
    return TransformCapability(
        id=identity,
        provider="test-engine",
        revision="build-1",
        operation=identity,
        inputs=(input_format,),
        outputs=(output_format,),
        quality_loss=loss,
        latency_ms=latency,
        evidence=evidence,
    )


def test_plan_composes_verified_transforms_and_reports_cost():
    source, intermediate, target = video("h264"), video("raw"), video("hevc")
    transforms = [
        capability("decode", source, intermediate, latency=2),
        capability("encode", intermediate, target, loss=0.1, latency=5),
    ]

    plan = plan_transforms(source, target, transforms, max_quality_loss=0.2)

    assert [step.id for step in plan.steps] == ["decode", "encode"]
    assert plan.total_quality_loss == 0.1
    assert plan.estimated_latency_ms == 7
    assert [step["operation"] for step in plan.to_dict()["steps"]] == ["decode", "encode"]


def test_plan_uses_deterministic_shortest_path_before_latency():
    source, target, middle = video("h264"), video("hevc"), video("raw")
    transforms = [
        capability("slow-direct", source, target, latency=100),
        capability("decode", source, middle, latency=1),
        capability("encode", middle, target, latency=1),
    ]

    plan = plan_transforms(source, target, transforms)

    assert [step.id for step in plan.steps] == ["slow-direct"]


def test_plan_rejects_unverified_or_over_budget_paths():
    source, target = video("h264"), video("hevc")
    declared = capability("declared", source, target, evidence=TransformEvidence.discovered)
    lossy = capability("lossy", source, target, loss=0.5)

    for transforms, budget in (([declared], 1.0), ([lossy], 0.1)):
        try:
            plan_transforms(source, target, transforms, max_quality_loss=budget)
        except TransformPlanningError:
            pass
        else:
            raise AssertionError("an ineligible transform path was planned")


def test_identity_plan_needs_no_transform_provider():
    source = video("h264")
    plan = plan_transforms(source, source, [])
    assert plan.steps == ()
    assert plan.estimated_latency_ms == 0


def test_evidence_provenance_does_not_create_a_fake_format_conversion():
    evidence = PropertyEvidence(EvidenceBasis.probed, "ffprobe", confidence=1.0)
    source = video("h264")
    target = Format(
        media_type=MediaType.video,
        video=VideoFormat(codec="h264", hdr=False, evidence={"codec": evidence}),
    )

    plan = plan_transforms(source, target, [])

    assert plan.steps == ()


def test_transform_plan_rejects_unknown_hard_target_metadata():
    source = video("h264")
    target = Format(
        media_type=MediaType.video,
        video=VideoFormat(codec="hevc", hdr_format="hdr10"),
    )
    encoder = capability("encode", source, target)

    try:
        plan_transforms(source, target, [encoder], required_target_properties={"hdr_format": "hdr10"})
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

    plan = plan_transforms(
        source, target, [encoder], required_target_properties={"hdr_format": "hdr10"},
        at=datetime.fromisoformat("2026-12-12T10:30:00+00:00"),
    )

    assert [step.id for step in plan.steps] == ["encode"]
