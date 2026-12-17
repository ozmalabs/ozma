#!/usr/bin/env python3
"""Exercise the verified 7.1-to-stereo transform through a virtual audio sink."""

from __future__ import annotations

from array import array
import argparse
import math
import os
from pathlib import Path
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


REQUIRED_TOOLS = ("ffmpeg", "ffprobe", "mpv", "pactl", "parec")


def run(command: list[str], *, timeout: float = 30) -> str:
    result = subprocess.run(
        command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, timeout=timeout, check=True,
    )
    return result.stdout.decode(errors="replace").strip()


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
        "profile", nargs="?", choices=("4.0", "5.1", "5.1(side)", "7.1"), default="7.1"
    )
    parser.add_argument("--source", type=Path, help="use a real file matching the selected profile")
    args = parser.parse_args()
    profile = args.profile
    missing = [tool for tool in REQUIRED_TOOLS if shutil.which(tool) is None]
    if missing:
        raise SystemExit(f"Required tools are missing: {', '.join(missing)}")
    audio_server = subprocess.run(
        ["pactl", "info"], stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=3,
    )
    if audio_server.returncode:
        raise SystemExit("No local PulseAudio/PipeWire virtual-output server is available.")

    artifacts = Path(tempfile.mkdtemp(prefix=f"ozma-{profile.replace('.', '_')}-virtual-output-"))
    artifacts.chmod(0o700)
    stem = profile.replace(".", "_").replace("(", "").replace(")", "")
    source = args.source.resolve() if args.source else artifacts / f"{stem}-distinct-channel-tones.wav"
    output = artifacts / f"{stem}-downmixed-stereo.m4a"
    sample_rate = 48_000
    if profile == "4.0":
        frequencies = (440, 550, 660, 770)
        expected = {
            "left": {440: 1.0, 660: 0.70710678, 770: 0.70710678},
            "right": {550: 1.0, 660: 0.70710678, 770: 0.70710678},
        }
    elif profile in {"5.1", "5.1(side)"}:
        frequencies = (440, 550, 660, 770, 880, 990)
        expected = {
            "left": {440: 1.0, 660: 0.70710678, 880: 0.70710678},
            "right": {550: 1.0, 660: 0.70710678, 990: 0.70710678},
        }
    else:
        frequencies = (440, 550, 660, 770, 880, 990, 1100, 1210)
        expected = {
            "left": {440: 1.0, 660: 0.70710678, 880: 0.5, 1100: 0.5},
            "right": {550: 1.0, 660: 0.70710678, 990: 0.5, 1210: 0.5},
        }
    if args.source:
        if not source.is_file():
            raise SystemExit(f"Real media source does not exist: {source}")
    else:
        expressions = "|".join(
            f"0.05*sin(2*PI*{frequency}*t)" for frequency in frequencies
        )
        run([
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            f"aevalsrc={expressions}:s={sample_rate}:d=4:c={profile}",
            "-c:a", "pcm_s16le", "-y", str(source),
        ])

    observed = probe_local_file(source)
    if not observed.audio_tracks:
        raise SystemExit("Generated source has no probed audio track.")
    source_format = Format(MediaType.audio, audio=observed.audio_tracks[0])
    if source_format.audio.channels != len(frequencies) or source_format.audio.channel_layout != profile:
        raise SystemExit(
            f"Expected a {profile} fixture; got {source_format.audio.channels} channels "
            f"with layout {source_format.audio.channel_layout!r}."
        )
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
    result = execute_ffmpeg_plan(plan, source, output, inventory=build)
    if result.observed.audio_tracks[0].channel_layout != "stereo":
        raise SystemExit("Verified transform output is not stereo.")

    sink = f"ozma_downmix_{os.getpid()}"
    module_id = run([
        "pactl", "load-module", "module-null-sink",
        f"sink_name={sink}", "sink_properties=device.description=OzmaDownmixVirtual",
    ])
    capture_path = artifacts / "virtual-stereo-capture.f32le"
    capture_stream = capture_path.open("wb")
    capture = None
    try:
        sinks = run(["pactl", "list", "short", "sinks"])
        if not any(line.split()[1:2] == [sink] for line in sinks.splitlines()):
            raise SystemExit("PipeWire/PulseAudio did not expose the private virtual sink.")
        capture = subprocess.Popen(
            [
                "parec", f"--device={sink}.monitor", "--format=float32le",
                f"--rate={sample_rate}", "--channels=2",
            ],
            stdin=subprocess.DEVNULL, stdout=capture_stream, stderr=subprocess.PIPE,
        )
        time.sleep(0.3)
        run([
            "mpv", "--no-config", "--no-video", "--ao=pulse",
            f"--audio-device=pulse/{sink}", "--end=4", "--really-quiet", "--no-terminal",
            str(output),
        ], timeout=15)
        time.sleep(0.25)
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
    interleaved = array("f")
    interleaved.frombytes(raw[:len(raw) - len(raw) % 4])
    if len(interleaved) < sample_rate * 2:
        raise SystemExit("Virtual sink capture is shorter than one second.")
    channels = [interleaved[index::2] for index in (0, 1)]
    left, right = channels
    if args.source:
        peak = max(abs(sample) for sample in interleaved)
        rms = math.sqrt(sum(sample * sample for sample in interleaved) / len(interleaved))
        channel_metrics = [
            (
                math.sqrt(sum(sample * sample for sample in channel) / len(channel)),
                max(abs(sample) for sample in channel),
            )
            for channel in channels
        ]
        if rms < 0.005 or peak < 0.02 or any(
            channel_rms < 0.005 or channel_peak < 0.02
            for channel_rms, channel_peak in channel_metrics
        ):
            raise SystemExit(
                "Real-media virtual output is silent or too weak in at least one "
                f"stereo channel: RMS={rms:.5f}, peak={peak:.5f}, channels={channel_metrics}"
            )
        print(
            f"Real source: {source}; virtual stereo RMS={rms:.5f}, peak={peak:.5f}; "
            f"left={channel_metrics[0][0]:.5f}/{channel_metrics[0][1]:.5f}, "
            f"right={channel_metrics[1][0]:.5f}/{channel_metrics[1][1]:.5f}"
        )
        print(f"Artifacts: {artifacts}")
        return 0
    measured = {
        "left": {frequency: amplitude(left, frequency, sample_rate) for frequency in frequencies},
        "right": {frequency: amplitude(right, frequency, sample_rate) for frequency in frequencies},
    }
    if min(measured["left"][440], measured["right"][550]) < 0.02:
        raise SystemExit("Virtual output did not capture the stereo front-channel tones.")
    for channel, matrix in expected.items():
        front = 440 if channel == "left" else 550
        for frequency, gain in matrix.items():
            if abs(measured[channel][frequency] / measured[channel][front] - gain) > 0.12:
                raise SystemExit(
                    f"Virtual output {profile} channel gain is outside tolerance: "
                    f"{channel} {frequency} Hz expected {gain}."
                )
        unexpected = set(frequencies) - matrix.keys()
        if any(measured[channel][frequency] > 0.003 for frequency in unexpected):
            raise SystemExit(f"Virtual output has an unexpected or LFE signal on {channel}.")

    print(f"FFmpeg revision: {build.revision}")
    print(f"Transform: {profile} PCM WAV to stereo AAC; verified mapped tones and omitted channels.")
    print(f"Virtual capture samples: {len(interleaved) // 2} per channel at {sample_rate} Hz")
    print(f"Measured tones: {measured}")
    print(f"Artifacts: {artifacts}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
