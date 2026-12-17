#!/usr/bin/env python3
"""Qualify a 4.0 audio downmix in a video-bearing file and virtual playback."""

from __future__ import annotations

from array import array
import math
import os
import argparse
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from controller.routing.ffmpeg_executor import execute_ffmpeg_plan, verify_ffmpeg_audio_transform
from controller.routing.ffmpeg_provider import discover_ffmpeg_build
from controller.routing.formats import AudioFormat, Format
from controller.routing.model import MediaType
from controller.routing.probe import probe_local_file
from controller.routing.transforms import plan_transforms


REQUIRED_TOOLS = ("ffmpeg", "ffprobe", "mpv", "pactl", "parec", "xvfb-run", "import")
FREQUENCIES = (440, 550, 660, 770)


def run(command: list[str], *, timeout: float = 30) -> str:
    result = subprocess.run(
        command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, timeout=timeout, check=True, text=True,
    )
    return result.stdout.strip()


def amplitude(samples: array, frequency: int, sample_rate: int) -> float:
    trim = len(samples) // 10
    steady = samples[trim:-trim]
    omega = 2 * math.pi * frequency / sample_rate
    real = sum(value * math.cos(omega * index) for index, value in enumerate(steady))
    imag = sum(value * math.sin(omega * index) for index, value in enumerate(steady))
    return 2 * math.hypot(real, imag) / len(steady)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--audio-source", type=Path,
        help="embed a real 4.0 audio file into the generated video fixture",
    )
    args = parser.parse_args()
    missing = [tool for tool in REQUIRED_TOOLS if shutil.which(tool) is None]
    if missing:
        raise SystemExit(f"Required tools are missing: {', '.join(missing)}")
    if subprocess.run(
        ["pactl", "info"], stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=3,
    ).returncode:
        raise SystemExit("No local PipeWire/PulseAudio virtual-output server is available.")

    artifacts = Path(tempfile.mkdtemp(prefix="ozma-4_0-avsync-"))
    artifacts.chmod(0o700)
    source = artifacts / "4_0-audio-with-video.mov"
    output = artifacts / "4_0-downmixed-audio-with-video.mp4"
    sample_rate = 48_000
    expressions = "|".join(
        f"0.1*sin(2*PI*{frequency}*t)" for frequency in FREQUENCIES
    )
    inputs = [
        "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
        "testsrc2=size=640x360:rate=30:duration=12",
    ]
    if args.audio_source:
        audio_source = args.audio_source.expanduser().resolve(strict=True)
        if not audio_source.is_file():
            raise SystemExit("The supplied 4.0 audio source is not a regular file.")
        source_audio = probe_local_file(audio_source).audio_tracks
        if (
            len(source_audio) != 1 or source_audio[0].channels != 4
            or source_audio[0].channel_layout != "4.0"
        ):
            raise SystemExit("The supplied audio source must contain one 4.0 audio track.")
        inputs.extend(["-i", str(audio_source)])
    else:
        inputs.extend([
            "-f", "lavfi", "-i",
            f"aevalsrc={expressions}:s={sample_rate}:d=12:c=4.0",
        ])
    run([
        *inputs, "-t", "12", "-map", "0:v:0", "-map", "1:a:0",
        "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
        "-c:a", "pcm_s16le", "-shortest", "-y", str(source),
    ])

    observed = probe_local_file(source)
    if (
        observed.video is None or len(observed.audio_tracks) != 1
        or observed.audio_tracks[0].channels != 4
        or observed.audio_tracks[0].channel_layout != "4.0"
    ):
        raise SystemExit("Generated A/V fixture did not probe as H.264 plus one 4.0 audio track.")
    source_format = Format(MediaType.audio, audio=observed.audio_tracks[0])
    target = Format(MediaType.audio, audio=AudioFormat(
        codec="aac", container="mp4", sample_rate=sample_rate,
        channels=2, channel_layout="stereo",
    ))
    build = discover_ffmpeg_build()
    verified = verify_ffmpeg_audio_transform(
        source, source_format, target, quality_loss=0.08,
        estimated_latency_ms=10, inventory=build,
    )
    plan = plan_transforms(
        source_format, target, (verified.capability,),
        instance_resource_budgets={build.execution_instance_id: {}},
    )
    transformed = execute_ffmpeg_plan(plan, source, output, inventory=build)
    if (
        transformed.observed.video is None
        or transformed.observed.audio_tracks[0].channels != 2
        or transformed.observed.audio_tracks[0].channel_layout != "stereo"
    ):
        raise SystemExit("The transform failed to preserve video and produce stereo audio.")

    sink = f"ozma_4_0_avsync_{os.getpid()}"
    module_id = run([
        "pactl", "load-module", "module-null-sink", f"sink_name={sink}",
        "sink_properties=device.description=Ozma4_0AVSync",
    ])
    capture_path = artifacts / "virtual-stereo-capture.s16le"
    capture_stream = capture_path.open("wb")
    capture = None
    try:
        sinks = run(["pactl", "list", "short", "sinks"])
        if not any(line.split()[1:2] == [sink] for line in sinks.splitlines()):
            raise SystemExit("PipeWire/PulseAudio did not expose the temporary virtual sink.")
        capture = subprocess.Popen(
            ["parec", f"--device={sink}.monitor", "--format=s16le",
             f"--rate={sample_rate}", "--channels=2"],
            stdin=subprocess.DEVNULL, stdout=capture_stream, stderr=subprocess.PIPE,
        )
        time.sleep(0.3)
        avsync = subprocess.run(
            [
                "xvfb-run", "-a", "-s", "-screen 0 640x360x24", "sh", "-c",
                'mpv --no-config --vo=x11 --ao=pulse --audio-device="pulse/$1" '
                '--really-quiet --no-terminal --end=6 --input-ipc-server="$2/mpv.sock" '
                '"$3" >/dev/null 2>&1 & player=$!; '
                'python3 "$4/scripts/capture_mpv_avsync.py" "$2/mpv.sock" "$2/frame.png"; '
                'wait "$player"',
                "sh", sink, str(artifacts), str(output), str(ROOT),
            ],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            timeout=20, check=True, text=True,
        ).stdout
        time.sleep(0.2)
    finally:
        if capture is not None:
            capture.terminate()
            try:
                capture.wait(timeout=3)
            except subprocess.TimeoutExpired:
                capture.kill()
                capture.wait(timeout=3)
        capture_stream.close()
        run(["pactl", "unload-module", module_id])

    raw = capture_path.read_bytes()
    samples = array("h")
    samples.frombytes(raw[:len(raw) - len(raw) % 2])
    if len(samples) < sample_rate * 2:
        raise SystemExit("Virtual audio capture is shorter than one second.")
    channels = [samples[index::2] for index in (0, 1)]
    left, right = channels
    if args.audio_source:
        peak = max(abs(sample) for sample in samples)
        rms = math.sqrt(sum(sample * sample for sample in samples) / len(samples))
        channel_metrics = [
            (
                math.sqrt(sum(sample * sample for sample in channel) / len(channel)),
                max(abs(sample) for sample in channel),
            )
            for channel in channels
        ]
        if rms < 100 or peak < 500 or any(
            channel_rms < 100 or channel_peak < 500
            for channel_rms, channel_peak in channel_metrics
        ):
            raise SystemExit(
                "Real-media virtual output is silent or too weak in at least one "
                f"stereo channel: RMS={rms:.1f}, peak={peak}, channels={channel_metrics}"
            )
        print(f"Real 4.0 source: {audio_source}")
        left_rms, left_peak = channel_metrics[0]
        right_rms, right_peak = channel_metrics[1]
        print(
            f"Virtual stereo PCM: RMS={rms:.1f}, peak={peak}; "
            f"left RMS={left_rms:.1f}, peak={left_peak}; "
            f"right RMS={right_rms:.1f}, peak={right_peak}"
        )
    else:
        measured = {
            "left": {frequency: amplitude(left, frequency, sample_rate) for frequency in FREQUENCIES},
            "right": {frequency: amplitude(right, frequency, sample_rate) for frequency in FREQUENCIES},
        }
        expected = {
            "left": {440: 1.0, 660: 0.70710678, 770: 0.70710678},
            "right": {550: 1.0, 660: 0.70710678, 770: 0.70710678},
        }
        for channel_name, matrix in expected.items():
            front = 440 if channel_name == "left" else 550
            if measured[channel_name][front] < 1500:
                raise SystemExit(f"Virtual playback did not capture the {channel_name} front tone.")
            for frequency, gain in matrix.items():
                if abs(measured[channel_name][frequency] / measured[channel_name][front] - gain) > 0.14:
                    raise SystemExit(f"Virtual {channel_name} channel gain failed at {frequency} Hz.")
            if any(measured[channel_name][frequency] > 120 for frequency in set(FREQUENCIES) - matrix.keys()):
                raise SystemExit(f"Virtual {channel_name} output contains an unexpected cross-channel tone.")

    frame_path = artifacts / "frame.png"
    if not frame_path.is_file() or frame_path.stat().st_size < 1000:
        raise SystemExit("mpv did not capture a decoded video frame.")
    pixels = subprocess.run(
        ["ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(frame_path),
         "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"],
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        timeout=10, check=True,
    ).stdout
    if len(pixels) != 640 * 360:
        raise SystemExit(f"Captured frame has {len(pixels)} grayscale pixels, expected 230400.")
    luma_mean = sum(pixels) / len(pixels)
    luma_deviation = math.sqrt(sum((value - luma_mean) ** 2 for value in pixels) / len(pixels))
    if luma_deviation < 10:
        raise SystemExit(f"Captured video frame has insufficient image detail: luma deviation={luma_deviation:.1f}.")
    match = re.search(r"p95=([0-9.]+)s max=([0-9.]+)s", avsync)
    if match is None:
        raise SystemExit(f"Could not read mpv A/V timing results: {avsync.strip()}")
    p95, maximum = map(float, match.groups())
    if p95 > 0.05 or maximum > 0.1:
        raise SystemExit(f"Transformed A/V sync exceeded the local threshold: {avsync.strip()}")
    print(f"FFmpeg revision: {build.revision}")
    print(f"Transform: H.264 video preserved; 4.0 PCM mixed to AAC stereo; captured-frame luma deviation={luma_deviation:.1f}. {avsync.strip()}")
    if not args.audio_source:
        print(f"Virtual captured channel amplitudes: {measured}")
    print(f"Artifacts: {artifacts}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
