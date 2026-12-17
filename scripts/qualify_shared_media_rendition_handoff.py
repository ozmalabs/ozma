#!/usr/bin/env python3
"""Measure a synthetic same-edition 720p-to-2160p handoff on virtual outputs.

This exercises local decode and continuity timing only. It does not qualify
provider activation, a two-centre network, or a physical receiver.
"""

from __future__ import annotations

from array import array
import json
import math
import os
from pathlib import Path
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "sdk/conformance/golden/shared-media-library.json"


def run(
    command: list[str], *, capture: bool = False, text: bool = True,
) -> subprocess.CompletedProcess:
    return subprocess.run(
        command, check=True, text=text,
        capture_output=capture,
    )


class MpvIpc:
    def __init__(self, path: Path):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(2)
        deadline = time.monotonic() + 8
        while True:
            try:
                self.sock.connect(str(path))
                break
            except (FileNotFoundError, ConnectionRefusedError):
                if time.monotonic() >= deadline:
                    raise RuntimeError("mpv IPC socket did not become ready")
                time.sleep(0.02)
        self.stream = self.sock.makefile("rwb", buffering=0)
        self.request_id = 0

    def command(self, command: list[object]):
        self.request_id += 1
        request_id = self.request_id
        self.stream.write((json.dumps({
            "command": command, "request_id": request_id,
        }) + "\n").encode())
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            response = json.loads(self.stream.readline())
            if response.get("request_id") != request_id:
                continue
            if response.get("error") == "property unavailable" and command[0] == "get_property":
                return None
            if response.get("error") != "success":
                raise RuntimeError(f"mpv command failed: {response}")
            return response.get("data")
        raise TimeoutError(f"mpv did not answer command {command[0]}")

    def get(self, name: str):
        return self.command(["get_property", name])

    def set(self, name: str, value: object):
        return self.command(["set_property", name, value])

    def wait_until(self, predicate, description: str, timeout: float = 8):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(0.02)
        raise TimeoutError(f"Timed out waiting for {description}")

    def close(self):
        self.stream.close()
        self.sock.close()


def generate_fixture_assets(work: Path) -> tuple[Path, Path]:
    source = work / "shared-edition-source.mkv"
    run([
        "ffmpeg", "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=24",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
        "-t", "12", "-map", "0:v:0", "-map", "1:a:0",
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "30",
        "-g", "24", "-keyint_min", "24", "-sc_threshold", "0",
        "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "128k",
        "-metadata:s:a:0", "language=eng", "-y", str(source),
    ])
    outputs = []
    for name, size in (("720", "1280:720"), ("2160", "3840:2160")):
        target = work / f"shared-edition-{name}.mp4"
        run([
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(source),
            "-map", "0:v:0", "-map", "0:a:0", "-vf", f"scale={size}",
            "-c:v", "libx264", "-preset", "ultrafast", "-crf", "30",
            "-g", "24", "-keyint_min", "24", "-sc_threshold", "0",
            "-pix_fmt", "yuv420p", "-c:a", "copy", "-metadata:s:a:0", "language=eng",
            "-movflags", "+faststart", "-y", str(target),
        ])
        outputs.append(target)
    return outputs[0], outputs[1]


def probe(path: Path) -> dict:
    result = run([
        "ffprobe", "-v", "error", "-show_streams", "-of", "json", str(path),
    ], capture=True)
    return json.loads(result.stdout)


def frame_luma_deviation(path: Path) -> float:
    image = run([
        "ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(path),
        "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1",
    ], capture=True, text=False).stdout
    values = memoryview(image)
    if not values:
        raise RuntimeError("Virtual display capture contained no pixels")
    mean = sum(values) / len(values)
    return math.sqrt(sum((value - mean) ** 2 for value in values) / len(values))


def audio_observation(raw_path: Path) -> tuple[float, float]:
    data = raw_path.read_bytes()
    samples = array("h")
    samples.frombytes(data[:len(data) - len(data) % 2])
    left = samples[::2]
    windows = []
    window_size = 12_000
    for start in range(0, len(left) - window_size + 1, window_size):
        values = left[start:start + window_size]
        rms = math.sqrt(sum(value * value for value in values) / len(values))
        if rms < 100:
            continue
        crossings = sum(1 for a, b in zip(values, values[1:]) if a <= 0 < b)
        windows.append((crossings * 48_000 / len(values), rms))
    if not windows:
        raise RuntimeError("Virtual audio sink captured no active tone")
    frequency = statistics.median(row[0] for row in windows)
    rms = statistics.median(row[1] for row in windows)
    return frequency, rms


def run_handoff_child(work: Path, source_720: Path, target_2160: Path, sink: str) -> dict:
    ipc_path = work / "mpv-handoff.sock"
    audio_path = work / "audio.raw"
    frame_720 = work / "720-frame.png"
    frame_2160 = work / "2160-frame.png"
    mpv_log = work / "mpv.log"
    audio_capture = subprocess.Popen([
        "parec", "--device", f"{sink}.monitor", "--format=s16le",
        "--rate=48000", "--channels=2",
    ], stdout=audio_path.open("wb"), stderr=subprocess.DEVNULL)
    startup_started = time.monotonic_ns()
    player = subprocess.Popen([
        "mpv", "--no-config", "--force-window=yes", "--fullscreen",
        "--vo=x11", "--ao=pulse", f"--audio-device=pulse/{sink}",
        "--really-quiet", "--no-terminal", "--loop-file=inf",
        f"--input-ipc-server={ipc_path}",
        str(source_720),
    ], stdout=subprocess.DEVNULL, stderr=mpv_log.open("wb"))
    ipc = None
    try:
        ipc = MpvIpc(ipc_path)
        ipc.wait_until(
            lambda: (position := ipc.get("time-pos")) is not None
            and isinstance(position, (int, float)) and position >= 0.5,
            "720p playback to advance",
        )
        first_720_position = float(ipc.get("time-pos"))
        startup_ms = (time.monotonic_ns() - startup_started) / 1_000_000
        run(["import", "-window", "root", str(frame_720)])

        old_position = 3.0
        ipc.command(["seek", old_position, "absolute+exact"])
        ipc.wait_until(
            lambda: isinstance(ipc.get("time-pos"), (int, float))
            and abs(float(ipc.get("time-pos")) - old_position) < 0.15,
            "720p playback to reach the handoff position",
        )
        ipc.set("pause", True)
        handoff_started = time.monotonic_ns()
        ipc.command([
            "loadfile", str(target_2160), "replace", f"start={old_position}",
        ])
        ipc.wait_until(
            lambda: ipc.get("path") == str(target_2160)
            and isinstance(ipc.get("duration"), (int, float))
            and ipc.get("duration") > 0,
            "2160p rendition to load",
        )
        target_loaded_ms = (time.monotonic_ns() - handoff_started) / 1_000_000
        ipc.wait_until(
            lambda: isinstance(ipc.get("time-pos"), (int, float))
            and abs(float(ipc.get("time-pos")) - old_position) < 0.15,
            "2160p rendition to align to the presentation position",
        )
        target_aligned_ms = (time.monotonic_ns() - handoff_started) / 1_000_000
        ipc.set("pause", False)
        ipc.wait_until(
            lambda: isinstance(ipc.get("time-pos"), (int, float))
            and float(ipc.get("time-pos")) > old_position + 0.2,
            "2160p playback to resume and advance",
        )
        handoff_ms = (time.monotonic_ns() - handoff_started) / 1_000_000
        target_position = float(ipc.get("time-pos"))
        run(["import", "-window", "root", str(frame_2160)])
        target_params = ipc.get("video-out-params") or {}
        report = {
            "source720": {
                "height": probe(source_720)["streams"][0]["height"],
                "firstAdvancingPositionSeconds": first_720_position,
                "startupToAdvancingMs": round(startup_ms, 2),
                "frameLumaDeviation": round(frame_luma_deviation(frame_720), 2),
            },
            "target2160": {
                "height": probe(target_2160)["streams"][0]["height"],
                "outputHeight": target_params.get("h"),
                "positionSeconds": round(target_position, 3),
                "frameLumaDeviation": round(frame_luma_deviation(frame_2160), 2),
            },
            "handoff": {
                "sameEditionSource": True,
                "positionSeconds": old_position,
                "pauseMs": round(handoff_ms, 2),
                "targetLoadedMs": round(target_loaded_ms, 2),
                "targetAlignedMs": round(target_aligned_ms, 2),
                "resumeToAdvanceMs": round(handoff_ms - target_aligned_ms, 2),
            },
            "artifacts": str(work),
        }
        return report
    finally:
        if ipc is not None:
            try:
                ipc.command(["quit"])
            except (OSError, RuntimeError, TimeoutError):
                player.terminate()
            ipc.close()
        try:
            player.wait(timeout=5)
        except subprocess.TimeoutExpired:
            player.kill()
            player.wait(timeout=5)
        audio_capture.send_signal(signal.SIGINT)
        try:
            audio_capture.wait(timeout=3)
        except subprocess.TimeoutExpired:
            audio_capture.kill()
            audio_capture.wait(timeout=3)


def main() -> None:
    if len(sys.argv) > 1 and sys.argv[1] == "--xvfb-child":
        work = Path(sys.argv[2])
        report = run_handoff_child(
            work, work / "shared-edition-720.mp4",
            work / "shared-edition-2160.mp4", sys.argv[3],
        )
        (work / "report.json").write_text(json.dumps(report, indent=2, sort_keys=True))
        print(json.dumps(report, indent=2, sort_keys=True))
        return

    requirements = ("ffmpeg", "ffprobe", "mpv", "xvfb-run", "pactl", "parec", "import")
    for tool in requirements:
        if subprocess.run(["sh", "-c", "command -v \"$1\" >/dev/null", "_", tool]).returncode:
            raise SystemExit(f"Required qualification tool is missing: {tool}")
    fixture = json.loads(FIXTURE.read_text())
    preference = fixture["playbackPreference"]
    if preference["maxInterruptionMs"] != 500:
        raise SystemExit("The shared fixture interruption allowance changed; review this qualifier.")
    if len(sys.argv) == 3 and sys.argv[1] == "--reuse-assets":
        work = Path(sys.argv[2]).resolve(strict=True)
        source_720, target_2160 = (
            work / "shared-edition-720.mp4", work / "shared-edition-2160.mp4",
        )
        if not all(asset.is_file() for asset in (source_720, target_2160)):
            raise SystemExit("The requested reuse directory has no complete rendition fixture")
    else:
        work = Path(tempfile.mkdtemp(prefix="ozma-shared-handoff."))
        source_720, target_2160 = generate_fixture_assets(work)
    for asset in (source_720, target_2160):
        tracks = probe(asset)["streams"]
        if not any(stream.get("codec_type") == "audio" and stream.get("tags", {}).get("language") == "eng"
                   for stream in tracks):
            raise SystemExit(f"Required English audio track is missing from {asset.name}")

    sink = "ozma_shared_handoff"
    module_id = run([
        "pactl", "load-module", "module-null-sink", f"sink_name={sink}",
        "sink_properties=device.description=OzmaSharedHandoff",
    ], capture=True).stdout.strip()
    try:
        command = [
            "xvfb-run", "-a", "-s", "-screen 0 1280x1024x24 -nolisten tcp",
            sys.executable, str(Path(__file__).resolve()), "--xvfb-child", str(work), sink,
        ]
        run(command)
        report = json.loads((work / "report.json").read_text())
        frequency, rms = audio_observation(work / "audio.raw")
        report["virtualAudio"] = {"sampleRateHz": 48000, "channels": 2,
                                  "frequencyHz": frequency, "rms": round(rms, 2)}
        print(json.dumps(report, indent=2, sort_keys=True))
        if report["handoff"]["pauseMs"] > preference["maxInterruptionMs"]:
            raise SystemExit(
                f"Measured handoff {report['handoff']['pauseMs']:.2f} ms exceeds "
                f"the {preference['maxInterruptionMs']} ms allowance"
            )
        if report["source720"]["frameLumaDeviation"] < 10 or report["target2160"]["frameLumaDeviation"] < 10:
            raise SystemExit("A virtual-display capture did not contain a decoded moving frame")
        if not 400 <= frequency <= 480 or rms < 100:
            raise SystemExit("Virtual audio did not contain the required 440 Hz tone")
        print("Same-edition virtual-output rendition handoff passed the fixture continuity bound.")
    finally:
        run(["pactl", "unload-module", module_id])


if __name__ == "__main__":
    main()
