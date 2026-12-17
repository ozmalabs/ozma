#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Run and clean a synthetic HLS VOD package through the deployed controller image."""

from __future__ import annotations

import argparse
from array import array
import base64
from datetime import datetime
import json
import math
import os
from pathlib import Path, PurePosixPath
import subprocess
import tempfile
import urllib.request

from qualify_controller_container_nvenc import CONTAINER, GPU_UUID


CONTAINER_QUALIFIER = r'''import hashlib, json, os, subprocess, tempfile
import base64
from pathlib import Path
from media_hls import inspect_published_hls_vod, package_hls_vod, remove_hls_package
from routing.ffmpeg_provider import discover_ffmpeg_build

ffmpeg = "ffmpeg"
with tempfile.TemporaryDirectory(prefix="ozma-container-hls-") as temporary:
    root = Path(temporary)
    source = root / "fixture.mp4"
    subprocess.run([
        ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin",
        "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
        "-t", "12", "-c:v", "libx264", "-pix_fmt", "yuv420p",
        "-c:a", "aac", "-shortest", str(source),
    ], check=True, timeout=30)
    digest = hashlib.sha256(source.read_bytes()).hexdigest()
    package_root = root / "packages"
    package_root.mkdir(mode=0o700)
    package = package_hls_vod(
        source, expected_source_sha256=digest, source_revision="sha256:" + digest,
        staging_root=package_root, segment_seconds=2, maximum_variants=2,
        maximum_output_bytes=64 * 1024 * 1024, minimum_free_bytes=0,
        timeout_seconds=90, build=discover_ffmpeg_build(), package_id="a" * 32,
        video_encoder="h264_nvenc", gpu_index=0,
    )
    variants = inspect_published_hls_vod(package.root, expected_total_bytes=package.total_bytes)
    observed = {
        "temporary_root": str(root),
        "source_sha256": digest,
        "source_bytes": source.stat().st_size,
        "ffmpeg_revision": package.ffmpeg_revision,
        "package_bytes": package.total_bytes,
        "duration_seconds": package.duration_seconds,
        "segment_seconds": package.segment_seconds,
        "variants": [
            {"name": row.name, "target_height": row.target_height,
             "segment_count": row.segment_count,
             "segment_durations": list(row.segment_durations)}
            for row in variants
        ],
        "nvenc_encoder": "h264_nvenc",
        "gpu_index": 0,
        "package_files": {
            path.relative_to(package.root).as_posix(): base64.b64encode(path.read_bytes()).decode("ascii")
            for path in package.root.rglob("*") if path.is_file()
        },
    }
    removed = remove_hls_package(package_root, package.root)
    observed["package_removed"] = removed
    observed["package_root_empty"] = not any(package_root.iterdir())
    if not removed or not observed["package_root_empty"]:
        raise RuntimeError("The temporary HLS package was not removed cleanly")
observed["temporary_root_removed"] = not Path(observed.pop("temporary_root")).exists()
if not observed["temporary_root_removed"]:
    raise RuntimeError("The temporary HLS source root was not removed")
print(json.dumps(observed))
'''


def run(command: list[str], *, input_text: str | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        command, check=True, capture_output=True, text=True, input=input_text, timeout=180,
    )


def play_hls_virtual(package_files: dict[str, str]) -> dict[str, object]:
    with tempfile.TemporaryDirectory(prefix="ozma-controller-hls-playback-") as temporary:
        root = Path(temporary)
        root.chmod(0o700)
        for relative, encoded in package_files.items():
            candidate = PurePosixPath(relative)
            if candidate.is_absolute() or ".." in candidate.parts or not candidate.parts:
                raise RuntimeError("Container HLS package contained an unsafe relative path")
            destination = root.joinpath(*candidate.parts)
            destination.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            destination.write_bytes(base64.b64decode(encoded, validate=True))
            destination.chmod(0o600)
        master = root / "master.m3u8"
        if not master.is_file():
            raise RuntimeError("Container HLS package omitted its master playlist")

        default_sink_before = run(["pactl", "get-default-sink"]).stdout.strip()
        sink = f"ozma_controller_hls_{os.getpid()}"
        module_id: str | None = None
        capture: subprocess.Popen[bytes] | None = None
        audio_path = root / "audio.raw"
        socket_path = root / "mpv.sock"
        frame_path = root / "frame.png"
        try:
            module_id = run([
                "pactl", "load-module", "module-null-sink",
                f"sink_name={sink}",
                "sink_properties=device.description=OzmaControllerHlsQualification",
            ]).stdout.strip()
            sinks = run(["pactl", "list", "short", "sinks"]).stdout
            if not any(
                len(fields := line.split()) > 1 and fields[1] == sink
                for line in sinks.splitlines()
            ):
                raise RuntimeError("PipeWire/PulseAudio did not expose the temporary virtual sink")
            with audio_path.open("xb") as audio_file:
                capture = subprocess.Popen(
                    ["parec", f"--device={sink}.monitor", "--format=s16le", "--rate=48000", "--channels=2"],
                    stdin=subprocess.DEVNULL, stdout=audio_file, stderr=subprocess.DEVNULL,
                )
                script = r'''mpv --no-config --force-window=yes --vo=x11 --ao=pulse \
  --audio-device="pulse/$2" --input-ipc-server="$3" "$1" >/dev/null 2>&1 &
player=$!
trap 'kill "$player" 2>/dev/null || true' EXIT
python3 "$5/capture_mpv_avsync.py" "$3" "$4" mpv
python3 "$5/qualify_mpv_seek_resume.py" "$3" 4
wait "$player"
'''
                playback = subprocess.run(
                    [
                        "xvfb-run", "-a", "-s", "-screen 0 640x360x24", "sh", "-c", script,
                        "sh", str(master), sink, str(socket_path), str(frame_path),
                        str(Path(__file__).resolve().parent),
                    ],
                    check=True, capture_output=True, text=True, timeout=35,
                )
                capture.terminate()
                try:
                    capture.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    capture.kill()
                    capture.wait(timeout=3)
                capture = None

            pcm = audio_path.read_bytes()
            samples = array("h")
            samples.frombytes(pcm[:len(pcm) - len(pcm) % 2])
            if os.sys.byteorder != "little":
                samples.byteswap()
            window_samples = 48_000
            tone_windows = 0
            left = samples[::2]
            for offset in range(0, len(left) - window_samples + 1, window_samples):
                window = left[offset:offset + window_samples]
                rms = math.sqrt(sum(sample * sample for sample in window) / len(window))
                if rms < 100:
                    continue
                crossings = sum(1 for a, b in zip(window, window[1:]) if a <= 0 < b)
                if 430 <= crossings <= 450:
                    tone_windows += 1
            if tone_windows < 3:
                raise RuntimeError(f"Virtual output captured only {tone_windows} active 440 Hz windows")

            decoded = subprocess.run(
                ["ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(frame_path),
                 "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"],
                check=True, capture_output=True, timeout=10,
            ).stdout
            if len(decoded) != 640 * 360 * 3:
                raise RuntimeError("Virtual output did not capture the expected 640×360 decoded frame")
            luma = [
                0.2126 * decoded[offset] + 0.7152 * decoded[offset + 1] + 0.0722 * decoded[offset + 2]
                for offset in range(0, len(decoded), 3)
            ]
            mean = sum(luma) / len(luma)
            luma_stddev = math.sqrt(sum((value - mean) ** 2 for value in luma) / len(luma))
            if luma_stddev < 10:
                raise RuntimeError("Virtual output frame lacks decoded video detail")
            default_sink_after = run(["pactl", "get-default-sink"]).stdout.strip()
            avsync = next((line.strip() for line in playback.stdout.splitlines() if line.startswith("mpv avsync:")), None)
            controls = next((line.strip() for line in playback.stdout.splitlines() if line.startswith("mpv direct playback controls:")), None)
            if not avsync or not controls:
                raise RuntimeError("Virtual output playback omitted A/V timing or transport-control evidence")
            return {
                "receiver": "mpv on Xvfb with a temporary PipeWire/PulseAudio null sink",
                "decoded_video_frame": {"width": 640, "height": 360, "luma_stddev": round(luma_stddev, 2)},
                "audio_rms": round(math.sqrt(sum(sample * sample for sample in samples) / len(samples)), 1),
                "active_440_hz_one_second_windows": tone_windows,
                "avsync_observation": avsync,
                "transport_controls": controls,
                "system_default_sink_unchanged": default_sink_before == default_sink_after,
                "virtual_audio_capture_bytes": len(pcm),
            }
        finally:
            if capture is not None:
                capture.terminate()
                try:
                    capture.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    capture.kill()
                    capture.wait(timeout=3)
            if module_id:
                subprocess.run(["pactl", "unload-module", module_id], check=False, capture_output=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args()
    inspected = json.loads(run(["docker", "inspect", CONTAINER]).stdout)[0]
    environment = dict(
        value.split("=", 1) for value in inspected["Config"].get("Env", []) if "=" in value
    )
    if (
        inspected["HostConfig"].get("Runtime") != "nvidia"
        or environment.get("CUDA_VISIBLE_DEVICES") != GPU_UUID
        or environment.get("CUDA_DEVICE_ORDER") != "PCI_BUS_ID"
        or environment.get("OZMA_MEDIA_HLS_GPU_INDEX") != "0"
    ):
        raise RuntimeError("The controller container GPU pin is not configured for the GTX 1660 SUPER")

    completed = run(["docker", "exec", "-i", CONTAINER, "python", "-"], input_text=CONTAINER_QUALIFIER)
    packaging = json.loads(completed.stdout)
    package_files = packaging.pop("package_files", None)
    if not isinstance(package_files, dict) or not package_files:
        raise RuntimeError("The deployed HLS qualifier returned no package files for playback")
    if (
        not packaging.get("variants")
        or packaging.get("package_removed") is not True
        or packaging.get("temporary_root_removed") is not True
    ):
        raise RuntimeError("The deployed HLS packager did not publish and clean its test package")
    with urllib.request.urlopen("http://127.0.0.1:7380/health", timeout=3) as response:
        health_status = response.status
    virtual_playback = play_hls_virtual(package_files)
    report = {
        "captured_at": datetime.now().astimezone().isoformat(),
        "qualification": "deployed controller HLS VOD packaging and virtual-output playback through GTX 1660 SUPER NVENC",
        "container_runtime": inspected["HostConfig"].get("Runtime"),
        "cuda_visible_device_uuid": environment["CUDA_VISIBLE_DEVICES"],
        "cuda_device_order": environment["CUDA_DEVICE_ORDER"],
        "hls_gpu_index": int(environment["OZMA_MEDIA_HLS_GPU_INDEX"]),
        "packaging": packaging,
        "virtual_playback": virtual_playback,
        "controller_health_http_status": health_status,
        "temporary_source_and_package_removed": True,
    }
    evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence/controller-container-nvenc-2026-12-15"
    evidence_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    evidence_dir.chmod(0o700)
    evidence = evidence_dir / "hls-vod-report.json"
    evidence.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    evidence.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"protected_evidence={evidence}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
