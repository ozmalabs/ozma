#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Transcode a verified real source on the GTX 1660 SUPER and play the result."""

from __future__ import annotations

import array
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
from qualify_jellyfin_delta_selectivity import SAMPLE_BYTES, SAMPLE_SHA256, SAMPLE_URL, download_sample


GPU_UUID = "GPU-e88e2536-789f-8b56-b2c0-db9e1197497b"
GPU_INDEX = "0"
SINK = "ozma_real_nvenc_virtual"


def run(args: list[str], **kwargs) -> subprocess.CompletedProcess:
    return subprocess.run(args, check=True, **kwargs)


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Transcode a verified real source on the GTX 1660 SUPER and play it through virtual outputs."
    )
    parser.add_argument(
        "--evidence-dir", type=Path,
        help="write protected evidence to a new directory instead of the legacy default",
    )
    args = parser.parse_args()
    report: dict[str, object] = {
        "date": __import__("datetime").datetime.now().astimezone().date().isoformat(),
        "qualification": "real Sintel source NVDEC/NVENC transcode and virtual output playback",
        "source_url": SAMPLE_URL,
        "source_bytes_expected": SAMPLE_BYTES,
        "source_sha256_expected": SAMPLE_SHA256,
        "gpu": {"index": int(GPU_INDEX), "uuid": GPU_UUID, "ordering": "CUDA_DEVICE_ORDER=PCI_BUS_ID"},
    }
    if args.evidence_dir is None:
        evidence = Path.home() / ".config/ozma/media-qualification/evidence/real-source-nvenc-virtual-output-2026-12-15"
        evidence.mkdir(parents=True, exist_ok=True, mode=0o700)
    else:
        evidence = args.evidence_dir.expanduser().resolve()
        evidence.mkdir(parents=True, exist_ok=False, mode=0o700)
    sink_module = None
    work = Path(tempfile.mkdtemp(prefix="ozma-real-nvenc-"))
    work.chmod(0o700)
    try:
        source = work / "sintel-trailer.mp4"
        output = work / "sintel-transcoded.mp4"
        download_sample(source)
        report["source_bytes"] = source.stat().st_size
        report["source_sha256"] = hashlib.sha256(source.read_bytes()).hexdigest()

        listing = run(
            ["nvidia-smi", "--query-gpu=index,name,uuid,pci.bus_id", "--format=csv,noheader"],
            capture_output=True, text=True,
        ).stdout.strip().splitlines()
        gpu_rows = [line for line in listing if GPU_UUID in line]
        if len(gpu_rows) != 1 or not gpu_rows[0].startswith(f"{GPU_INDEX}, NVIDIA GeForce GTX 1660 SUPER,"):
            raise RuntimeError("Configured GPU index no longer identifies the GTX 1660 SUPER")
        report["gpu"]["nvidia_smi"] = gpu_rows[0]

        ffmpeg_log = work / "ffmpeg.log"
        command = [
            "ffmpeg", "-hide_banner", "-y", "-loglevel", "verbose",
            "-hwaccel", "cuda", "-hwaccel_output_format", "cuda", "-re", "-stream_loop", "-1",
            "-i", str(source), "-t", "22", "-map", "0:v:0", "-map", "0:a:0?",
            "-vf", "hwdownload,format=nv12",
            "-c:v", "h264_nvenc", "-gpu", GPU_INDEX, "-preset", "p4", "-b:v", "2M",
            "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "128k", "-movflags", "+faststart",
            str(output),
        ]
        process = subprocess.Popen(
            command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            stderr=ffmpeg_log.open("wb"), env={**os.environ, "CUDA_DEVICE_ORDER": "PCI_BUS_ID"},
        )
        observed = set()
        deadline = time.monotonic() + 40
        while process.poll() is None and time.monotonic() < deadline:
            query = subprocess.run(
                ["nvidia-smi", "--query-compute-apps=pid,gpu_uuid", "--format=csv,noheader"],
                capture_output=True, text=True, timeout=5,
            )
            if query.returncode == 0:
                for line in query.stdout.splitlines():
                    fields = [field.strip() for field in line.split(",", 1)]
                    if len(fields) == 2 and fields[0] == str(process.pid):
                        observed.add(fields[1])
            time.sleep(0.2)
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=5)
            raise RuntimeError("NVENC transcode exceeded its 40 second bound")
        log_text = ffmpeg_log.read_text(errors="replace")
        if process.returncode != 0:
            failure_log = evidence / "ffmpeg-failure.log"
            shutil.copyfile(ffmpeg_log, failure_log)
            failure_log.chmod(0o600)
            raise RuntimeError("FFmpeg real-source transcode failed: " + " | ".join(log_text.splitlines()[-8:]))
        if GPU_UUID not in observed:
            raise RuntimeError(f"nvidia-smi did not attribute FFmpeg PID to the GTX 1660 SUPER: {sorted(observed)}")
        if "h264_nvenc" not in log_text:
            raise RuntimeError("FFmpeg diagnostics did not confirm the requested NVENC encoder")
        shutil.copyfile(ffmpeg_log, evidence / "ffmpeg.log")
        (evidence / "ffmpeg.log").chmod(0o600)
        (evidence / "ffmpeg-failure.log").unlink(missing_ok=True)
        report["transcode"] = {
            "video_encoder": "h264_nvenc", "hardware_decode": "cuda",
            "gpu_index_argument": GPU_INDEX,
            "ffmpeg_cuda_diagnostics": [line.strip() for line in log_text.splitlines()
                                        if "cuda" in line.casefold() and len(line) < 500],
            "output_bytes": output.stat().st_size,
            "observed_gpu_uuids_for_ffmpeg_pid": sorted(observed),
        }
        probe = json.loads(run([
            "ffprobe", "-v", "error", "-show_entries",
            "format=duration:stream=index,codec_type,codec_name,width,height,pix_fmt",
            "-of", "json", str(output),
        ], capture_output=True, text=True).stdout)
        video = [stream for stream in probe["streams"] if stream["codec_type"] == "video"]
        audio = [stream for stream in probe["streams"] if stream["codec_type"] == "audio"]
        if len(video) != 1 or video[0].get("codec_name") != "h264" or not audio:
            raise RuntimeError("Transcoded output did not retain the expected H.264 video and audio")
        report["output_probe"] = {"video": video[0], "audio": audio[0], "duration": probe["format"].get("duration")}

        prior_sink = run(["pactl", "get-default-sink"], capture_output=True, text=True).stdout.strip()
        sink_module = run([
            "pactl", "load-module", "module-null-sink", f"sink_name={SINK}",
            "sink_properties=device.description=OzmaRealNvencVirtual",
        ], capture_output=True, text=True).stdout.strip()
        work_audio = work / "audio.raw"
        audio_file = work_audio.open("wb")
        capture = subprocess.Popen(
            ["parec", f"--device={SINK}.monitor", "--format=s16le", "--rate=48000", "--channels=2"],
            stdout=audio_file, stderr=subprocess.DEVNULL,
        )
        socket_path = work / "mpv.sock"
        frame = evidence / "decoded-frame.png"
        player = subprocess.Popen([
            "xvfb-run", "-a", "-s", "-screen 0 1280x720x24", "mpv", "--no-config",
            "--vo=x11", "--hwdec=nvdec", "--ao=pulse", f"--audio-device=pulse/{SINK}",
            "--really-quiet", "--no-terminal", f"--input-ipc-server={socket_path}", str(output),
        ], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
        try:
            socket_deadline = time.monotonic() + 8
            while not socket_path.exists() and player.poll() is None and time.monotonic() < socket_deadline:
                time.sleep(0.05)
            if player.poll() is not None:
                stderr = player.stderr.read() if player.stderr is not None else ""
                raise RuntimeError(f"mpv exited before opening its IPC socket: {stderr[-4000:]}")
            if not socket_path.exists():
                player.terminate()
                player.wait(timeout=5)
                stderr = player.stderr.read() if player.stderr is not None else ""
                raise RuntimeError(f"mpv did not open its IPC socket within 8 seconds: {stderr[-4000:]}")
            avsync = run(
                [sys.executable, str(ROOT / "scripts/capture_mpv_avsync.py"),
                 str(socket_path), str(frame), "mpv"],
                timeout=12, capture_output=True, text=True,
            )
            controls = run(
                [sys.executable, str(ROOT / "scripts/qualify_mpv_seek_resume.py"),
                 str(socket_path), "5"],
                timeout=25, capture_output=True, text=True,
            )
            player.wait(timeout=5)
        finally:
            if player.poll() is None:
                player.terminate()
                player.wait(timeout=5)
            capture.terminate()
            capture.wait(timeout=5)
            audio_file.close()
        pcm = work_audio.read_bytes()
        samples = array.array("h")
        samples.frombytes(pcm[:len(pcm) - len(pcm) % 2])
        rms = math.sqrt(sum(value * value for value in samples) / max(1, len(samples)))
        if rms < 100 or not frame.is_file() or frame.stat().st_size < 1024:
            raise RuntimeError("Virtual output did not produce both decoded video and audible signal")
        if run(["pactl", "get-default-sink"], capture_output=True, text=True).stdout.strip() != prior_sink:
            raise RuntimeError("Qualification changed the system default audio sink")
        report["playback"] = {
            "player": "mpv", "virtual_display_frame": str(frame),
            "virtual_audio_capture_bytes": len(pcm), "virtual_audio_rms": round(rms, 2),
            "avsync": avsync.stdout.strip(), "controls": controls.stdout.strip(),
            "system_default_sink_unchanged": True,
        }
    finally:
        if sink_module:
            subprocess.run(["pactl", "unload-module", sink_module], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(work, ignore_errors=True)
    report_path = evidence / "report.json"
    report_path.write_text(json.dumps(report, indent=2) + "\n")
    report_path.chmod(0o600)
    frame_path = evidence / "decoded-frame.png"
    if frame_path.exists():
        frame_path.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"protected_evidence={report_path}")


if __name__ == "__main__":
    main()
