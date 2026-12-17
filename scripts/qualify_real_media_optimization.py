#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Run the durable H.264-to-AV1 optimization gate on Blender's Sintel trailer."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

import requests

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from controller.media_index import MediaIndex
from controller.media_optimization import new_optimization_job
from controller.media_optimization_worker import run_optimization_job


SOURCE_URL = "https://download.blender.org/durian/trailer/sintel_trailer-1080p.mp4"
SOURCE_BYTES = 14_621_544
SOURCE_SHA256 = "34bbd52a4b89fdf63c8ace50b268da26653a59508288100cd3c23de276db7931"
MODEL_SHA256 = "5950d61fa1f861bd45d8149d80539ed9f3376cfc2495b8f0fa8e9f57cb131ee3"


def run(command: list[str]) -> str:
    result = subprocess.run(command, check=True, capture_output=True, text=True)
    return result.stdout.strip() or result.stderr.strip()


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def download_source(path: Path) -> None:
    digest = hashlib.sha256()
    count = 0
    with requests.get(SOURCE_URL, stream=True, timeout=60) as response:
        response.raise_for_status()
        with path.open("xb") as output:
            for block in response.iter_content(1024 * 1024):
                if block:
                    output.write(block)
                    digest.update(block)
                    count += len(block)
    if count != SOURCE_BYTES or digest.hexdigest() != SOURCE_SHA256:
        path.unlink(missing_ok=True)
        raise RuntimeError("Official Sintel source no longer matches its pinned size and SHA-256")
    path.chmod(0o600)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--vmaf", type=Path, required=True)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--artifacts", type=Path, required=True)
    parser.add_argument("--source", type=Path, help="reuse an already downloaded copy of the pinned source")
    parser.add_argument("--resume-existing", action="store_true", help="resume reporting a pre-existing isolated run")
    args = parser.parse_args()
    artifact_root = args.artifacts.expanduser().resolve()
    artifact_root.mkdir(mode=0o700, parents=True, exist_ok=args.resume_existing)
    if sha256(args.model) != MODEL_SHA256:
        raise SystemExit("VMAF model does not match the plan's pinned model SHA-256")
    for tool in (args.vmaf, Path(shutil.which("ffmpeg") or ""), Path(shutil.which("ffprobe") or "")):
        if not tool.is_file() or not os.access(tool, os.X_OK):
            raise SystemExit(f"Required executable is unavailable: {tool}")

    source_dir = artifact_root / "source"
    staging = artifact_root / "staging"
    published = artifact_root / "published"
    source_dir.mkdir(mode=0o700, exist_ok=args.resume_existing)
    staging.mkdir(mode=0o700, exist_ok=args.resume_existing)
    published.mkdir(mode=0o700, exist_ok=args.resume_existing)
    raw_source = source_dir / "sintel-trailer-original.mp4"
    source = source_dir / "sintel-trailer-bt709.mp4"
    if args.resume_existing:
        if raw_source.stat().st_size != SOURCE_BYTES or sha256(raw_source) != SOURCE_SHA256:
            raise SystemExit("Existing source does not match the pinned Sintel size and SHA-256")
        if not source.is_file():
            raise SystemExit("Existing run is missing the BT.709 qualification remux")
    else:
        if args.source is None:
            download_source(raw_source)
        else:
            supplied_source = args.source.expanduser().resolve(strict=True)
            if supplied_source.stat().st_size != SOURCE_BYTES or sha256(supplied_source) != SOURCE_SHA256:
                raise SystemExit("Supplied source does not match the pinned Sintel size and SHA-256")
            shutil.copyfile(supplied_source, raw_source)
            raw_source.chmod(0o600)
    ffmpeg = shutil.which("ffmpeg")
    ffprobe = shutil.which("ffprobe")
    assert ffmpeg is not None and ffprobe is not None
    if not args.resume_existing:
        run([
            ffmpeg, "-hide_banner", "-loglevel", "error", "-i", str(raw_source),
            "-map", "0", "-c", "copy", "-color_primaries", "bt709",
            "-color_trc", "bt709", "-colorspace", "bt709", "-color_range", "tv",
            "-y", str(source),
        ])
    source.chmod(0o600)
    probe = json.loads(run([
        ffprobe, "-v", "error", "-show_streams", "-show_chapters", "-show_format",
        "-of", "json", str(source),
    ]))
    video = next(row for row in probe["streams"] if row.get("codec_type") == "video")
    audio = [row for row in probe["streams"] if row.get("codec_type") == "audio"]
    if (
        video.get("codec_name") != "h264" or (video.get("width"), video.get("height")) != (1920, 1080)
        or video.get("pix_fmt") != "yuv420p"
        or any(video.get(key) != value for key, value in (
            ("color_primaries", "bt709"), ("color_transfer", "bt709"),
            ("color_space", "bt709"), ("color_range", "tv"),
        ))
        or len(audio) != 1 or audio[0].get("codec_name") != "aac"
    ):
        raise RuntimeError("Pinned Sintel source does not match the 1080p H.264/AAC SDR profile")

    source_hash = sha256(source)
    index_path = artifact_root / "media-index.sqlite"
    index = MediaIndex(index_path)
    scope = "qualification:real-sintel-optimization"
    relative_output = "sintel-trailer-av1.mp4"
    job = new_optimization_job(
        principal_scope=scope, work_id="movie:tmdb:tt1727587",
        policy_id="qualification:h264-av1-real-source", policy_revision="1",
        source_revision=f"sha256:{source_hash}", source_path=source,
        source_sha256=source_hash, staging_root=staging,
        destination_root=published, relative_destination=relative_output,
    )
    index.configure_placement_capacity(published, capacity_bytes=max(job.max_output_bytes * 2, 64 * 1024 * 1024))
    existing = index.get_optimization_job(job.job_id)
    if existing is None:
        index.create_optimization_job(job)
        existing = job
    if existing.state.value == "published":
        completed = existing
    else:
        completed = run_optimization_job(
            index, job.job_id, ffmpeg=ffmpeg, ffprobe=ffprobe,
            vmaf=args.vmaf, model=args.model,
        )
    candidate = published / relative_output
    if completed.state.value != "published" or not candidate.is_file():
        raise RuntimeError(
            f"Real-source optimization did not publish: state={completed.state.value}, "
            f"assessment={completed.assessment}"
        )

    def audio_hash(path: Path) -> str:
        return run([
            ffmpeg, "-hide_banner", "-loglevel", "error", "-i", str(path),
            "-map", "0:a:0", "-c", "copy", "-f", "hash", "-hash", "sha256", "-",
        ]).removeprefix("SHA256=")

    output_probe = json.loads(run([
        ffprobe, "-v", "error", "-show_streams", "-show_chapters", "-show_format",
        "-of", "json", str(candidate),
    ]))
    assessment = completed.assessment or {}
    browser = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "qualify_av1_browser_decode.py"), str(candidate)],
        check=True, capture_output=True, text=True, timeout=60,
    ).stdout.strip()
    report = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": "durable H.264-to-AV1 optimization on real Blender Sintel 1080p trailer",
        "source_url": SOURCE_URL,
        "source_download_bytes": SOURCE_BYTES,
        "source_download_sha256": SOURCE_SHA256,
        "source_remux_bytes": source.stat().st_size,
        "source_remux_sha256": source_hash,
        "source_video": {key: video.get(key) for key in (
            "codec_name", "profile", "width", "height", "pix_fmt", "avg_frame_rate",
            "level", "color_primaries", "color_transfer", "color_space", "color_range",
        )},
        "source_audio_codec": audio[0].get("codec_name"),
        "source_audio_packet_sha256": audio_hash(source),
        "candidate_bytes": candidate.stat().st_size,
        "candidate_sha256": sha256(candidate),
        "candidate_audio_packet_sha256": audio_hash(candidate),
        "candidate_probe_streams": [
            {key: row.get(key) for key in (
                "codec_type", "codec_name", "width", "height", "pix_fmt", "color_primaries",
                "profile", "level", "color_transfer", "color_space", "color_range", "avg_frame_rate",
            )}
            for row in output_probe["streams"]
        ],
        "optimization_job_id": completed.job_id,
        "optimization_job_state": completed.state.value,
        "optimization_attempts": completed.attempts,
        "optimization_assessment": assessment,
        "candidate_capacity": index.placement_capacity_usage(published),
        "ffmpeg_version": run([ffmpeg, "-version"]).splitlines()[0],
        "ffprobe_version": run([ffprobe, "-version"]).splitlines()[0],
        "vmaf_version": run([str(args.vmaf), "--version"]).splitlines()[0],
        "vmaf_model_sha256": sha256(args.model),
        "comparison": {
            "reference": "decoded source video",
            "scaling": "none",
            "pixel_format": "yuv420p",
            "threads": 4,
        },
        "chromium_browser_qualification": browser,
        "artifacts": str(artifact_root),
    }
    if report["source_audio_packet_sha256"] != report["candidate_audio_packet_sha256"]:
        raise RuntimeError("Candidate AAC packet hash changed")
    evidence = artifact_root / "report.json"
    evidence.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    evidence.chmod(0o600)
    protected_dir = Path.home() / ".config/ozma/media-qualification/evidence/real-media-optimization-2026-12-15"
    protected_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    protected_report = protected_dir / f"sintel-av1-{datetime.now().astimezone():%H%M%S}.json"
    protected_report.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    protected_report.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"protected_evidence={protected_report}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
