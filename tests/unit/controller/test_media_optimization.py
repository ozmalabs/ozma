from dataclasses import replace

import pytest

from controller.media_optimization import (
    MediaSignature,
    OptimizationDisposition,
    TrackSignature,
    assess_optimization_candidate,
)


def media(*, codec, size, audio=(), subtitles=(), chapters=""):
    return MediaSignature(
        size_bytes=size,
        video_codec=codec,
        width=1920,
        height=1080,
        pixel_format="yuv420p",
        color_primaries="bt709",
        transfer_characteristics="bt709",
        matrix_coefficients="bt709",
        color_range="tv",
        frame_rate="24/1",
        duration_seconds=4.0,
        audio_tracks=tuple(audio),
        subtitle_tracks=tuple(subtitles),
        chapter_fingerprint=chapters,
    )


def source_and_candidate():
    audio = (TrackSignature("aac", language="eng", channels=2, sample_rate=48000),)
    subtitle = (TrackSignature("subrip", language="eng"),)
    return (
        media(codec="h264", size=10_000_000, audio=audio, subtitles=subtitle, chapters="sha256:chapters"),
        media(codec="av1", size=7_000_000, audio=audio, subtitles=subtitle, chapters="sha256:chapters"),
    )


def test_accepts_candidate_only_when_all_optimization_thresholds_and_tracks_pass():
    source, candidate = source_and_candidate()
    assessment = assess_optimization_candidate(source, candidate, mean_vmaf=97.3)

    assert assessment.disposition == OptimizationDisposition.accepted
    assert assessment.size_savings_fraction == 0.3
    assert assessment.to_dict()["reasons"] == []


def test_already_optimized_source_is_skipped_without_reencoding():
    source, _candidate = source_and_candidate()
    target = replace(source, video_codec="av1")

    assessment = assess_optimization_candidate(target, target, mean_vmaf=None)

    assert assessment.disposition == OptimizationDisposition.skipped
    assert assessment.reasons == ("source_already_uses_target_codec",)


def test_rejects_candidate_that_does_not_meet_minimum_size_savings():
    source, candidate = source_and_candidate()
    candidate = replace(candidate, size_bytes=8_000_000)

    assessment = assess_optimization_candidate(source, candidate, mean_vmaf=99)

    assert assessment.disposition == OptimizationDisposition.rejected
    assert assessment.reasons == ("minimum_size_savings_not_met",)


def test_rejects_candidate_that_drops_required_track_or_chapters():
    source, candidate = source_and_candidate()
    candidate = replace(candidate, audio_tracks=(), chapter_fingerprint="")

    assessment = assess_optimization_candidate(source, candidate, mean_vmaf=99)

    assert assessment.disposition == OptimizationDisposition.rejected
    assert "audio_tracks_changed" in assessment.reasons
    assert "chapters_changed" in assessment.reasons


def test_rejects_candidate_that_fails_the_vmaf_floor():
    source, candidate = source_and_candidate()

    assessment = assess_optimization_candidate(source, candidate, mean_vmaf=94.99)

    assert assessment.disposition == OptimizationDisposition.rejected
    assert assessment.reasons == ("minimum_mean_vmaf_not_met",)


def test_rejects_candidate_that_changes_duration():
    source, candidate = source_and_candidate()
    candidate = replace(candidate, duration_seconds=3.8)

    assessment = assess_optimization_candidate(source, candidate, mean_vmaf=99)

    assert assessment.disposition == OptimizationDisposition.rejected
    assert assessment.reasons == ("duration_changed",)


@pytest.mark.parametrize("value", [float("nan"), float("inf"), -1.0, 101.0])
def test_rejects_invalid_vmaf_measurements(value):
    source, candidate = source_and_candidate()

    assessment = assess_optimization_candidate(source, candidate, mean_vmaf=value)

    assert assessment.disposition == OptimizationDisposition.rejected
    assert "mean_vmaf_unavailable" in assessment.reasons
