#!/usr/bin/env python3
"""Qualify a sustained synthetic local media playback run.

This script creates a private temporary packaged Python media service
(``scripts/ozma_media_service.py``) with the opt-in shared SQLite playback
store enabled, generates one long synthetic H.264/AAC clip, and drives the
release ``ozma-media-native`` CLI with real headless ``mpv`` over loopback
HTTP paths:

* a sustained direct playback session held for at least two 60-second lease
  TTLs, with automatic client heartbeats, pause, seek, resume and stop;
* a new client process resuming from controller-persisted progress;
* an HLS playback session through the controller's HLS packager and proxy,
  with heartbeats, pause, seek, resume and stop, optionally preceded by
  repeated fresh-client HLS start/stop/cleanup trials (`--hls-start-trials`);
* a final resume after the HLS stop.

It also records a read-only inventory of FFmpeg, mpv, GPU and physical-output
availability, and can optionally run one explicit synthetic GPU encode inside
the private temporary directory.  No live provider, physical display, host
audio device, or host media configuration is used.  Playback relies on mpv's
null video/audio outputs (``--vo=null --ao=null``) and an ephemeral loopback
port.  Credentials and lease secrets are kept out of argv, output, state files
and the JSON report; temporary state and processes are removed in ``finally``.

Scope: local synthetic sustained Python-service playback only.  It is not a
Rust cutover sign-off, a deployment/load test, or a physical output/audio,
provider, network or multi-host qualification.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass, replace
import hashlib
import json
import math
import os
from pathlib import Path
import queue
import re
import shutil
import socket
import sqlite3
import stat
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from typing import Any, Callable, Iterable, Mapping, Sequence

import httpx

REPO_ROOT = Path(__file__).resolve().parents[1]
SERVICE_SCRIPT = REPO_ROOT / "scripts" / "ozma_media_service.py"
DEFAULT_NATIVE_BINARY = REPO_ROOT / "ozma-media-native" / "target" / "release" / "ozma-media-native"
PROJECT_VENV_PYTHON = REPO_ROOT.parent / "ozma" / ".venv" / "bin" / "python"

REPORT_SCHEMA = "ozma.media-sustained-qualification/1"
SCOPE_LABEL = "local-disposable-synthetic-sustained-only"
FIXTURE_TITLE = "Sustained Fixture"

LEASE_TTL_SECONDS = 60.0
HEARTBEAT_INTERVAL_SECONDS = 20.0
MIN_SUSTAINED_SECONDS = 125.0
DEFAULT_DIRECT_SECONDS = 130.0
DEFAULT_HLS_SECONDS = 45.0
MIN_HLS_SECONDS = 25.0
MAX_SUSTAINED_SECONDS = 600.0
MAX_CLIP_SECONDS = 3600.0
MAX_CLIP_BYTES = 256 * 1024 * 1024
MAX_HLS_PACKAGE_BYTES = 512 * 1024 * 1024
MAX_HLS_PACKAGE_FILES = 5000
MAX_NATIVE_OUTPUT_LINES = 4000
GPU_PROBE_MIN_FREE_MIB = 512.0
GPU_PROBE_TIMEOUT_SECONDS = 30.0

LOOPBACK_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})

FORBIDDEN_LIVE_ROOTS = (
    Path("/etc/ozma"),
    Path("/etc/ozma-media"),
    Path("/var/lib/ozma"),
    Path("/var/lib/ozma-node"),
    Path("/var/lib/ozma-media"),
    Path("/run/ozma"),
    Path("/run/ozma-node"),
)


class SustainedQualificationError(RuntimeError):
    """Sanitized qualification failure without credential values."""


@dataclass(frozen=True)
class RunOptions:
    tmp_parent: str | None = None
    direct_seconds: float = DEFAULT_DIRECT_SECONDS
    hls_seconds: float = DEFAULT_HLS_SECONDS
    clip_seconds: float | None = None
    width: int = 640
    height: int = 360
    fps: int = 24
    seek_seconds: float = 15.0
    probe_gpu_encode: bool = False
    gpu_index: int = 0
    hls_encoder: str = "libx264"
    hls_start_trials: int = 1
    mpv: str | None = None
    native_bin: str | None = None
    max_wall_seconds: float | None = None


def _log(message: str) -> None:
    print(f"[sustained] {message}", file=sys.stderr, flush=True)


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise SustainedQualificationError(message)


def _finite_number(value: Any, name: str) -> float:
    if (
        isinstance(value, bool)
        or not isinstance(value, (int, float))
        or not math.isfinite(float(value))
    ):
        raise SustainedQualificationError(f"{name} must be a finite number.")
    return float(value)


def validate_options(options: RunOptions) -> RunOptions:
    """Validate finite, bounded configuration and derive the clip duration."""
    direct = _finite_number(options.direct_seconds, "direct_seconds")
    hls = _finite_number(options.hls_seconds, "hls_seconds")
    if not MIN_SUSTAINED_SECONDS <= direct <= MAX_SUSTAINED_SECONDS:
        raise SustainedQualificationError(
            f"direct_seconds must be from {MIN_SUSTAINED_SECONDS:.0f} to "
            f"{MAX_SUSTAINED_SECONDS:.0f} seconds for a two-TTL sustained run."
        )
    if not MIN_HLS_SECONDS <= hls <= MAX_SUSTAINED_SECONDS:
        raise SustainedQualificationError(
            f"hls_seconds must be from {MIN_HLS_SECONDS:.0f} to "
            f"{MAX_SUSTAINED_SECONDS:.0f} seconds."
        )
    width = options.width
    height = options.height
    fps = options.fps
    if (
        isinstance(width, bool)
        or not isinstance(width, int)
        or not 160 <= width <= 1280
        or width % 2
    ):
        raise SustainedQualificationError("width must be an even integer from 160 to 1280.")
    if (
        isinstance(height, bool)
        or not isinstance(height, int)
        or not 90 <= height <= 720
        or height % 2
    ):
        raise SustainedQualificationError("height must be an even integer from 90 to 720.")
    if width * height > 1280 * 720:
        raise SustainedQualificationError("video pixel area exceeds the 1280x720 bound.")
    if isinstance(fps, bool) or not isinstance(fps, int) or not 1 <= fps <= 60:
        raise SustainedQualificationError("fps must be an integer from 1 to 60.")
    seek = _finite_number(options.seek_seconds, "seek_seconds")
    if not 0 < seek <= 120:
        raise SustainedQualificationError("seek_seconds must be greater than 0 and at most 120.")
    if options.clip_seconds is None:
        clip = max(180.0, direct + 30.0, hls + 30.0, seek + 30.0)
    else:
        clip = _finite_number(options.clip_seconds, "clip_seconds")
    minimum_clip = max(direct + 5.0, hls + 5.0, seek + 5.0, 30.0)
    if not minimum_clip <= clip <= MAX_CLIP_SECONDS:
        raise SustainedQualificationError(
            f"clip_seconds must be from {minimum_clip:.0f} to {MAX_CLIP_SECONDS:.0f} "
            "seconds and longer than every playback/seek window."
        )
    if options.hls_encoder not in {"libx264", "h264_nvenc"}:
        raise SustainedQualificationError("hls_encoder must be libx264 or h264_nvenc.")
    if (
        isinstance(options.hls_start_trials, bool)
        or not isinstance(options.hls_start_trials, int)
        or not 1 <= options.hls_start_trials <= 10
    ):
        raise SustainedQualificationError("hls_start_trials must be an integer from 1 to 10.")
    if (
        isinstance(options.gpu_index, bool)
        or not isinstance(options.gpu_index, int)
        or not 0 <= options.gpu_index <= 64
    ):
        raise SustainedQualificationError("gpu_index must be an integer from 0 to 64.")
    if options.max_wall_seconds is None:
        wall_budget = max(300.0, direct + hls + 240.0)
    else:
        wall_budget = _finite_number(options.max_wall_seconds, "max_wall_seconds")
        if not direct + hls + 120.0 <= wall_budget <= 7200.0:
            raise SustainedQualificationError(
                "max_wall_seconds must cover both playback windows plus 120 seconds and be at most 7200."
            )
    if options.mpv is not None and not str(options.mpv).strip():
        raise SustainedQualificationError("mpv path must not be empty.")
    if options.native_bin is not None and not str(options.native_bin).strip():
        raise SustainedQualificationError("native_bin path must not be empty.")
    return replace(
        options,
        direct_seconds=direct,
        hls_seconds=hls,
        clip_seconds=clip,
        seek_seconds=seek,
        max_wall_seconds=wall_budget,
    )


# ---------------------------------------------------------------------------
# Pure parsing, redaction and evidence invariants
# ---------------------------------------------------------------------------


def redact_secrets(text: str, secrets: Iterable[str | None]) -> str:
    result = str(text)
    for secret in sorted({s for s in secrets if isinstance(s, str) and s}, key=len, reverse=True):
        result = result.replace(secret, "<redacted>")
    return result


def parse_equals_fields(line: str) -> dict[str, str]:
    return {
        match.group(1): match.group(2)
        for match in re.finditer(r"([A-Za-z_][A-Za-z0-9_]*)=([^\s]+)", line)
    }


def parse_colon_fields(line: str) -> dict[str, str]:
    return {
        match.group(1): match.group(2)
        for match in re.finditer(r"(?:^|\s)([a-z_][a-z0-9_]*):\s*([^\s]+)", line)
    }


def assert_loopback_origin(origin: str) -> None:
    parsed = urllib.parse.urlsplit(origin)
    if (
        parsed.scheme != "http"
        or parsed.hostname not in LOOPBACK_HOSTS
        or parsed.username is not None
        or parsed.password is not None
        or parsed.path not in {"", "/"}
        or parsed.query
        or parsed.fragment
    ):
        raise SustainedQualificationError("only a plain loopback HTTP origin is permitted.")


def assert_sustained_heartbeat_evidence(
    samples: Sequence[Mapping[str, Any]],
    *,
    initial_sequence: int,
    required_seconds: float = MIN_SUSTAINED_SECONDS,
    ttl_seconds: float = LEASE_TTL_SECONDS,
    heartbeat_interval_seconds: float = HEARTBEAT_INTERVAL_SECONDS,
) -> dict[str, Any]:
    """Assert that one session stayed active past two TTLs via heartbeats."""
    if not samples:
        raise SustainedQualificationError("no playback observations were recorded.")
    ordered = sorted(samples, key=lambda item: float(item.get("elapsed_seconds", 0.0)))
    if float(ordered[-1].get("elapsed_seconds", 0.0)) < required_seconds:
        raise SustainedQualificationError(
            "playback observation window did not reach the required wall-clock duration."
        )
    previous = initial_sequence
    changes: list[dict[str, Any]] = []
    for sample in ordered:
        state = sample.get("server_state")
        active = sample.get("server_active")
        elapsed = float(sample.get("elapsed_seconds", 0.0))
        lease_elapsed = float(sample.get("lease_elapsed_seconds", elapsed))
        sequence = sample.get("server_sequence")
        if type(sequence) is not int or sequence < previous:
            raise SustainedQualificationError("server playback sequence moved backwards or was invalid.")
        if lease_elapsed > 2.0 and (state != "playing" or active is not True):
            raise SustainedQualificationError(
                "playback session was not active and playing during the sustained window."
            )
        if sequence > previous:
            changes.append({
                "elapsed_seconds": round(elapsed, 3),
                "lease_elapsed_seconds": round(lease_elapsed, 3),
                "sequence": sequence,
            })
            previous = sequence
    one_ttl = [
        item for item in ordered
        if float(item.get("lease_elapsed_seconds", item.get("elapsed_seconds", 0.0))) >= ttl_seconds
    ]
    two_ttl = [
        item for item in ordered
        if float(item.get("lease_elapsed_seconds", item.get("elapsed_seconds", 0.0)))
        >= 2.0 * ttl_seconds
    ]
    if not one_ttl:
        raise SustainedQualificationError("no observation covered the first lease TTL.")
    if not two_ttl:
        raise SustainedQualificationError("no observation covered two lease TTLs.")
    if any(
        item.get("server_state") != "playing" or item.get("server_active") is not True
        for item in two_ttl
    ):
        raise SustainedQualificationError("session was not active past two lease TTLs.")
    minimum_heartbeats = max(
        5, int(math.floor((required_seconds - 5.0) / heartbeat_interval_seconds)) - 1,
    )
    if len(changes) < minimum_heartbeats:
        raise SustainedQualificationError(
            "insufficient heartbeat renewals were observed across the sustained window."
        )
    last_change = float(changes[-1]["lease_elapsed_seconds"])
    if last_change < 2.0 * ttl_seconds - 2.0 * heartbeat_interval_seconds:
        raise SustainedQualificationError("heartbeat renewals did not span two lease TTL windows.")
    return {
        "heartbeats_observed": len(changes),
        "minimum_expected_heartbeats": minimum_heartbeats,
        "first_heartbeat_lease_elapsed_seconds": changes[0]["lease_elapsed_seconds"],
        "last_heartbeat_lease_elapsed_seconds": changes[-1]["lease_elapsed_seconds"],
        "active_after_first_ttl": True,
        "active_after_second_ttl": True,
        "sustained_seconds_observed": round(float(ordered[-1]["elapsed_seconds"]), 3),
    }


def assert_short_heartbeat_evidence(
    samples: Sequence[Mapping[str, Any]],
    *,
    initial_sequence: int,
    required_seconds: float,
) -> dict[str, Any]:
    """Assert one shorter path stayed active and renewed at least once."""
    if not samples:
        raise SustainedQualificationError("no playback observations were recorded.")
    ordered = sorted(samples, key=lambda item: float(item.get("elapsed_seconds", 0.0)))
    if float(ordered[-1].get("elapsed_seconds", 0.0)) < required_seconds:
        raise SustainedQualificationError("short playback window did not reach its duration.")
    previous = initial_sequence
    changes = 0
    for sample in ordered:
        sequence = sample.get("server_sequence")
        if type(sequence) is not int or sequence < previous:
            raise SustainedQualificationError("server playback sequence moved backwards or was invalid.")
        if float(sample.get("elapsed_seconds", 0.0)) > 2.0 and (
            sample.get("server_state") != "playing" or sample.get("server_active") is not True
        ):
            raise SustainedQualificationError("playback session was not active and playing.")
        if sequence > previous:
            changes += 1
            previous = sequence
    if ordered[-1].get("server_state") != "playing" or ordered[-1].get("server_active") is not True:
        raise SustainedQualificationError("final observation was not active playback.")
    if changes < 1:
        raise SustainedQualificationError("no heartbeat renewal was observed.")
    return {
        "heartbeats_observed": changes,
        "sustained_seconds_observed": round(float(ordered[-1]["elapsed_seconds"]), 3),
    }


# ---------------------------------------------------------------------------
# Read-only inventory and optional temporary GPU encode probe
# ---------------------------------------------------------------------------


def _safe_command_result(completed: subprocess.CompletedProcess[str]) -> dict[str, Any]:
    return {
        "returncode": completed.returncode,
        "stdout": (completed.stdout or "")[:256 * 1024],
        "stderr": (completed.stderr or "")[:32 * 1024],
    }


def _run_readonly_command(
    command: Sequence[str], *, timeout: float = 10.0,
) -> dict[str, Any]:
    try:
        completed = subprocess.run(
            list(command),
            capture_output=True,
            text=True,
            timeout=timeout,
            env=_isolated_env_for_commands(),
            check=False,
        )
    except subprocess.TimeoutExpired:
        return {"returncode": None, "stdout": "", "stderr": "timeout", "error": "timed out"}
    except OSError as exc:
        return {
            "returncode": None,
            "stdout": "",
            "stderr": "",
            "error": type(exc).__name__,
        }
    return _safe_command_result(completed)


def _printable_command_error(result: Mapping[str, Any]) -> str | None:
    if result.get("error"):
        return str(result["error"])
    if result.get("returncode") not in (0, None):
        return f"exit {result.get('returncode')}"
    return None


def _first_line(text: str) -> str:
    for line in text.splitlines():
        if line.strip():
            return line.strip()[:300]
    return ""


def collect_inventory(
    *,
    ffmpeg: str | None = None,
    ffprobe: str | None = None,
    mpv: str | None = None,
    gpu_probe: Mapping[str, Any] | None = None,
) -> dict[str, Any]:
    """Collect read-only tool, GPU, physical-output and audio presence facts."""
    ffmpeg_path = ffmpeg or shutil.which("ffmpeg")
    ffprobe_path = ffprobe or shutil.which("ffprobe")
    mpv_path = mpv or shutil.which("mpv")

    ffmpeg_info: dict[str, Any] = {"available": bool(ffmpeg_path), "path": ffmpeg_path}
    encoders: list[str] = []
    hwaccels: list[str] = []
    if ffmpeg_path:
        version = _run_readonly_command([ffmpeg_path, "-version"])
        ffmpeg_info["version"] = _first_line(str(version.get("stdout", "")))
        listed = _run_readonly_command([ffmpeg_path, "-hide_banner", "-encoders"])
        if listed.get("returncode") == 0:
            for raw in str(listed.get("stdout", "")).splitlines():
                match = re.match(r"^\s*[VAS][A-Za-z.]{4,}\s+(\S+)", raw)
                if match:
                    encoders.append(match.group(1))
        decoders: list[str] = []
        decoded = _run_readonly_command([ffmpeg_path, "-hide_banner", "-decoders"])
        if decoded.get("returncode") == 0:
            for raw in str(decoded.get("stdout", "")).splitlines():
                match = re.match(r"^\s*[VAS][A-Za-z.]{4,}\s+(\S+)", raw)
                if match:
                    decoders.append(match.group(1))
        ffmpeg_info["encoders"] = {
            "libx264": "libx264" in encoders,
            "h264_nvenc": "h264_nvenc" in encoders,
            "h264_decoder": "h264" in decoders,
        }
        hw = _run_readonly_command([ffmpeg_path, "-hide_banner", "-hwaccels"])
        if hw.get("returncode") == 0:
            for raw in str(hw.get("stdout", "")).splitlines():
                stripped = raw.strip()
                if stripped and not stripped.lower().startswith("hardware acceleration"):
                    hwaccels.append(stripped.split()[0])
        ffmpeg_info["hwaccels"] = sorted(set(hwaccels))
        ffmpeg_info["h264_encoder_names"] = sorted(
            name for name in encoders if "264" in name.lower() or "nvenc" in name.lower()
        )

    ffprobe_info: dict[str, Any] = {"available": bool(ffprobe_path), "path": ffprobe_path}
    if ffprobe_path:
        version = _run_readonly_command([ffprobe_path, "-version"])
        ffprobe_info["version"] = _first_line(str(version.get("stdout", "")))

    mpv_info: dict[str, Any] = {"available": bool(mpv_path), "path": mpv_path}
    if mpv_path:
        version = _run_readonly_command([mpv_path, "--version"])
        lines = [line.strip() for line in str(version.get("stdout", "")).splitlines() if line.strip()]
        mpv_info["version"] = lines[0] if lines else ""
        mpv_info["ffmpeg_library"] = next(
            (line for line in lines if "FFmpeg version" in line), "",
        )

    gpu_devices: list[dict[str, Any]] = []
    gpu_error: str | None = None
    if shutil.which("nvidia-smi"):
        query = _run_readonly_command(
            [
                "nvidia-smi",
                "--query-gpu=index,name,memory.total,memory.free,driver_version",
                "--format=csv,noheader,nounits",
            ],
            timeout=10.0,
        )
        problem = _printable_command_error(query)
        if problem:
            gpu_error = problem
        else:
            for raw in str(query.get("stdout", "")).splitlines():
                parts = [part.strip() for part in raw.split(",")]
                if len(parts) != 5 or not parts[0].isdigit():
                    continue
                try:
                    total = float(parts[2])
                    free = float(parts[3])
                except ValueError:
                    continue
                gpu_devices.append({
                    "index": int(parts[0]),
                    "name": parts[1],
                    "memory_total_mib": round(total, 1),
                    "memory_free_mib": round(free, 1),
                    "driver_version": parts[4],
                })
    else:
        gpu_error = "nvidia-smi unavailable"

    connectors: list[dict[str, Any]] = []
    drm_root = Path("/sys/class/drm")
    if drm_root.is_dir():
        for status_path in sorted(drm_root.glob("card*-*/status")):
            try:
                status = status_path.read_text(encoding="utf-8").strip()
            except OSError:
                continue
            modes_path = status_path.parent / "modes"
            try:
                has_modes = bool(modes_path.read_text(encoding="utf-8").strip())
            except OSError:
                has_modes = False
            connectors.append({
                "connector": status_path.parent.name,
                "status": status,
                "modes": has_modes,
            })
    connected = [item for item in connectors if item["status"] == "connected"]

    asound_cards = Path("/proc/asound/cards")
    try:
        card_count = sum(
            1 for line in asound_cards.read_text(encoding="utf-8").splitlines()
            if re.match(r"^\s*\d+\s+\[", line)
        )
    except OSError:
        card_count = 0

    return {
        "read_only": True,
        "ffmpeg": ffmpeg_info,
        "ffprobe": ffprobe_info,
        "mpv": mpv_info,
        "gpu": {
            "available": bool(gpu_devices),
            "source": "nvidia-smi --query-gpu (read-only)",
            "devices": gpu_devices,
            "error": gpu_error,
        },
        "physical_outputs": {
            "source": "/sys/class/drm connectors (read-only)",
            "connectors": connectors,
            "connected_count": len(connected),
            "available": bool(connected),
            "display_env_present": bool(os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY")),
            "used_by_this_run": False,
        },
        "host_audio": {
            "read_only_inventory": True,
            "changed_by_this_run": False,
            "proc_asound_card_count": card_count,
            "mpv_output_mode": "null",
        },
        "gpu_probe": dict(gpu_probe) if gpu_probe is not None else {
            "requested": False,
            "attempted": False,
            "ok": None,
        },
    }


def probe_gpu_encode(
    temp_root: Path,
    *,
    ffmpeg: str | None,
    ffprobe: str | None,
    gpu_index: int,
    inventory: Mapping[str, Any] | None = None,
    timeout: float = GPU_PROBE_TIMEOUT_SECONDS,
    run_command: Callable[..., dict[str, Any]] = _run_readonly_command,
) -> dict[str, Any]:
    """Optionally encode one second of synthetic video with h264_nvenc in temp."""
    report: dict[str, Any] = {
        "requested": True,
        "attempted": False,
        "ok": False,
        "encoder": "h264_nvenc",
        "gpu_index": gpu_index,
        "temporary_path": True,
        "audio_input": False,
    }
    if not ffmpeg or not ffprobe:
        report["reason"] = "ffmpeg or ffprobe unavailable"
        return report
    encoders = (
        ((inventory or {}).get("ffmpeg") or {}).get("encoders") or {}
        if isinstance(inventory, Mapping) else {}
    )
    if not encoders.get("h264_nvenc"):
        # Re-check directly so a pure inventory object is not mandatory.
        listed = run_command([ffmpeg, "-hide_banner", "-encoders"], timeout=10.0)
        if "h264_nvenc" not in str(listed.get("stdout", "")):
            report["reason"] = "h264_nvenc encoder unavailable"
            return report
    devices = ((inventory or {}).get("gpu") or {}).get("devices") if isinstance(inventory, Mapping) else None
    if isinstance(devices, list) and devices:
        selected = next(
            (device for device in devices if device.get("index") == gpu_index),
            None,
        )
        if selected is None:
            report["reason"] = "requested GPU index is not present"
            return report
        free = selected.get("memory_free_mib")
        if isinstance(free, (int, float)) and free < GPU_PROBE_MIN_FREE_MIB:
            report["reason"] = "requested GPU has insufficient free memory for a safe probe"
            return report
    probe_dir = temp_root / "gpu-probe"
    output = probe_dir / "gpu-probe.mp4"
    if not probe_dir.exists():
        probe_dir.mkdir(mode=0o700)
    os.chmod(probe_dir, 0o700)
    try:
        _require(
            output.parent.resolve(strict=True) == probe_dir.resolve(strict=True),
            "GPU probe output did not stay inside its temporary directory.",
        )
        report["attempted"] = True
        command = [
            ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
            "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=12",
            "-t", "1", "-an", "-c:v", "h264_nvenc", "-gpu", str(gpu_index),
            "-preset", "p4", "-pix_fmt", "yuv420p", "-movflags", "+faststart",
            str(output),
        ]
        encoded = run_command(command, timeout=timeout)
        problem = _printable_command_error(encoded)
        if problem or not output.is_file() or output.is_symlink():
            report["reason"] = f"temporary h264_nvenc encode failed ({problem or 'no output'})"
            return report
        info = output.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_size <= 1024 or info.st_size > 64 * 1024 * 1024:
            report["reason"] = "temporary h264_nvenc output size or type was unexpected"
            return report
        os.chmod(output, 0o600)
        probe = run_command(
            [
                ffprobe, "-v", "error", "-show_entries",
                "stream=codec_name,width,height:format=duration",
                "-of", "json", str(output),
            ],
            timeout=15.0,
        )
        problem = _printable_command_error(probe)
        if problem:
            report["reason"] = f"ffprobe failed on temporary h264_nvenc output ({problem})"
            return report
        try:
            parsed = json.loads(str(probe.get("stdout", "")) or "{}")
        except json.JSONDecodeError:
            parsed = {}
        streams = parsed.get("streams") if isinstance(parsed, dict) else None
        video = next(
            (row for row in streams or () if isinstance(row, dict) and row.get("codec_type") == "video"),
            None,
        )
        if not isinstance(video, dict):
            video = next(
                (row for row in streams or () if isinstance(row, dict) and row.get("codec_name")),
                None,
            )
        if (
            not isinstance(video, dict)
            or video.get("codec_name") != "h264"
            or video.get("width") != 160
            or video.get("height") != 90
        ):
            report["reason"] = "temporary h264_nvenc output did not probe as H.264 160x90"
            return report
        duration = 0.0
        if isinstance(parsed, dict):
            try:
                duration = float((parsed.get("format") or {}).get("duration", 0.0))
            except (TypeError, ValueError):
                duration = 0.0
        report.update({
            "ok": True,
            "reason": None,
            "codec": "h264",
            "width": 160,
            "height": 90,
            "duration_seconds": round(duration, 3),
            "bytes": info.st_size,
            "sha256": hashlib.sha256(output.read_bytes()).hexdigest(),
        })
        return report
    except SustainedQualificationError as exc:
        report["reason"] = str(exc)
        return report
    finally:
        try:
            if output.exists() or output.is_symlink():
                output.unlink()
        except OSError:
            pass
        try:
            probe_dir.rmdir()
        except OSError:
            pass
        report["output_removed"] = not output.exists() and not probe_dir.exists()


# ---------------------------------------------------------------------------
# Isolated directories, environments and packaged-service helpers
# ---------------------------------------------------------------------------


def _forbidden_roots() -> tuple[Path, ...]:
    roots = list(FORBIDDEN_LIVE_ROOTS) + [
        Path.home() / ".config" / "ozma",
        REPO_ROOT,
    ]
    checked: list[Path] = []
    for root in roots:
        checked.append(Path(os.path.normpath(str(root))))
        try:
            checked.append(root.resolve(strict=False))
        except OSError:
            pass
    return tuple(dict.fromkeys(checked))


def _is_under(path: Path, root: Path) -> bool:
    try:
        return path == root or path.is_relative_to(root)
    except ValueError:
        return False


def validate_isolated_directory(path: str | Path, label: str = "directory") -> Path:
    text = str(path)
    if not text or text != text.strip() or any(ord(char) < 32 or ord(char) == 127 for char in text):
        raise SustainedQualificationError(f"{label} contains unsafe characters.")
    candidate = Path(os.path.normpath(os.path.expanduser(text)))
    if not candidate.is_absolute():
        raise SustainedQualificationError(f"{label} must be an absolute path.")
    resolved = candidate.resolve(strict=False)
    for forbidden in _forbidden_roots():
        if _is_under(candidate, forbidden) or _is_under(resolved, forbidden):
            raise SustainedQualificationError(f"{label} must not use a live, production, or repository path.")
    try:
        info = candidate.lstat()
    except OSError as exc:
        raise SustainedQualificationError(f"{label} is unavailable.") from exc
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
        raise SustainedQualificationError(f"{label} must be a real, non-symlink directory.")
    if stat.S_IMODE(info.st_mode) & 0o077:
        raise SustainedQualificationError(f"{label} must be private (mode 0700).")
    return candidate


def _require_private_file(path: Path, label: str) -> os.stat_result:
    try:
        info = path.lstat()
    except OSError as exc:
        raise SustainedQualificationError(f"{label} is unavailable.") from exc
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise SustainedQualificationError(f"{label} must be a regular, non-symlink file.")
    if stat.S_IMODE(info.st_mode) & 0o077:
        raise SustainedQualificationError(f"{label} must be private (mode 0600).")
    return info


def _validate_tmp_parent(tmp_parent: str | Path | None) -> Path | None:
    if tmp_parent is None:
        return None
    candidate = Path(os.path.normpath(os.path.expanduser(str(tmp_parent))))
    if not candidate.is_absolute():
        raise SustainedQualificationError("Temporary parent must be an absolute path.")
    resolved = candidate.resolve(strict=False)
    for forbidden in _forbidden_roots():
        if _is_under(candidate, forbidden) or _is_under(resolved, forbidden):
            raise SustainedQualificationError("Temporary parent must not use a live, production, or repository path.")
    try:
        info = candidate.lstat()
    except OSError as exc:
        raise SustainedQualificationError("Temporary parent is unavailable.") from exc
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
        raise SustainedQualificationError("Temporary parent must be a real, non-symlink directory.")
    return candidate


def _isolated_env_for_commands() -> dict[str, str]:
    """Minimal read-only tool environment without ambient OZMA/proxy/display vars."""
    env: dict[str, str] = {}
    for name in ("PATH", "LANG", "LC_ALL", "LC_CTYPE", "TZ", "USER", "LOGNAME"):
        value = os.environ.get(name)
        if value:
            env[name] = value
    exe_dir = str(Path(sys.executable).parent)
    path = env.get("PATH", "/usr/bin:/bin")
    if exe_dir not in path.split(":"):
        path = f"{exe_dir}:{path}"
    env["PATH"] = path
    env["NO_PROXY"] = "127.0.0.1,localhost,::1"
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return env


def _child_env(
    temp_root: Path,
    *,
    home_name: str = "home",
) -> dict[str, str]:
    env = _isolated_env_for_commands()
    home = temp_root / home_name
    tmp = temp_root / "tmp"
    for directory in (home, tmp):
        if not directory.exists():
            directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        os.chmod(directory, 0o700)
    env.update({
        "HOME": str(home),
        "TMPDIR": str(tmp),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_STATE_HOME": str(home / ".local" / "state"),
        "XDG_DATA_HOME": str(home / ".local" / "share"),
    })
    return env


def _free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        port = int(sock.getsockname()[1])
    if port == 7380:
        raise SustainedQualificationError("Ephemeral loopback port collided with the reserved controller port.")
    return port


def _service_detail(payload: Mapping[str, Any]) -> str:
    error = payload.get("error")
    if isinstance(error, str) and error.strip():
        return error[:200]
    checks = payload.get("checks")
    if isinstance(checks, list):
        failed = [
            str(item.get("name")) for item in checks
            if isinstance(item, dict) and not item.get("ok")
        ]
        if failed:
            return "failed checks: " + ", ".join(failed[:8])
    return "operation was not ok"


def _probe_service_python(python: str, empty_home: Path, temp_root: Path) -> bool:
    try:
        completed = subprocess.run(
            [python, "-c", "import httpx, fastapi, uvicorn"],
            env={
                "HOME": str(empty_home),
                "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                "LANG": "C.UTF-8",
                "TMPDIR": str(temp_root / "tmp"),
                "PYTHONDONTWRITEBYTECODE": "1",
            },
            capture_output=True,
            text=True,
            timeout=30,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    return completed.returncode == 0


def resolve_service_python(temp_root: Path) -> str:
    probe_home = temp_root / "probe-home"
    probe_home.mkdir(mode=0o700, exist_ok=True)
    os.chmod(probe_home, 0o700)
    explicit = os.environ.get("OZMA_SUSTAINED_SERVICE_PYTHON")
    candidates: list[str] = []
    if explicit:
        candidates.append(explicit)
    if PROJECT_VENV_PYTHON.exists():
        candidates.append(str(PROJECT_VENV_PYTHON))
    candidates.extend(filter(None, (
        sys.executable, shutil.which("python3"), shutil.which("python"),
    )))
    seen: set[str] = set()
    for candidate in candidates:
        resolved = str(Path(candidate).resolve())
        if resolved in seen:
            continue
        seen.add(resolved)
        if _probe_service_python(candidate, probe_home, temp_root):
            return candidate
    venv_dir = temp_root / "service-venv"
    try:
        subprocess.run(
            [sys.executable, "-m", "venv", "--system-site-packages", str(venv_dir)],
            check=True,
            capture_output=True,
            text=True,
            timeout=60,
            env=_child_env(temp_root),
        )
    except (OSError, subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
        raise SustainedQualificationError(
            "No Python interpreter with httpx/fastapi/uvicorn is available for the packaged service."
        ) from exc
    venv_python = str(venv_dir / "bin" / "python")
    if not _probe_service_python(venv_python, probe_home, temp_root):
        raise SustainedQualificationError(
            "The disposable service virtual environment lacks httpx/fastapi/uvicorn."
        )
    return venv_python


def _run_service(
    args: Sequence[str],
    *,
    temp_root: Path,
    root: Path,
    env_file: Path | None = None,
    timeout: float = 90.0,
    require_ok: bool = True,
    python: str = sys.executable,
) -> tuple[int, dict[str, Any]]:
    command = [python, str(SERVICE_SCRIPT), *list(args), "--root", str(root)]
    if env_file is not None:
        command.extend(["--env-file", str(env_file)])
    try:
        completed = subprocess.run(
            command,
            cwd=REPO_ROOT,
            env=_child_env(temp_root),
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as exc:
        raise SustainedQualificationError(f"service {args[0]} timed out.") from exc
    raw = (completed.stdout or completed.stderr or "").strip()
    try:
        payload = json.loads(raw) if raw else {}
    except json.JSONDecodeError as exc:
        raise SustainedQualificationError(f"service {args[0]} returned non-JSON output.") from exc
    if not isinstance(payload, dict):
        raise SustainedQualificationError(f"service {args[0]} returned an unexpected JSON shape.")
    if require_ok and (completed.returncode != 0 or not payload.get("ok")):
        raise SustainedQualificationError(f"service {args[0]} failed: {_service_detail(payload)}")
    return completed.returncode, payload


def _read_private_env(path: Path) -> dict[str, str]:
    _require_private_file(path, "Service environment file")
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise SustainedQualificationError("Service environment file could not be read.") from exc
    values: dict[str, str] = {}
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("export "):
            line = line[7:].strip()
        _require("=" in line, "Service environment line is malformed.")
        key, value = line.split("=", 1)
        _require(bool(re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", key)), "Service environment key is invalid.")
        _require(key not in values, "Service environment repeats a key.")
        values[key] = value
    return values


def _path_is_within(value: str, base: Path) -> bool:
    if not value:
        return False
    path = Path(value)
    if not path.is_absolute():
        return False
    try:
        resolved = path.resolve(strict=False)
        base_resolved = base.resolve(strict=False)
    except OSError:
        return False
    return resolved == base_resolved or resolved.is_relative_to(base_resolved)


def validate_service_environment(
    env: Mapping[str, str],
    *,
    temp_root: Path,
    service_root: Path,
    expected_port: int,
    expected_hls_encoder: str,
    expected_gpu_index: int | None = None,
) -> dict[str, Any]:
    """Validate isolation, shared-playback and no-provider service config."""
    host = env.get("OZMA_API_HOST", "").strip()
    _require(host in LOOPBACK_HOSTS, "Service did not bind a loopback host.")
    try:
        port = int(env.get("OZMA_API_PORT", ""))
    except ValueError as exc:
        raise SustainedQualificationError("Service port configuration is invalid.") from exc
    _require(port == expected_port and port != 7380, "Service port did not match the isolated listener.")
    _require(env.get("OZMA_AUTH") == "1", "Service authentication was not enabled.")
    _require(env.get("OZMA_VIRTUAL_ONLY") == "1", "Service did not declare virtual-only runtime.")
    _require(env.get("OZMA_AUDIO") == "0", "Service audio was not disabled.")
    for key in (
        "OZMA_MEDIA_INDEX_PATH", "OZMA_USERS_PATH", "OZMA_JWT_KEY_FILE",
        "OZMA_CONTROLLER_MASTER_KEY_FILE", "OZMA_MEDIA_HLS_ROOT",
        "OZMA_MEDIA_SERVICE_ROOT",
    ):
        _require(
            bool(env.get(key, "").strip()),
            f"Service path {key} was missing.",
        )
        _require(
            _path_is_within(env.get(key, ""), service_root),
            f"Service path {key} escaped the disposable service root.",
        )
    try:
        roots = json.loads(env.get("OZMA_MEDIA_SOURCE_ROOTS", "[]"))
    except json.JSONDecodeError as exc:
        raise SustainedQualificationError("Service media source roots are malformed.") from exc
    _require(
        isinstance(roots, list) and len(roots) == 1
        and isinstance(roots[0], str) and _path_is_within(roots[0], service_root),
        "Service media source roots were not isolated to the disposable root.",
    )
    playback_db = env.get("OZMA_MEDIA_PLAYBACK_DB", "").strip()
    _require(bool(playback_db), "Shared playback SQLite store was not enabled.")
    _require(
        _path_is_within(playback_db, service_root / "state"),
        "Shared playback database was not inside the disposable service state directory.",
    )
    _require(
        env.get("OZMA_MEDIA_HLS_VIDEO_ENCODER") == expected_hls_encoder,
        "Service HLS encoder did not match the explicit configuration.",
    )
    if expected_hls_encoder == "h264_nvenc":
        _require(
            env.get("OZMA_MEDIA_HLS_GPU_INDEX") == str(expected_gpu_index),
            "Service HLS GPU index did not match the explicit configuration.",
        )
    forbidden_present = [
        key for key, value in env.items()
        if value.strip() and (
            key in {
                "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_API_KEY", "OZMA_JELLYFIN_USER_ID",
                "OZMA_JELLYFIN_PAGE_SIZE", "OZMA_SEERR_API_KEY",
                "OZMA_MEDIA_KODI_DEVICE_ID", "OZMA_MEDIA_KODI_TARGET",
                "OZMA_MEDIA_RECEIVER_CONTENT_ORIGIN",
            }
            or key.startswith("OZMA_JELLYFIN_")
            or key.startswith("OZMA_MEDIA_KODI_")
        )
    ]
    _require(not forbidden_present, "Provider or receiver settings were present in the isolated service.")
    _require(env.get("OZMA_JELLYFIN_COMPAT", "").strip() not in {"1", "true", "TRUE", "yes"}, "Jellyfin compatibility facade was unexpectedly enabled.")
    return {
        "shared_playback_enabled": True,
        "playback_database_inside_state": True,
        "bind_loopback": True,
        "auth_enabled": True,
        "virtual_only": True,
        "audio_disabled": True,
        "hls_encoder": expected_hls_encoder,
        "hls_gpu_index": expected_gpu_index if expected_hls_encoder == "h264_nvenc" else None,
        "jellyfin_configured": False,
        "receiver_or_provider_settings_present": False,
        "paths_confined_to_disposable_root": True,
    }


def _managed_service_pids(env_file: Path, service_script: Path = SERVICE_SCRIPT) -> list[int]:
    target = str(env_file)
    script = str(service_script)
    pids: list[int] = []
    try:
        entries = list(Path("/proc").iterdir())
    except OSError:
        return pids
    for entry in entries:
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        try:
            raw = (entry / "cmdline").read_bytes()
        except OSError:
            continue
        args = [part.decode("utf-8", "replace") for part in raw.split(b"\0") if part]
        if script in args and "run" in args and target in args and _pid_alive(pid):
            pids.append(pid)
    return sorted(pids)


def _pid_alive(pid: int) -> bool:
    if pid <= 1:
        return False
    try:
        stat_text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
    except OSError:
        return False
    end = stat_text.rfind(")")
    if end < 0 or end + 2 >= len(stat_text):
        return False
    if stat_text[end + 2:end + 3] == "Z":
        return False
    try:
        os.kill(pid, 0)
    except OSError:
        return False
    return True


def _wait_pid_dead(pid: int, timeout: float = 4.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not _pid_alive(pid):
            return True
        time.sleep(0.05)
    return not _pid_alive(pid)


def _pids_referencing(literal: Path) -> list[int]:
    needle = str(literal).encode()
    pids: list[int] = []
    try:
        entries = list(Path("/proc").iterdir())
    except OSError:
        return pids
    for entry in entries:
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        if pid == os.getpid():
            continue
        try:
            raw = (entry / "cmdline").read_bytes()
        except OSError:
            continue
        if needle in raw and _pid_alive(pid):
            pids.append(pid)
    return sorted(pids)


def _terminate_pids(pids: Iterable[int], *, grace: float = 2.0) -> None:
    targets = sorted({int(pid) for pid in pids if int(pid) > 1 and _pid_alive(int(pid))})
    for pid in targets:
        try:
            os.kill(pid, 15)
        except OSError:
            pass
    deadline = time.monotonic() + grace
    while time.monotonic() < deadline and any(_pid_alive(pid) for pid in targets):
        time.sleep(0.05)
    for pid in targets:
        if _pid_alive(pid):
            try:
                os.kill(pid, 9)
            except OSError:
                pass
    deadline = time.monotonic() + 1.0
    while time.monotonic() < deadline and any(_pid_alive(pid) for pid in targets):
        time.sleep(0.05)


def _stop_managed_service(
    temp_root: Path,
    service_root: Path,
    env_file: Path | None,
    *,
    python: str = sys.executable,
) -> dict[str, Any]:
    result: dict[str, Any] = {"stop_ok": True, "forced": False, "remaining_pids": []}
    if not service_root.exists():
        return result
    env_path = env_file if env_file is not None and env_file.exists() else service_root / "media.env"
    if env_path.exists():
        try:
            _run_service(
                ["stop", "--timeout", "5"],
                temp_root=temp_root,
                root=service_root,
                env_file=env_path,
                timeout=20,
                require_ok=False,
                python=python,
            )
        except SustainedQualificationError:
            result["stop_ok"] = False
    target_env = env_path if env_path.exists() else (env_file or service_root / "media.env")
    remaining = _managed_service_pids(target_env)
    if remaining:
        result["forced"] = True
        _terminate_pids(remaining)
    pid_path = service_root / "run" / "controller.pid"
    if pid_path.exists():
        try:
            data = json.loads(pid_path.read_text(encoding="utf-8"))
            pid = data.get("pid") if isinstance(data, dict) else None
            marker = data.get("marker") if isinstance(data, dict) else None
            if isinstance(pid, int) and pid > 1 and isinstance(marker, str):
                try:
                    environ = Path(f"/proc/{pid}/environ").read_bytes()
                    expected = f"OZMA_MEDIA_SERVICE_PID_MARKER={marker}".encode()
                    if expected in environ.split(b"\0") and _pid_alive(pid):
                        os.kill(pid, 9)
                except OSError:
                    pass
            if not isinstance(pid, int) or not _pid_alive(pid):
                pid_path.unlink()
        except (OSError, ValueError, json.JSONDecodeError):
            pass
    result["remaining_pids"] = sorted(
        set(_managed_service_pids(target_env)) | set(_managed_service_pids(service_root / "media.env"))
    )
    return result


def _write_private_new_file(path: Path, payload: bytes) -> None:
    if path.exists() or path.is_symlink():
        raise SustainedQualificationError("Private destination already exists.")
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(path, flags, 0o600)
    except OSError as exc:
        raise SustainedQualificationError("Private destination could not be created.") from exc
    os.fchmod(fd, 0o600)
    with os.fdopen(fd, "wb") as stream:
        stream.write(payload)
        stream.flush()
        os.fsync(stream.fileno())


# ---------------------------------------------------------------------------
# Synthetic media and API helpers
# ---------------------------------------------------------------------------


def generate_synthetic_clip(
    path: Path,
    *,
    temp_root: Path,
    ffmpeg: str,
    ffprobe: str,
    width: int,
    height: int,
    fps: int,
    duration_seconds: float,
) -> dict[str, Any]:
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(path.parent, 0o700)
    timeout = max(60.0, min(300.0, float(duration_seconds)))
    try:
        completed = subprocess.run(
            [
                ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
                "-f", "lavfi", "-i", f"testsrc2=size={width}x{height}:rate={fps}",
                "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
                "-t", f"{duration_seconds:.3f}",
                "-map", "0:v:0", "-map", "1:a:0",
                "-c:v", "libx264", "-preset", "ultrafast", "-crf", "24",
                "-pix_fmt", "yuv420p",
                "-color_primaries", "bt709", "-color_trc", "bt709",
                "-colorspace", "bt709", "-color_range", "tv",
                "-c:a", "aac", "-b:a", "64k",
                "-movflags", "+faststart", str(path),
            ],
            cwd=REPO_ROOT,
            env=_child_env(temp_root),
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as exc:
        raise SustainedQualificationError("Synthetic clip generation timed out.") from exc
    if completed.returncode != 0 or not path.is_file() or path.is_symlink():
        raise SustainedQualificationError("Synthetic clip generation failed.")
    os.chmod(path, 0o600)
    size = path.stat().st_size
    _require(1024 < size <= MAX_CLIP_BYTES, "Synthetic clip size was outside its bound.")
    try:
        probed = subprocess.run(
            [
                ffprobe, "-v", "error", "-show_entries",
                "stream=codec_type,codec_name,width,height:format=duration",
                "-of", "json", str(path),
            ],
            cwd=REPO_ROOT,
            env=_child_env(temp_root),
            capture_output=True,
            text=True,
            timeout=30,
        )
    except subprocess.TimeoutExpired as exc:
        raise SustainedQualificationError("Synthetic clip probe timed out.") from exc
    if probed.returncode != 0:
        raise SustainedQualificationError("Synthetic clip probe failed.")
    try:
        parsed = json.loads(probed.stdout)
    except json.JSONDecodeError as exc:
        raise SustainedQualificationError("Synthetic clip probe returned invalid JSON.") from exc
    streams = parsed.get("streams") if isinstance(parsed, dict) else None
    videos = [
        stream for stream in streams or ()
        if isinstance(stream, dict) and stream.get("codec_type") == "video"
    ]
    audios = [
        stream for stream in streams or ()
        if isinstance(stream, dict) and stream.get("codec_type") == "audio"
    ]
    duration = float((parsed.get("format") or {}).get("duration", 0.0))
    video = videos[0] if videos else None
    if (
        len(videos) != 1 or len(audios) != 1
        or video.get("codec_name") != "h264"
        or int(video.get("width", 0)) != width
        or int(video.get("height", 0)) != height
        or audios[0].get("codec_name") != "aac"
        or duration < duration_seconds - 1.0
    ):
        raise SustainedQualificationError("Synthetic clip did not have the expected H.264/AAC shape.")
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    return {
        "duration_seconds": round(duration, 3),
        "requested_duration_seconds": round(duration_seconds, 3),
        "width": width,
        "height": height,
        "fps": fps,
        "video_codec": "h264",
        "audio_codec": "aac",
        "bytes": size,
        "sha256": digest,
    }


def _api_request(
    client: httpx.Client,
    method: str,
    path: str,
    *,
    token: str | None = None,
    params: Mapping[str, str] | None = None,
    json_body: Mapping[str, Any] | None = None,
    headers: Mapping[str, str] | None = None,
) -> httpx.Response:
    merged = dict(headers or {})
    if token is not None:
        merged["Authorization"] = f"Bearer {token}"
    return client.request(method, path, params=params, json=json_body, headers=merged)


def _json_body(response: httpx.Response) -> dict[str, Any]:
    try:
        body = response.json()
    except ValueError:
        return {}
    return body if isinstance(body, dict) else {}


def _login(client: httpx.Client, username: str, password: str) -> tuple[str, str]:
    response = _api_request(
        client, "POST", "/api/v1/auth/token",
        json_body={"username": username, "password": password},
    )
    _require(response.status_code == 200, "Named viewer login failed.")
    body = _json_body(response)
    token = body.get("token")
    user = body.get("user")
    user_id = user.get("id") if isinstance(user, dict) else None
    _require(isinstance(token, str) and bool(token), "Named viewer login returned no token.")
    _require(isinstance(user_id, str) and bool(user_id), "Named viewer login returned no user identity.")
    return token, user_id


def _get_playback(client: httpx.Client, token: str, session_id: str) -> dict[str, Any]:
    query = urllib.parse.quote(session_id, safe="")
    response = _api_request(
        client, "GET", f"/api/v1/media/playback?session_id={query}", token=token,
    )
    _require(response.status_code == 200, f"Playback observation failed with HTTP {response.status_code}.")
    body = _json_body(response)
    _require("lease_token" not in body, "Playback observation exposed a lease secret field.")
    _require(body.get("session_id") == session_id, "Playback observation session mismatch.")
    return body


def _get_progress(
    client: httpx.Client,
    token: str,
    offer: Mapping[str, Any],
) -> dict[str, Any] | None:
    query = urllib.parse.urlencode({
        "work_id": offer["work_id"],
        "edition_id": offer["edition_id"],
        "provider_item_id": offer.get("provider_item_id", ""),
    })
    response = _api_request(
        client, "GET", f"/api/v1/media/progress?{query}", token=token,
    )
    _require(response.status_code == 200, f"Progress read failed with HTTP {response.status_code}.")
    progress = _json_body(response).get("progress")
    return progress if isinstance(progress, dict) else None


def wait_for_observed_state(
    client: httpx.Client,
    token: str,
    session_id: str,
    predicate: Callable[[dict[str, Any]], bool],
    *,
    timeout: float = 8.0,
    description: str = "playback observation",
) -> dict[str, Any]:
    deadline = time.monotonic() + timeout
    last: dict[str, Any] | None = None
    while time.monotonic() < deadline:
        try:
            payload = _get_playback(client, token, session_id)
        except SustainedQualificationError:
            payload = None
        if payload is not None:
            last = payload
            if predicate(payload):
                return payload
        time.sleep(0.1)
    safe_last = None
    if last is not None:
        safe_last = {
            key: last.get(key)
            for key in ("session_id", "state", "generation", "sequence", "position_ms", "active", "expired")
        }
    raise SustainedQualificationError(
        f"controller did not observe expected {description}; last={safe_last}"
    )


# ---------------------------------------------------------------------------
# Native CLI process driver
# ---------------------------------------------------------------------------


def build_native_command(
    native_bin: str | Path,
    *,
    origin: str,
    token_file: str | Path,
    state_dir: str | Path,
    mpv: str,
) -> list[str]:
    return [
        str(native_bin),
        "--base-url", origin,
        "--token-file", str(token_file),
        "--state-dir", str(state_dir),
        "--destination", "local",
        "--mpv", mpv,
        "--headless",
        "repl",
    ]


class NativeClient:
    """Minimal line-oriented driver for the real native REPL process."""

    def __init__(
        self,
        command: Sequence[str],
        env: Mapping[str, str],
        *,
        redactor: Callable[[str], str] | None = None,
    ) -> None:
        self.command = list(command)
        self.redactor = redactor or (lambda text: text)
        self.proc = subprocess.Popen(
            self.command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
            env=dict(env),
            start_new_session=True,
        )
        self.queue: queue.Queue[str | None] = queue.Queue()
        self.lines: list[str] = []
        self.cursor = 0
        self.closed = False
        self.overflow = False
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self) -> None:
        assert self.proc.stdout is not None
        try:
            for line in self.proc.stdout:
                self.queue.put(line.rstrip("\r\n"))
        finally:
            self.queue.put(None)

    @property
    def pid(self) -> int:
        return int(self.proc.pid)

    def send(self, line: str) -> None:
        if self.proc.poll() is not None or self.proc.stdin is None:
            raise SustainedQualificationError("native CLI is not running.")
        if "\n" in line or "\r" in line:
            raise SustainedQualificationError("native CLI command contained a newline.")
        self.proc.stdin.write(line + "\n")
        self.proc.stdin.flush()

    def _append(self, timeout: float) -> None:
        if self.overflow:
            raise SustainedQualificationError("native CLI output exceeded its line bound.")
        try:
            item = self.queue.get(timeout=max(0.01, timeout))
        except queue.Empty as exc:
            raise SustainedQualificationError(
                f"native CLI timed out; output:\n{self.redactor(self.all_text())[-2000:]}"
            ) from exc
        if item is None:
            raise SustainedQualificationError(
                f"native CLI output closed unexpectedly; output:\n{self.redactor(self.all_text())[-2000:]}"
            )
        self.lines.append(item)
        if len(self.lines) > MAX_NATIVE_OUTPUT_LINES:
            self.overflow = True
            raise SustainedQualificationError("native CLI output exceeded its line bound.")

    def wait_for(
        self,
        predicate: Callable[[str], bool],
        *,
        timeout: float = 30.0,
        description: str = "expected output",
    ) -> str:
        deadline = time.monotonic() + timeout
        while True:
            while self.cursor < len(self.lines):
                line = self.lines[self.cursor]
                self.cursor += 1
                if predicate(line):
                    return line
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise SustainedQualificationError(
                    f"native CLI did not produce {description}; output:\n"
                    f"{self.redactor(self.all_text())[-2000:]}"
                )
            self._append(remaining)

    def wait_contains(self, needle: str, *, timeout: float = 30.0) -> str:
        return self.wait_for(
            lambda line: needle in line,
            timeout=timeout,
            description=repr(needle),
        )

    def wait_regex(self, pattern: str, *, timeout: float = 30.0) -> str:
        regex = re.compile(pattern)
        return self.wait_for(
            lambda line: regex.search(line) is not None,
            timeout=timeout,
            description=f"line matching {pattern!r}",
        )

    def all_text(self) -> str:
        return "\n".join(self.lines)

    def close(self, timeout: float = 8.0) -> int | None:
        if not self.closed:
            self.closed = True
            try:
                if self.proc.poll() is None and self.proc.stdin is not None:
                    self.proc.stdin.write("quit\n")
                    self.proc.stdin.flush()
            except (OSError, ValueError):
                pass
            try:
                if self.proc.stdin is not None:
                    self.proc.stdin.close()
            except OSError:
                pass
            try:
                self.proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(self.proc.pid, 15)
                except OSError:
                    try:
                        self.proc.terminate()
                    except OSError:
                        pass
                try:
                    self.proc.wait(timeout=4.0)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(self.proc.pid, 9)
                    except OSError:
                        try:
                            self.proc.kill()
                        except OSError:
                            pass
                    try:
                        self.proc.wait(timeout=4.0)
                    except subprocess.TimeoutExpired:
                        pass
        self.reader.join(timeout=2.0)
        while True:
            try:
                item = self.queue.get_nowait()
            except queue.Empty:
                break
            if item is not None and len(self.lines) < MAX_NATIVE_OUTPUT_LINES:
                self.lines.append(item)
        return self.proc.returncode


def _proc_cmdline(pid: int) -> list[str]:
    try:
        raw = Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return []
    return [part.decode("utf-8", "replace") for part in raw.split(b"\0") if part]


def _inspect_mpv(pid: int, secrets: Sequence[str | None]) -> dict[str, Any]:
    _require(pid > 1 and _pid_alive(pid), "mpv process was not alive during playback.")
    args = _proc_cmdline(pid)
    _require(bool(args), "mpv command line could not be inspected.")
    _require("--ao=null" in args and "--vo=null" in args, "mpv was not using null audio/video outputs.")
    _require("--force-window=no" in args, "mpv was not configured without a window.")
    joined = " ".join(args)
    _require(
        all(secret not in joined for secret in secrets if isinstance(secret, str) and secret),
        "mpv command line contained a credential value.",
    )
    return {
        "mpv_headless_confirmed": True,
        "mpv_audio_output": "null",
        "mpv_video_output": "null",
        "mpv_force_window": False,
        "mpv_arg_secret_check": True,
    }


def _wait_play_line(
    client: NativeClient,
    predicate: Callable[[str], bool],
    *,
    timeout: float,
    description: str,
) -> str:
    def combined(line: str) -> bool:
        if predicate(line):
            return True
        if line.startswith("error:"):
            safe_line = client.redactor(line)
            raise SustainedQualificationError(
                f"native CLI error during {description}: {safe_line}; "
                f"output:\n{client.redactor(client.all_text())[-2000:]}"
            )
        return False
    return client.wait_for(combined, timeout=timeout, description=description)


def _form_command_for_play(
    client: NativeClient,
    *,
    work_id: str,
    edition_id: str,
    hls: bool,
    resume: bool,
    timeout: float = 30.0,
    hls_timeout: float = 120.0,
) -> dict[str, Any]:
    play_sent_at = time.monotonic()
    command = f"play {work_id} --edition {edition_id}"
    if hls:
        command += " --hls"
    if not resume:
        command += " --no-resume"
    client.send(command)
    selected_line = _wait_play_line(
        client,
        lambda line: "selected offer_id=" in line,
        timeout=30.0,
        description="selection output",
    )
    selected_fields = parse_equals_fields(selected_line)
    resume_fields: dict[str, str] | None = None
    if resume:
        resume_line = _wait_play_line(
            client,
            lambda line: "resume: position_ms=" in line,
            timeout=30.0,
            description="resume progress output",
        )
        resume_fields = parse_equals_fields(resume_line)
    playing_line = _wait_play_line(
        client,
        lambda line: "playing offer_id=" in line,
        timeout=hls_timeout if hls else timeout,
        description="playing lease output",
    )
    playing_fields = parse_equals_fields(playing_line)
    hls_id: str | None = None
    if hls:
        hls_line = _wait_play_line(
            client,
            lambda line: "hls_session_id:" in line,
            timeout=15.0,
            description="HLS session id",
        )
        hls_id = hls_line.split(":", 1)[1].strip()
        _require(
            len(hls_id) == 32 and all(char in "0123456789abcdef" for char in hls_id),
            "HLS session id had an unexpected shape.",
        )
    state_line = _wait_play_line(
        client,
        lambda line: re.match(r"^state: playing$", line) is not None,
        timeout=30.0,
        description="playing state",
    )
    pos_line = _wait_play_line(
        client,
        lambda line: re.match(r"^position_ms:", line) is not None,
        timeout=15.0,
        description="position status",
    )
    media_line = _wait_play_line(
        client,
        lambda line: "media: offer_id=" in line,
        timeout=15.0,
        description="media status",
    )
    transport_line = _wait_play_line(
        client,
        lambda line: "transport:" in line,
        timeout=15.0,
        description="transport status",
    )
    lease_line = _wait_play_line(
        client,
        lambda line: "lease:" in line,
        timeout=15.0,
        description="lease status",
    )
    intent_line = _wait_play_line(
        client,
        lambda line: "intent:" in line,
        timeout=15.0,
        description="intent status",
    )
    if hls:
        hls_line_again = _wait_play_line(
            client,
            lambda line: "hls_session_id:" in line,
            timeout=15.0,
            description="final HLS session id",
        )
        _require(hls_line_again.split(":", 1)[1].strip() == hls_id, "HLS session id changed in initial status.")
    del state_line, media_line, lease_line, intent_line
    pos_fields = parse_colon_fields(pos_line)
    transport_fields = parse_equals_fields(transport_line)
    _require(selected_fields.get("work_id") == work_id, "Native selection work identity mismatch.")
    _require(selected_fields.get("edition_id") == edition_id, "Native selection edition identity mismatch.")
    _require(
        playing_fields.get("encoder_id") == (hls_id if hls else "direct"),
        "Native lease encoder binding was unexpected.",
    )
    _require(playing_fields.get("destination_id") == "local", "Native lease destination was not local.")
    _require(transport_fields.get("encoder_id") == (hls_id if hls else "direct"), "Native transport encoder mismatch.")
    _require(transport_fields.get("destination_id") == "local", "Native transport destination mismatch.")
    try:
        mpv_pid = int(transport_fields.get("mpv_pid", "0"))
        lease_generation = int(playing_fields.get("lease_generation", "0"))
        position_ms = int(pos_fields.get("position_ms", "0"))
        duration_ms = int(pos_fields.get("duration_ms", "0"))
    except ValueError as exc:
        raise SustainedQualificationError("Native playback status fields were not integers.") from exc
    _require(mpv_pid > 1, "Native transport did not report an mpv pid.")
    _require(lease_generation >= 1, "Native lease generation was missing.")
    return {
        "play_sent_at": play_sent_at,
        "selected_line": selected_line,
        "selected_offer_id": selected_fields.get("offer_id", ""),
        "resume_fields": resume_fields,
        "playing_line": playing_line,
        "offer_id": playing_fields.get("offer_id", ""),
        "encoder_id": playing_fields.get("encoder_id", ""),
        "destination_id": playing_fields.get("destination_id", ""),
        "lease_session_id": playing_fields.get("lease_session", ""),
        "lease_generation": lease_generation,
        "mpv_pid": mpv_pid,
        "position_ms": position_ms,
        "duration_ms": duration_ms,
        "hls_session_id": hls_id,
    }


def _observe_until_sustained(
    client: NativeClient,
    api: httpx.Client,
    token: str,
    *,
    session_id: str,
    offer: Mapping[str, Any],
    required_seconds: float,
    play_sent_at: float,
    playing_started_at: float,
    initial_observation: Mapping[str, Any],
    initial_position_ms: int,
    clip_duration_ms: int,
    wall_budget_deadline: float,
    progress_offsets: Sequence[float] = (60.0, 120.0),
) -> dict[str, Any]:
    initial_sequence = int(initial_observation.get("sequence", 0))
    last_sequence = initial_sequence
    previous_position = initial_position_ms
    samples: list[dict[str, Any]] = [{
        "elapsed_seconds": 0.0,
        "lease_elapsed_seconds": round(max(0.0, time.monotonic() - play_sent_at), 3),
        "client_position_ms": initial_position_ms,
        "server_sequence": initial_sequence,
        "server_state": initial_observation.get("state"),
        "server_active": initial_observation.get("active"),
    }]
    changes: list[dict[str, Any]] = []
    progress_checks: list[dict[str, Any]] = []
    next_progress_index = 0
    while True:
        now = time.monotonic()
        if now > wall_budget_deadline:
            raise SustainedQualificationError("sustained playback exceeded the overall wall-clock budget.")
        remaining_play = required_seconds - (now - playing_started_at)
        remaining_lease = required_seconds - (now - play_sent_at)
        remaining = max(remaining_play, remaining_lease)
        if remaining <= 0:
            break
        chunk_seconds = min(5.0, remaining)
        client.send(f"wait {int(round(chunk_seconds * 1000))}")
        line = client.wait_regex(
            r"^state: .* position_ms:",
            timeout=chunk_seconds + 8.0,
        )
        fields = parse_colon_fields(line)
        _require(fields.get("state") == "playing", "Native playback left the playing state during sustain.")
        _require(fields.get("lease") == "active", "Native playback lease was not active during sustain.")
        try:
            client_position = int(fields.get("position_ms", "0"))
            duration_ms = int(fields.get("duration_ms", "0"))
        except ValueError as exc:
            raise SustainedQualificationError("Native wait status was malformed.") from exc
        _require(
            abs(duration_ms - clip_duration_ms) <= 2500,
            "Native mpv reported a duration that did not match the synthetic clip.",
        )
        _require(
            client_position >= previous_position - 150,
            "Native mpv position moved backwards without a seek during sustain.",
        )
        _require(client_position <= clip_duration_ms, "Native mpv position exceeded clip duration.")
        previous_position = client_position
        observation = _get_playback(api, token, session_id)
        now = time.monotonic()
        play_elapsed = now - playing_started_at
        lease_elapsed = now - play_sent_at
        sequence = observation.get("sequence")
        if type(sequence) is not int or sequence < last_sequence:
            raise SustainedQualificationError("Server lease sequence was invalid during sustain.")
        if sequence > last_sequence:
            changes.append({
                "elapsed_seconds": round(play_elapsed, 3),
                "lease_elapsed_seconds": round(lease_elapsed, 3),
                "sequence": sequence,
            })
            last_sequence = sequence
        samples.append({
            "elapsed_seconds": round(play_elapsed, 3),
            "lease_elapsed_seconds": round(lease_elapsed, 3),
            "client_position_ms": client_position,
            "server_sequence": sequence,
            "server_state": observation.get("state"),
            "server_active": observation.get("active"),
        })
        while next_progress_index < len(progress_offsets) and play_elapsed >= progress_offsets[next_progress_index]:
            offset = float(progress_offsets[next_progress_index])
            next_progress_index += 1
            progress = _get_progress(api, token, offer)
            _require(isinstance(progress, dict), "Progress was missing during sustained playback.")
            position = int(progress.get("position_ms", 0))
            duration = int(progress.get("duration_ms", 0))
            _require(
                abs(duration - clip_duration_ms) <= 2500,
                "Saved progress duration did not match the clip during sustain.",
            )
            _require(
                abs(position - client_position) <= 12000,
                "Saved progress drifted from observed playback during sustain.",
            )
            progress_checks.append({
                "requested_offset_seconds": offset,
                "observed_offset_seconds": round(play_elapsed, 3),
                "client_position_ms": client_position,
                "progress_position_ms": position,
                "progress_duration_ms": duration,
                "within_tolerance": True,
            })
        if len(samples) % 4 == 0:
            _log(
                f"  playing {play_elapsed:5.1f}s/{required_seconds:.0f}s, "
                f"sequence={sequence}, active={observation.get('active')}"
            )
    final_observation = _get_playback(api, token, session_id)
    final_now = time.monotonic()
    final_play_elapsed = final_now - playing_started_at
    final_lease_elapsed = final_now - play_sent_at
    final_sequence = final_observation.get("sequence")
    if type(final_sequence) is int and final_sequence > last_sequence:
        changes.append({
            "elapsed_seconds": round(final_play_elapsed, 3),
            "lease_elapsed_seconds": round(final_lease_elapsed, 3),
            "sequence": final_sequence,
        })
    samples.append({
        "elapsed_seconds": round(final_play_elapsed, 3),
        "lease_elapsed_seconds": round(final_lease_elapsed, 3),
        "client_position_ms": previous_position,
        "server_sequence": final_sequence,
        "server_state": final_observation.get("state"),
        "server_active": final_observation.get("active"),
    })
    return {
        "samples": samples,
        "changes": changes,
        "progress_checks": progress_checks,
        "initial_sequence": initial_sequence,
        "final_observation": final_observation,
        "final_client_position_ms": previous_position,
        "final_play_elapsed_seconds": round(final_play_elapsed, 3),
        "final_lease_elapsed_seconds": round(final_lease_elapsed, 3),
    }


def _exercise_pause_seek_resume(
    client: NativeClient,
    api: httpx.Client,
    token: str,
    *,
    session_id: str,
    seek_seconds: float,
    label: str,
) -> dict[str, Any]:
    client.send("pause")
    paused_line = client.wait_regex(r"^state: paused position_ms:", timeout=10.0)
    paused_fields = parse_colon_fields(paused_line)
    paused_position = int(paused_fields.get("position_ms", "0"))
    client.send("wait 600")
    hold_line = client.wait_regex(r"^state: paused position_ms:", timeout=8.0)
    hold_fields = parse_colon_fields(hold_line)
    hold_position = int(hold_fields.get("position_ms", "0"))
    _require(abs(hold_position - paused_position) <= 350, f"{label} paused position moved.")
    wait_for_observed_state(
        api, token, session_id,
        lambda body: body.get("state") == "paused"
        and body.get("active") is True
        and abs(int(body.get("position_ms", 0)) - paused_position) <= 2500,
        timeout=8.0, description=f"{label} paused observation",
    )
    target_ms = int(round(seek_seconds * 1000))
    client.send(f"seek {seek_seconds:.3f}")
    seek_line = client.wait_regex(r"^seeked position_ms:", timeout=10.0)
    _require("state: paused" in seek_line, f"{label} seek did not remain paused.")
    seek_fields = parse_colon_fields(seek_line)
    seek_position = int(seek_fields.get("position_ms", "0"))
    _require(
        abs(seek_position - target_ms) <= 1500,
        f"{label} seek landed at {seek_position}ms instead of {target_ms}ms.",
    )
    wait_for_observed_state(
        api, token, session_id,
        lambda body: body.get("state") == "paused"
        and body.get("active") is True
        and abs(int(body.get("position_ms", 0)) - seek_position) <= 2000,
        timeout=8.0, description=f"{label} seeked observation",
    )
    client.send("resume")
    resume_line = client.wait_regex(r"^state: playing position_ms:", timeout=10.0)
    resume_fields = parse_colon_fields(resume_line)
    resumed_position = int(resume_fields.get("position_ms", "0"))
    client.send("wait 1500")
    advanced_line = client.wait_regex(r"^state: playing position_ms:", timeout=10.0)
    advanced_fields = parse_colon_fields(advanced_line)
    advanced_position = int(advanced_fields.get("position_ms", "0"))
    _require(
        advanced_position >= resumed_position + 500,
        f"{label} did not advance after resume.",
    )
    wait_for_observed_state(
        api, token, session_id,
        lambda body: body.get("state") == "playing"
        and body.get("active") is True
        and int(body.get("position_ms", 0)) >= max(0, resumed_position - 1000),
        timeout=8.0, description=f"{label} resumed observation",
    )
    return {
        "paused_position_ms": paused_position,
        "paused_hold_position_ms": hold_position,
        "paused_stable": True,
        "seek_target_ms": target_ms,
        "seek_position_ms": seek_position,
        "seek_within_tolerance": True,
        "resumed_position_ms": resumed_position,
        "advanced_position_ms": advanced_position,
        "resumed_advanced": True,
    }


def _inspect_native_state(
    state_dir: Path,
    *,
    tokens: Sequence[str],
    expected_position_ms: int | None = None,
) -> dict[str, Any]:
    info = state_dir.lstat()
    _require(stat.S_ISDIR(info.st_mode) and not stat.S_ISLNK(info.st_mode), "Native state path was not a real directory.")
    _require(stat.S_IMODE(info.st_mode) & 0o077 == 0, "Native state directory was not private.")
    files = [path for path in state_dir.rglob("*") if path.is_file()]
    for path in files:
        file_info = path.lstat()
        _require(stat.S_ISREG(file_info.st_mode) and stat.S_IMODE(file_info.st_mode) & 0o077 == 0, "Native state file was not private.")
        content = path.read_bytes()
        for token in tokens:
            if token:
                _require(token.encode() not in content, "Native state file contained a credential.")
        _require(b"lease_token" not in content, "Native state contained a lease secret field.")
    progress_path = state_dir / "progress.json"
    _require(progress_path.is_file(), "Native local progress file was not written.")
    try:
        parsed = json.loads(progress_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise SustainedQualificationError("Native local progress file was malformed.") from exc
    _require(isinstance(parsed, dict), "Native local progress shape was unexpected.")
    positions: list[int] = []
    for value in parsed.values():
        if isinstance(value, dict) and isinstance(value.get("position_ms"), int):
            positions.append(int(value["position_ms"]))
    _require(bool(positions), "Native local progress contained no position.")
    matches = bool(
        expected_position_ms is not None
        and any(abs(position - expected_position_ms) <= 2500 for position in positions)
    )
    return {
        "state_dir_private": True,
        "state_files_private": True,
        "local_progress_present": True,
        "local_progress_positions_ms": sorted(positions),
        "local_progress_matches_stop": matches,
        "credential_not_in_state": True,
        "state_file_count": len(files),
    }


def _stop_and_verify_session(
    client: NativeClient,
    api: httpx.Client,
    token: str,
    *,
    session_id: str,
    offer: Mapping[str, Any],
    label: str,
    mpv_pid: int,
    clip_duration_ms: int,
) -> dict[str, Any]:
    client.send("stop")
    stop_line = client.wait_regex(r"^stopped position_ms:", timeout=20.0)
    stop_fields = parse_colon_fields(stop_line)
    _require(stop_fields.get("state") == "closed", f"{label} stop did not report closed state.")
    _require(stop_fields.get("lease") == "closed", f"{label} stop did not confirm lease closure.")
    stopped_position = int(stop_fields.get("position_ms", "0"))
    closed_observation = wait_for_observed_state(
        api, token, session_id,
        lambda body: body.get("state") == "closed" and body.get("active") is False,
        timeout=8.0, description=f"{label} closed lease",
    )
    _require(
        abs(int(closed_observation.get("position_ms", 0)) - stopped_position) <= 2500,
        f"{label} closed observation position did not match stop.",
    )
    progress = _get_progress(api, token, offer)
    _require(isinstance(progress, dict), f"{label} progress was not saved.")
    progress_position = int(progress.get("position_ms", 0))
    progress_duration = int(progress.get("duration_ms", 0))
    _require(
        abs(progress_position - stopped_position) <= 2500,
        f"{label} saved progress did not match stopped position.",
    )
    _require(
        abs(progress_duration - clip_duration_ms) <= 2500,
        f"{label} saved progress duration did not match the clip.",
    )
    _require(_wait_pid_dead(mpv_pid, timeout=5.0), f"{label} mpv process remained after stop.")
    return {
        "stopped_position_ms": stopped_position,
        "stop_state": "closed",
        "lease_closed": True,
        "saved_progress_position_ms": progress_position,
        "saved_progress_duration_ms": progress_duration,
        "saved_progress_watched": progress.get("watched"),
        "saved_progress_updated_at": progress.get("updated_at"),
        "progress_matches_stop": True,
        "mpv_exited_after_stop": True,
        "closed_observation_sequence": closed_observation.get("sequence"),
    }


def _inspect_hls_package(hls_root: Path, hls_id: str) -> dict[str, Any]:
    package = hls_root / hls_id
    info = package.lstat()
    _require(stat.S_ISDIR(info.st_mode) and not stat.S_ISLNK(info.st_mode), "HLS package was not a real directory.")
    _require(stat.S_IMODE(info.st_mode) & 0o077 == 0, "HLS package root was not private.")
    files = 0
    total_bytes = 0
    for path in package.rglob("*"):
        entry = path.lstat()
        if stat.S_ISDIR(entry.st_mode):
            _require(stat.S_IMODE(entry.st_mode) & 0o077 == 0, "HLS package directory was not private.")
        elif stat.S_ISREG(entry.st_mode):
            _require(stat.S_IMODE(entry.st_mode) & 0o077 == 0, "HLS package file was not private.")
            files += 1
            total_bytes += entry.st_size
            if files > MAX_HLS_PACKAGE_FILES or total_bytes > MAX_HLS_PACKAGE_BYTES:
                raise SustainedQualificationError("HLS package exceeded its file/size bounds.")
        else:
            raise SustainedQualificationError("HLS package contained an unexpected filesystem entry.")
    master = package / "master.m3u8"
    _require(master.is_file(), "HLS master playlist was missing.")
    master_text = master.read_text(encoding="utf-8")
    _require(master_text.startswith("#EXTM3U"), "HLS master playlist was malformed.")
    variants = master_text.count("#EXT-X-STREAM-INF:")
    _require(variants >= 1, "HLS master playlist had no variants.")
    return {
        "package_created": True,
        "package_private": True,
        "package_files": files,
        "package_bytes": total_bytes,
        "master_variant_count": variants,
        "package_within_bounds": True,
    }


# ---------------------------------------------------------------------------
# Main qualification run
# ---------------------------------------------------------------------------


def run_qualification(options: RunOptions) -> dict[str, Any]:
    resolved = validate_options(options)
    run_started_at = time.monotonic()
    assert resolved.clip_seconds is not None and resolved.max_wall_seconds is not None
    wall_budget_deadline = run_started_at + float(resolved.max_wall_seconds)
    parent = _validate_tmp_parent(resolved.tmp_parent)
    temp_root = Path(tempfile.mkdtemp(
        prefix="ozma-media-sustained-",
        dir=str(parent) if parent is not None else None,
    ))
    os.chmod(temp_root, 0o700)
    service_root = temp_root / "service"
    state: dict[str, Any] = {
        "temp_root": temp_root,
        "service_root": service_root,
        "env_file": None,
        "service_running": False,
        "service_python": sys.executable,
        "clients": [],
        "mpv_pids": set(),
        "known_secrets": [],
        "session_records": [],
    }
    report: dict[str, Any] | None = None
    cleanup: dict[str, Any] = {}
    temp_root_removed = False
    try:
        validate_isolated_directory(temp_root, "Temporary qualification root")
        ffmpeg = shutil.which("ffmpeg")
        ffprobe = shutil.which("ffprobe")
        mpv = resolved.mpv or shutil.which("mpv")
        native_bin = Path(resolved.native_bin) if resolved.native_bin else DEFAULT_NATIVE_BINARY
        _require(bool(ffmpeg and ffprobe), "ffmpeg and ffprobe are required for synthetic media.")
        _require(bool(mpv), "mpv is required for headless native playback.")
        _require(
            native_bin.is_file() and os.access(native_bin, os.X_OK),
            "release native CLI binary is missing or not executable.",
        )
        _require(SERVICE_SCRIPT.is_file(), "packaged media service script is missing.")

        _log("collecting read-only media capability inventory")
        inventory = collect_inventory(ffmpeg=ffmpeg, ffprobe=ffprobe, mpv=str(mpv))
        _require(
            inventory.get("ffmpeg", {}).get("encoders", {}).get("libx264") is True,
            "FFmpeg libx264 encoder is unavailable.",
        )
        if resolved.probe_gpu_encode:
            _log("running optional explicit temporary synthetic GPU encode probe")
            inventory["gpu_probe"] = probe_gpu_encode(
                temp_root,
                ffmpeg=ffmpeg,
                ffprobe=ffprobe,
                gpu_index=resolved.gpu_index,
                inventory=inventory,
            )
        native_sha256 = hashlib.sha256(native_bin.read_bytes()).hexdigest()

        service_python = resolve_service_python(temp_root)
        state["service_python"] = service_python
        port = _free_loopback_port()
        origin = f"http://127.0.0.1:{port}"
        assert_loopback_origin(origin)
        _log(f"setting up disposable packaged service on loopback port {port} with shared playback")
        setup_args = [
            "setup", "--port", str(port),
            "--shared-playback", "--hls-encoder", resolved.hls_encoder,
        ]
        if resolved.hls_encoder == "h264_nvenc":
            setup_args.extend(["--gpu-index", str(resolved.gpu_index)])
        _, setup = _run_service(
            setup_args, temp_root=temp_root, root=service_root, python=service_python,
        )
        env_path = service_root / "media.env"
        state["env_file"] = env_path
        _require_private_file(env_path, "Service environment file")
        _require(
            env_path.resolve().is_relative_to(temp_root.resolve())
            and service_root.resolve().is_relative_to(temp_root.resolve()),
            "Service paths escaped the private temporary root.",
        )
        env = _read_private_env(env_path)
        service_facts = validate_service_environment(
            env,
            temp_root=temp_root,
            service_root=service_root,
            expected_port=port,
            expected_hls_encoder=resolved.hls_encoder,
            expected_gpu_index=resolved.gpu_index if resolved.hls_encoder == "h264_nvenc" else None,
        )
        _require(
            setup.get("config", {}).get("shared_playback_enabled") is True,
            "Setup did not report shared playback enabled.",
        )
        _require(
            setup.get("config", {}).get("jellyfin_configured") is False,
            "Setup unexpectedly configured a provider.",
        )
        _, validated = _run_service(
            ["validate"], temp_root=temp_root, root=service_root, python=service_python,
        )
        _require(bool(validated.get("ok")), "Packaged service validation failed.")
        _, preflight = _run_service(
            ["preflight", "--skip-upstream"],
            temp_root=temp_root, root=service_root, python=service_python,
        )
        _require(bool(preflight.get("ok")), "Packaged service preflight failed.")

        clip_path = service_root / "media" / f"{FIXTURE_TITLE}.mp4"
        _log(
            f"generating {resolved.clip_seconds:.0f}s {resolved.width}x{resolved.height} "
            f"synthetic H.264/AAC clip"
        )
        clip = generate_synthetic_clip(
            clip_path,
            temp_root=temp_root,
            ffmpeg=ffmpeg,
            ffprobe=ffprobe,
            width=resolved.width,
            height=resolved.height,
            fps=resolved.fps,
            duration_seconds=float(resolved.clip_seconds),
        )
        _, scan = _run_service(
            ["scan"], temp_root=temp_root, root=service_root, python=service_python,
        )
        _require(int(scan.get("scanned", 0)) >= 1, "Packaged scan did not register the synthetic clip.")
        _require(int(scan.get("offers_published", 0)) >= 1, "Packaged scan did not publish a media offer.")

        _log("starting disposable packaged service")
        _, start = _run_service(
            ["start"], temp_root=temp_root, root=service_root, python=service_python,
        )
        _require(bool(start.get("running")), "Packaged Python service did not start.")
        service_pid = int(start.get("pid", 0))
        _require(service_pid > 1, "Packaged service did not report a managed PID.")
        state["service_running"] = True
        _require(
            _managed_service_pids(env_path) == [service_pid],
            "Expected exactly one packaged Python service owner process.",
        )
        _require(
            str(start.get("origin")) == origin,
            "Service origin did not match the ephemeral loopback listener.",
        )
        _, health = _run_service(
            ["health"], temp_root=temp_root, root=service_root, python=service_python,
        )
        _require(bool(health.get("ok")), "Packaged service health check failed.")
        _require(health.get("auth", {}).get("ok") is True, "Packaged service authenticated health failed.")
        _require(health.get("media_catalog", {}).get("item_count") == 1, "Packaged service did not see one catalog item.")
        playback_db_path = Path(env["OZMA_MEDIA_PLAYBACK_DB"])
        _require_private_file(playback_db_path, "Shared playback database")
        _require(playback_db_path.resolve().is_relative_to(service_root.resolve()), "Shared playback database escaped service root.")
        _require_private_file(env_path, "Service environment file")
        env_after_start = _read_private_env(env_path)
        _require(env_after_start.get("OZMA_MEDIA_PLAYBACK_DB") == str(playback_db_path), "Shared playback configuration drifted.")

        username = env["OZMA_MEDIA_SERVICE_LOGIN_USERNAME"]
        password = env["OZMA_MEDIA_SERVICE_LOGIN_PASSWORD"]
        state["known_secrets"].append(password)
        principal_user_id = env["OZMA_MEDIA_PRINCIPAL_USER_ID"]
        auth_dir = temp_root / "native-auth"
        auth_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        os.chmod(auth_dir, 0o700)
        token_file = auth_dir / "viewer.token"

        api = httpx.Client(
            base_url=origin,
            timeout=15.0,
            trust_env=False,
            follow_redirects=False,
        )
        try:
            token, user_id = _login(api, username, password)
            _require(user_id == principal_user_id, "Owner login did not resolve to the bound media principal.")
            state["known_secrets"].append(token)
            _write_private_new_file(token_file, (token + "\n").encode("utf-8"))
            _require_private_file(token_file, "Native viewer token file")

            browse = _api_request(
                api, "GET", "/api/v1/media/catalog/browse",
                token=token, params={"limit": "50"},
            )
            _require(browse.status_code == 200, f"Authenticated catalog browse failed: HTTP {browse.status_code}.")
            items = _json_body(browse).get("items")
            _require(isinstance(items, list) and len(items) == 1, "Expected one catalog item from the synthetic clip.")
            identity = items[0].get("media_identity") if isinstance(items[0], dict) else None
            _require(isinstance(identity, dict), "Catalog item has no media identity.")
            work_id = identity.get("work_id")
            edition_id = identity.get("edition_id")
            _require(isinstance(work_id, str) and bool(work_id), "Catalog work identity is missing.")
            _require(isinstance(edition_id, str) and bool(edition_id), "Catalog edition identity is missing.")
            select_response = _api_request(
                api, "GET", "/api/v1/media/offers/select",
                token=token,
                params={"work_id": work_id, "edition_id": edition_id},
            )
            _require(select_response.status_code == 200, f"Offer selection failed: HTTP {select_response.status_code}.")
            offer = _json_body(select_response).get("offer")
            _require(isinstance(offer, dict), "Offer selection returned no offer.")
            _require(
                offer.get("work_id") == work_id and offer.get("edition_id") == edition_id
                and isinstance(offer.get("offer_id"), str) and bool(offer["offer_id"]),
                "Selected offer identity drifted from the exact synthetic edition.",
            )
            _require(
                _api_request(api, "GET", "/api/v1/media/offers/select", params={"work_id": work_id, "edition_id": edition_id}).status_code == 401,
                "Unauthenticated offer selection was not denied.",
            )

            def make_client(state_dir: Path, *, home_name: str) -> NativeClient:
                home_dir = temp_root / home_name
                env_for_client = _child_env(temp_root, home_name=home_name)
                command = build_native_command(
                    native_bin,
                    origin=origin,
                    token_file=token_file,
                    state_dir=state_dir,
                    mpv=str(mpv),
                )
                _require(
                    token not in " ".join(command) and password not in " ".join(command),
                    "Native client argv contained a credential value.",
                )
                client = NativeClient(
                    command,
                    env_for_client,
                    redactor=lambda text: redact_secrets(text, state["known_secrets"]),
                )
                state["clients"].append(client)
                _log(
                    f"started native client for {state_dir.name} "
                    f"(headless mpv={Path(str(mpv)).name}, home={home_dir.name})"
                )
                return client

            clip_duration_ms = int(round(float(clip["duration_seconds"]) * 1000))
            direct_state_dir = temp_root / "native-state-direct"
            direct_client = make_client(direct_state_dir, home_name="native-home-direct")
            play = _form_command_for_play(
                direct_client,
                work_id=work_id,
                edition_id=edition_id,
                hls=False,
                resume=False,
                timeout=35.0,
            )
            playing_started_at = time.monotonic()
            _require(play["offer_id"] == offer["offer_id"], "Direct native playback bound an unexpected offer.")
            _require(play["selected_offer_id"] == offer["offer_id"], "Direct native selection returned an unexpected offer.")
            direct_session_id = play["lease_session_id"]
            direct_mpv_pid = play["mpv_pid"]
            state["session_records"].append(("direct", direct_session_id, play["lease_generation"]))
            state["mpv_pids"].add(direct_mpv_pid)
            mpv_checks = _inspect_mpv(direct_mpv_pid, state["known_secrets"])
            initial_obs = _get_playback(api, token, direct_session_id)
            _require(initial_obs.get("state") == "playing", "Direct playback was not observed as playing.")
            _require(initial_obs.get("active") is True, "Direct playback lease was not active.")
            _log(
                f"direct session playing; sustaining for {resolved.direct_seconds:.0f}s "
                f"across at least two 60s lease TTLs"
            )
            direct_sustain = _observe_until_sustained(
                direct_client,
                api,
                token,
                session_id=direct_session_id,
                offer=offer,
                required_seconds=float(resolved.direct_seconds),
                play_sent_at=play["play_sent_at"],
                playing_started_at=playing_started_at,
                initial_observation=initial_obs,
                initial_position_ms=play["position_ms"],
                clip_duration_ms=clip_duration_ms,
                wall_budget_deadline=wall_budget_deadline,
                progress_offsets=(60.0, 120.0),
            )
            direct_heartbeat = assert_sustained_heartbeat_evidence(
                direct_sustain["samples"],
                initial_sequence=direct_sustain["initial_sequence"],
                required_seconds=max(MIN_SUSTAINED_SECONDS, float(resolved.direct_seconds)),
            )
            _require(
                direct_sustain["final_play_elapsed_seconds"] >= MIN_SUSTAINED_SECONDS,
                "Direct playback wall clock was below 125 seconds.",
            )
            _log(
                f"direct sustained playback qualified: {direct_sustain['final_play_elapsed_seconds']:.1f}s, "
                f"{direct_heartbeat['heartbeats_observed']} heartbeats"
            )
            direct_transport = _exercise_pause_seek_resume(
                direct_client,
                api,
                token,
                session_id=direct_session_id,
                seek_seconds=float(resolved.seek_seconds),
                label="direct",
            )
            direct_stop = _stop_and_verify_session(
                direct_client,
                api,
                token,
                session_id=direct_session_id,
                offer=offer,
                label="direct",
                mpv_pid=direct_mpv_pid,
                clip_duration_ms=clip_duration_ms,
            )
            direct_state_final = _inspect_native_state(
                direct_state_dir,
                tokens=[token],
                expected_position_ms=direct_stop["stopped_position_ms"],
            )
            _require(direct_state_final["local_progress_matches_stop"], "Direct local progress did not match stop.")
            direct_exit_code = direct_client.close()
            _require(direct_exit_code == 0, "Direct native client did not exit cleanly.")
            _require(token not in direct_client.all_text(), "Direct native output contained a credential.")
            _require("lease_token" not in direct_client.all_text(), "Direct native output contained a lease secret field.")

            def verify_resume(
                *,
                label: str,
                expected_position_ms: int,
                state_name: str,
                home_name: str,
                require_advanced_beyond: bool,
            ) -> dict[str, Any]:
                state_dir = temp_root / state_name
                client = make_client(state_dir, home_name=home_name)
                play_result = _form_command_for_play(
                    client,
                    work_id=work_id,
                    edition_id=edition_id,
                    hls=False,
                    resume=True,
                    timeout=35.0,
                )
                resume_fields = play_result.get("resume_fields") or {}
                _require(resume_fields.get("source") == "controller", f"{label} did not resume from controller progress.")
                try:
                    resumed_ms = int(resume_fields.get("position_ms", "0"))
                except ValueError as exc:
                    raise SustainedQualificationError(f"{label} resume position was malformed.") from exc
                _require(
                    abs(resumed_ms - expected_position_ms) <= 1500,
                    f"{label} resumed at {resumed_ms}ms instead of saved {expected_position_ms}ms.",
                )
                started = time.monotonic()
                resumed_session = play_result["lease_session_id"]
                state["session_records"].append(
                    (label, resumed_session, play_result["lease_generation"]),
                )
                resumed_mpv = play_result["mpv_pid"]
                state["mpv_pids"].add(resumed_mpv)
                mpv_check = _inspect_mpv(resumed_mpv, state["known_secrets"])
                client.send("wait 1500")
                advance_line = client.wait_regex(r"^state: playing position_ms:", timeout=10.0)
                advance_fields = parse_colon_fields(advance_line)
                advanced_ms = int(advance_fields.get("position_ms", "0"))
                _require(
                    advanced_ms >= play_result["position_ms"] + 500,
                    f"{label} did not advance after resume.",
                )
                wait_for_observed_state(
                    api, token, resumed_session,
                    lambda body: body.get("state") == "playing" and body.get("active") is True,
                    timeout=8.0, description=f"{label} playing observation",
                )
                stop_result = _stop_and_verify_session(
                    client,
                    api,
                    token,
                    session_id=resumed_session,
                    offer=offer,
                    label=label,
                    mpv_pid=resumed_mpv,
                    clip_duration_ms=clip_duration_ms,
                )
                if require_advanced_beyond:
                    _require(
                        stop_result["stopped_position_ms"] > expected_position_ms,
                        f"{label} did not persist progress beyond the resumed position.",
                    )
                state_result = _inspect_native_state(
                    state_dir,
                    tokens=[token],
                    expected_position_ms=stop_result["stopped_position_ms"],
                )
                _require(state_result["local_progress_matches_stop"], f"{label} local progress did not match stop.")
                exit_code = client.close()
                _require(exit_code == 0, f"{label} native client did not exit cleanly.")
                _require(token not in client.all_text(), f"{label} output contained a credential.")
                _require("lease_token" not in client.all_text(), f"{label} output contained a lease secret field.")
                _require(time.monotonic() - started < 60.0, f"{label} exceeded its bounded short-run time.")
                resume_wall_seconds = round(time.monotonic() - started, 3)
                return {
                    "resume_source": "controller",
                    "resume_position_ms": resumed_ms,
                    "resume_matches_saved_progress": True,
                    "resumed_at_position_ms": play_result["position_ms"],
                    "advanced_position_ms": advanced_ms,
                    "advanced_after_resume": True,
                    "playing_wall_seconds": resume_wall_seconds,
                    "lease_generation": play_result["lease_generation"],
                    "stopped_position_ms": stop_result["stopped_position_ms"],
                    "saved_progress_position_ms": stop_result["saved_progress_position_ms"],
                    "saved_progress_matches_stop": stop_result["progress_matches_stop"],
                    "progress_advanced_beyond_previous": stop_result["stopped_position_ms"] > expected_position_ms,
                    "mpv_headless": mpv_check,
                    "local_state": state_result,
                    "native_exit_code": exit_code,
                }

            _log("verifying stop/resume from controller progress in a fresh native client")
            direct_resume = verify_resume(
                label="direct_resume",
                expected_position_ms=direct_stop["saved_progress_position_ms"],
                state_name="native-state-direct-resume",
                home_name="native-home-direct-resume",
                require_advanced_beyond=True,
            )

            # HLS path
            hls_root = service_root / "hls"
            extra_hls_start_trials: list[dict[str, Any]] = []
            for trial_index in range(1, resolved.hls_start_trials):
                label = f"hls_start_trial_{trial_index}"
                trial_started = time.monotonic()
                trial_state_dir = temp_root / f"native-state-{label}"
                trial_client = make_client(
                    trial_state_dir, home_name=f"native-home-{label}",
                )
                trial_play = _form_command_for_play(
                    trial_client,
                    work_id=work_id,
                    edition_id=edition_id,
                    hls=True,
                    resume=False,
                    timeout=35.0,
                    hls_timeout=180.0,
                )
                trial_startup_wall = round(time.monotonic() - trial_started, 3)
                _require(
                    trial_play["offer_id"] == offer["offer_id"],
                    f"{label} bound an unexpected offer.",
                )
                _require(
                    trial_play["selected_offer_id"] == offer["offer_id"],
                    f"{label} selection returned an unexpected offer.",
                )
                trial_hls_id = trial_play["hls_session_id"]
                _require(bool(trial_hls_id), f"{label} did not report an HLS session.")
                trial_lease_session = trial_play["lease_session_id"]
                state["session_records"].append((
                    label, trial_lease_session, trial_play["lease_generation"],
                ))
                trial_mpv_pid = trial_play["mpv_pid"]
                state["mpv_pids"].add(trial_mpv_pid)
                _inspect_mpv(trial_mpv_pid, state["known_secrets"])
                trial_package = _inspect_hls_package(hls_root, trial_hls_id)
                trial_master = _api_request(
                    api, "GET", f"/api/v1/media/hls/{trial_hls_id}/master.m3u8",
                    token=token,
                )
                _require(
                    trial_master.status_code == 200
                    and trial_master.text.startswith("#EXTM3U"),
                    f"{label} master playlist was not served.",
                )
                trial_stop = _stop_and_verify_session(
                    trial_client,
                    api,
                    token,
                    session_id=trial_lease_session,
                    offer=offer,
                    label=label,
                    mpv_pid=trial_mpv_pid,
                    clip_duration_ms=clip_duration_ms,
                )
                trial_closed_status = _api_request(
                    api, "GET", f"/api/v1/media/hls/{trial_hls_id}/master.m3u8",
                    token=token,
                ).status_code
                _require(
                    trial_closed_status in {403, 404},
                    f"{label} closed HLS session was still served.",
                )
                _require(
                    not (hls_root / trial_hls_id).exists(),
                    f"{label} package directory was not removed after stop.",
                )
                trial_state_final = _inspect_native_state(
                    trial_state_dir,
                    tokens=[token],
                    expected_position_ms=trial_stop["stopped_position_ms"],
                )
                _require(
                    trial_state_final["local_progress_matches_stop"],
                    f"{label} local progress did not match stop.",
                )
                trial_exit_code = trial_client.close()
                _require(trial_exit_code == 0, f"{label} native client did not exit cleanly.")
                _require(token not in trial_client.all_text(), f"{label} output contained a credential.")
                _require(
                    "lease_token" not in trial_client.all_text(),
                    f"{label} output contained a lease secret field.",
                )
                trial_report = {
                    "trial": trial_index,
                    "startup_wall_seconds": trial_startup_wall,
                    "package_files": trial_package["package_files"],
                    "package_bytes": trial_package["package_bytes"],
                    "master_playlist_http_status": trial_master.status_code,
                    "closed_hls_http_status": trial_closed_status,
                    "package_cleaned_after_stop": True,
                    "native_exit_code": trial_exit_code,
                }
                extra_hls_start_trials.append(trial_report)
                _log(
                    f"HLS repeated start trial {trial_index}/{resolved.hls_start_trials - 1} "
                    f"qualified in {trial_startup_wall:.1f}s"
                )

            hls_state_dir = temp_root / "native-state-hls"
            hls_client = make_client(hls_state_dir, home_name="native-home-hls")
            _log("starting HLS playback (controller packaging + headless mpv through loopback proxy)")
            hls_play = _form_command_for_play(
                hls_client,
                work_id=work_id,
                edition_id=edition_id,
                hls=True,
                resume=False,
                timeout=35.0,
                hls_timeout=180.0,
            )
            hls_play_observed_at = time.monotonic()
            _require(hls_play["offer_id"] == offer["offer_id"], "HLS native playback bound an unexpected offer.")
            _require(hls_play["selected_offer_id"] == offer["offer_id"], "HLS native selection returned an unexpected offer.")
            hls_session_id = hls_play["hls_session_id"]
            _require(bool(hls_session_id), "Native HLS playback did not report an HLS session.")
            hls_lease_session = hls_play["lease_session_id"]
            state["session_records"].append(("hls", hls_lease_session, hls_play["lease_generation"]))
            hls_mpv_pid = hls_play["mpv_pid"]
            state["mpv_pids"].add(hls_mpv_pid)
            hls_mpv_check = _inspect_mpv(hls_mpv_pid, state["known_secrets"])
            hls_package = _inspect_hls_package(hls_root, hls_session_id)
            master_response = _api_request(
                api, "GET", f"/api/v1/media/hls/{hls_session_id}/master.m3u8", token=token,
            )
            _require(master_response.status_code == 200, f"HLS master playlist request failed: HTTP {master_response.status_code}.")
            _require(master_response.text.startswith("#EXTM3U"), "HLS master playlist body was malformed.")
            _require(
                _api_request(api, "GET", f"/api/v1/media/hls/{hls_session_id}/master.m3u8").status_code == 401,
                "Unauthenticated HLS playlist access was not denied.",
            )
            hls_initial_obs = _get_playback(api, token, hls_lease_session)
            _require(hls_initial_obs.get("state") == "playing", "HLS playback was not observed as playing.")
            _require(hls_initial_obs.get("active") is True, "HLS playback lease was not active.")
            _require(
                hls_initial_obs.get("encoder_id") == hls_session_id,
                "HLS playback lease did not bind the HLS session id as its encoder.",
            )
            _log(f"HLS session playing; sustaining for {resolved.hls_seconds:.0f}s")
            hls_sustain = _observe_until_sustained(
                hls_client,
                api,
                token,
                session_id=hls_lease_session,
                offer=offer,
                required_seconds=float(resolved.hls_seconds),
                play_sent_at=hls_play["play_sent_at"],
                playing_started_at=hls_play_observed_at,
                initial_observation=hls_initial_obs,
                initial_position_ms=hls_play["position_ms"],
                clip_duration_ms=clip_duration_ms,
                wall_budget_deadline=wall_budget_deadline,
                progress_offsets=(),
            )
            if float(resolved.hls_seconds) >= MIN_SUSTAINED_SECONDS:
                hls_heartbeat = assert_sustained_heartbeat_evidence(
                    hls_sustain["samples"],
                    initial_sequence=hls_sustain["initial_sequence"],
                    required_seconds=float(resolved.hls_seconds),
                )
            else:
                hls_heartbeat = assert_short_heartbeat_evidence(
                    hls_sustain["samples"],
                    initial_sequence=hls_sustain["initial_sequence"],
                    required_seconds=float(resolved.hls_seconds),
                )
            hls_transport = _exercise_pause_seek_resume(
                hls_client,
                api,
                token,
                session_id=hls_lease_session,
                seek_seconds=float(resolved.seek_seconds),
                label="hls",
            )
            hls_stop = _stop_and_verify_session(
                hls_client,
                api,
                token,
                session_id=hls_lease_session,
                offer=offer,
                label="hls",
                mpv_pid=hls_mpv_pid,
                clip_duration_ms=clip_duration_ms,
            )
            hls_closed_response = _api_request(
                api, "GET", f"/api/v1/media/hls/{hls_session_id}/master.m3u8", token=token,
            )
            _require(hls_closed_response.status_code in {403, 404}, "Closed HLS session was still served.")
            _require(
                not (hls_root / hls_session_id).exists(),
                "Closed HLS package directory was not removed.",
            )
            hls_state_final = _inspect_native_state(
                hls_state_dir,
                tokens=[token],
                expected_position_ms=hls_stop["stopped_position_ms"],
            )
            _require(hls_state_final["local_progress_matches_stop"], "HLS local progress did not match stop.")
            hls_exit_code = hls_client.close()
            _require(hls_exit_code == 0, "HLS native client did not exit cleanly.")
            _require(token not in hls_client.all_text(), "HLS native output contained a credential.")
            _require("lease_token" not in hls_client.all_text(), "HLS native output contained a lease secret field.")
            _log("HLS playback, seek, resume and package cleanup qualified")

            post_hls_resume = verify_resume(
                label="post_hls_resume",
                expected_position_ms=hls_stop["saved_progress_position_ms"],
                state_name="native-state-post-hls-resume",
                home_name="native-home-post-hls-resume",
                require_advanced_beyond=True,
            )

            _require(
                hashlib.sha256(clip_path.read_bytes()).hexdigest() == clip["sha256"],
                "Synthetic clip bytes changed during qualification.",
            )
            clip["unchanged"] = True
            _require(
                _managed_service_pids(env_path) == [service_pid],
                "Packaged service owner process changed during qualification.",
            )
            _, health_before_stop = _run_service(
                ["health"], temp_root=temp_root, root=service_root, python=service_python,
            )
            _require(bool(health_before_stop.get("ok")), "Packaged service health failed before stop.")
            _log("stopping disposable service and checking shared playback state")
            _, stopped = _run_service(
                ["stop", "--timeout", "5"],
                temp_root=temp_root, root=service_root, python=service_python,
            )
            _require(bool(stopped.get("stopped")), "Packaged service stop did not stop the managed owner.")
            state["service_running"] = False
            _require(_managed_service_pids(env_path) == [], "Packaged service left a Python owner process after stop.")
            _require(_wait_pid_dead(service_pid, timeout=4.0), "Packaged service PID remained after stop.")
            try:
                with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe_socket:
                    probe_socket.settimeout(0.5)
                    closed_port = probe_socket.connect_ex(("127.0.0.1", port)) != 0
            except OSError:
                closed_port = True
            _require(closed_port, "Service loopback port remained open after stop.")

            shared = inspect_shared_playback_db(
                playback_db_path,
                temp_root=temp_root,
                expected_generations={
                    role: (session_id, generation)
                    for role, session_id, generation in state["session_records"]
                },
            )
            _require(shared["integrity"] == "ok", "Shared playback SQLite integrity check failed.")

            total_playback_seconds = round(
                direct_sustain["final_play_elapsed_seconds"]
                + hls_sustain["final_play_elapsed_seconds"]
                + direct_resume["playing_wall_seconds"]
                + post_hls_resume["playing_wall_seconds"],
                3,
            )
            report = {
                "schema": REPORT_SCHEMA,
                "ok": True,
                "scope": SCOPE_LABEL,
                "rust_cutover_signoff": False,
                "live_calls": False,
                "provider_configured": False,
                "live_devices_used": False,
                "host_audio_modified": False,
                "physical_output_used": False,
                "config": {
                    "direct_seconds": resolved.direct_seconds,
                    "hls_seconds": resolved.hls_seconds,
                    "clip_seconds": resolved.clip_seconds,
                    "width": resolved.width,
                    "height": resolved.height,
                    "fps": resolved.fps,
                    "seek_seconds": resolved.seek_seconds,
                    "hls_encoder": resolved.hls_encoder,
                    "hls_start_trials": resolved.hls_start_trials,
                    "gpu_index": resolved.gpu_index,
                    "probe_gpu_encode": resolved.probe_gpu_encode,
                    "max_wall_seconds": resolved.max_wall_seconds,
                    "lease_ttl_seconds": LEASE_TTL_SECONDS,
                    "heartbeat_interval_seconds": HEARTBEAT_INTERVAL_SECONDS,
                    "reuse_host_audio_or_display": False,
                },
                "inventory": inventory,
                "binaries": {
                    "native_binary": "ozma-media-native/target/release/ozma-media-native",
                    "native_binary_sha256": native_sha256,
                    "native_binary_executable": True,
                    "mpv_path": str(mpv),
                    "mpv_headless_outputs": ["--vo=null", "--ao=null", "--force-window=no"],
                    "ffmpeg_path": str(ffmpeg),
                    "ffprobe_path": str(ffprobe),
                    "service_python": Path(service_python).name,
                    "service_script": "scripts/ozma_media_service.py",
                },
                "service": {
                    **service_facts,
                    "packaged_wrapper_used": True,
                    "setup_ok": True,
                    "validate_ok": True,
                    "preflight_ok": True,
                    "preflight_skipped_upstream": True,
                    "scan_scanned": int(scan.get("scanned", 0)),
                    "scan_offers_published": int(scan.get("offers_published", 0)),
                    "started_single_owner": True,
                    "health_ok": True,
                    "authenticated_health_ok": True,
                    "stopped_cleanly": True,
                    "loopback_port_closed_after_stop": True,
                    "provider_configured": False,
                    "playback_database_private": True,
                    "playback_database_inside_service_root": True,
                },
                "clip": clip,
                "direct": {
                    "session_id_redacted": True,
                    "lease_generation": play["lease_generation"],
                    "encoder_id": "direct",
                    "destination_id": "local",
                    "playing_wall_seconds": direct_sustain["final_play_elapsed_seconds"],
                    "lease_wall_seconds_lower_bound": direct_sustain["final_lease_elapsed_seconds"],
                    "reached_125s_playback": direct_sustain["final_play_elapsed_seconds"] >= MIN_SUSTAINED_SECONDS,
                    "initial_position_ms": play["position_ms"],
                    "final_sustained_client_position_ms": direct_sustain["final_client_position_ms"],
                    "duration_ms": clip_duration_ms,
                    "heartbeat_evidence": direct_heartbeat,
                    "heartbeat_sequence_changes": direct_sustain["changes"],
                    "observations": direct_sustain["samples"],
                    "progress_checks": direct_sustain["progress_checks"],
                    "pause_seek_resume": direct_transport,
                    "stop": direct_stop,
                    "local_state": direct_state_final,
                    "mpv": {**mpv_checks, "mpv_exited_after_stop": direct_stop["mpv_exited_after_stop"]},
                    "native_exit_code": direct_exit_code,
                },
                "direct_resume": direct_resume,
                "hls": {
                    "session_id_redacted": True,
                    "lease_generation": hls_play["lease_generation"],
                    "encoder_id_is_hls_session": True,
                    "destination_id": "local",
                    "playing_wall_seconds": hls_sustain["final_play_elapsed_seconds"],
                    "lease_wall_seconds_lower_bound": hls_sustain["final_lease_elapsed_seconds"],
                    "initial_position_ms": hls_play["position_ms"],
                    "final_sustained_client_position_ms": hls_sustain["final_client_position_ms"],
                    "duration_ms": clip_duration_ms,
                    "heartbeat_evidence": hls_heartbeat,
                    "heartbeat_sequence_changes": hls_sustain["changes"],
                    "observations": hls_sustain["samples"],
                    **hls_package,
                    "master_playlist_http_status": master_response.status_code,
                    "package_cleaned_after_stop": True,
                    "closed_hls_http_status": hls_closed_response.status_code,
                    "pause_seek_resume": hls_transport,
                    "stop": hls_stop,
                    "local_state": hls_state_final,
                    "mpv": {**hls_mpv_check, "mpv_exited_after_stop": hls_stop["mpv_exited_after_stop"]},
                    "native_exit_code": hls_exit_code,
                },
                "hls_repeated_starts": {
                    "requested_trials": resolved.hls_start_trials,
                    "additional_trials": len(extra_hls_start_trials),
                    "trials": extra_hls_start_trials,
                    "all_cleaned": True,
                },
                "post_hls_resume": post_hls_resume,
                "shared_playback": {
                    "enabled": True,
                    "database_private": True,
                    "integrity": shared["integrity"],
                    "verified_sessions": shared["verified_sessions"],
                    "row_count": shared["row_count"],
                    "closed_sessions": shared["closed_sessions"],
                    "all_expected_sessions_closed": shared["all_expected_sessions_closed"],
                    "database_read_via_private_copy": True,
                },
                "progress": {
                    "controller_progress_persisted": True,
                    "local_progress_persisted": True,
                    "direct_progress_checks": direct_sustain["progress_checks"],
                    "direct_resume_matches_controller": direct_resume["resume_matches_saved_progress"],
                    "hls_progress_saved": True,
                    "hls_resume_matches_controller": post_hls_resume["resume_matches_saved_progress"],
                    "credentials_not_in_state_or_output": True,
                },
                "timings": {
                    "total_wall_seconds": round(time.monotonic() - run_started_at, 2),
                    "playback_wall_seconds_direct": direct_sustain["final_play_elapsed_seconds"],
                    "playback_wall_seconds_hls": hls_sustain["final_play_elapsed_seconds"],
                    "total_playback_wall_seconds": total_playback_seconds,
                    "budget_seconds": resolved.max_wall_seconds,
                    "within_budget": time.monotonic() - run_started_at <= float(resolved.max_wall_seconds),
                },
                "runtime_bounds": {
                    "wall_budget_seconds": resolved.max_wall_seconds,
                    "clip_bytes_bound": MAX_CLIP_BYTES,
                    "clip_bytes": clip["bytes"],
                    "hls_package_bytes_bound": MAX_HLS_PACKAGE_BYTES,
                    "hls_package_bytes": hls_package["package_bytes"],
                    "hls_package_files_bound": MAX_HLS_PACKAGE_FILES,
                    "hls_package_files": hls_package["package_files"],
                    "native_output_lines_bound": MAX_NATIVE_OUTPUT_LINES,
                    "single_service_owner": True,
                    "one_playback_client_at_a_time": True,
                    "within_bounds": True,
                },
                "checks": {
                    "read_only_inventory_collected": True,
                    "packaged_service_shared_playback_enabled": True,
                    "no_provider_or_live_device_config": True,
                    "direct_hls_both_played": True,
                    "direct_sustained_wall_clock_two_ttls": True,
                    "heartbeats_renewed_lease_across_two_ttls": True,
                    "direct_pause_seek_resume": True,
                    "direct_stop_progress_saved": True,
                    "stop_resume_from_controller_progress": True,
                    "hls_packaged_played_and_cleaned": True,
                    "hls_repeated_start_trials_clean": True,
                    "hls_pause_seek_resume": True,
                    "hls_stop_progress_saved": True,
                    "shared_sqlite_registry_verified": True,
                    "local_state_progress_private": True,
                    "mpv_headless_null_outputs": True,
                    "no_credentials_in_argv_output_state": True,
                    "cleanup_verified": False,  # set after finally
                },
            }
        finally:
            try:
                api.close()
            except Exception:  # noqa: BLE001
                pass
    except Exception as exc:
        if isinstance(exc, SustainedQualificationError):
            message = str(exc)
        else:
            message = redact_secrets(f"{type(exc).__name__}: {exc}", state["known_secrets"])
        raise SustainedQualificationError(message) from None
    finally:
        cleanup = _cleanup_run(state, temp_root, force_temp_root=temp_root)
        temp_root_removed = bool(cleanup.get("temporary_root_removed"))
        state["known_secrets"].clear()
    if report is not None:
        report["cleanup"] = cleanup
        report["timings"]["total_wall_seconds_with_cleanup"] = round(time.monotonic() - run_started_at, 2)
        report["checks"]["cleanup_verified"] = bool(cleanup.get("cleanup_ok"))
        report["cleanup"]["temporary_root_removed"] = temp_root_removed
    _require(report is not None, "Sustained qualification did not produce a report.")
    _require(bool(cleanup.get("cleanup_ok")), "Sustained qualification cleanup was incomplete.")
    _require(all(report["checks"].values()), "One or more sustained qualification checks failed.")
    return report


def inspect_shared_playback_db(
    db_path: Path,
    *,
    temp_root: Path,
    expected_generations: Mapping[str, tuple[str, int]] | None = None,
) -> dict[str, Any]:
    """Inspect a copy of the shared playback SQLite database read-only."""
    _require_private_file(db_path, "Shared playback database")
    inspect_dir = temp_root / "shared-inspect"
    if inspect_dir.exists():
        shutil.rmtree(inspect_dir)
    inspect_dir.mkdir(mode=0o700)
    os.chmod(inspect_dir, 0o700)
    copy_path = inspect_dir / db_path.name
    try:
        shutil.copyfile(db_path, copy_path)
        os.chmod(copy_path, 0o600)
        for suffix in ("-wal", "-shm", "-journal"):
            sidecar = Path(f"{db_path}{suffix}")
            if sidecar.is_file():
                target = Path(f"{copy_path}{suffix}")
                shutil.copyfile(sidecar, target)
                os.chmod(target, 0o600)
        with sqlite3.connect(str(copy_path), timeout=5.0) as db:
            integrity_row = db.execute("PRAGMA integrity_check").fetchone()
            integrity = integrity_row[0] if integrity_row else "unavailable"
            rows = db.execute(
                "SELECT session_id, generation, state, last_sequence, position_ms, "
                "active, expired, invalidated FROM playback_owner_sessions ORDER BY generation"
            ).fetchall()
    except (OSError, sqlite3.Error) as exc:
        raise SustainedQualificationError("Shared playback database copy could not be inspected.") from exc
    finally:
        try:
            shutil.rmtree(inspect_dir)
        except OSError:
            pass
    parsed_rows = [
        {
            "session_id": row[0],
            "generation": int(row[1]),
            "state": row[2],
            "last_sequence": int(row[3]) if row[3] is not None else None,
            "position_ms": int(row[4]),
            "active": bool(row[5]),
            "expired": bool(row[6]),
            "invalidated": bool(row[7]),
        }
        for row in rows
    ]
    verified: list[dict[str, Any]] = []
    all_expected_closed = True
    if expected_generations:
        by_id = {row["session_id"]: row for row in parsed_rows}
        for role, (session_id, generation) in expected_generations.items():
            row = by_id.get(session_id)
            _require(row is not None, f"Shared playback database did not contain the {role} session.")
            _require(row["generation"] == generation, f"Shared playback database generation mismatch for {role}.")
            _require(row["state"] == "closed" and row["active"] is False, f"Shared playback session {role} was not closed.")
            _require(row["invalidated"] is False, f"Shared playback session {role} was invalidated.")
            verified.append({
                "role": role,
                "generation": row["generation"],
                "state": row["state"],
                "active": row["active"],
                "expired_sweep_flag": row["expired"],
                "invalidated": row["invalidated"],
                "last_sequence": row["last_sequence"],
                "position_ms": row["position_ms"],
            })
    closed_sessions = sum(
        1 for row in parsed_rows
        if row["state"] == "closed" and row["active"] is False
    )
    if expected_generations is not None:
        all_expected_closed = bool(verified) and len(verified) == len(expected_generations)
    return {
        "integrity": integrity,
        "verified_sessions": verified,
        "row_count": len(parsed_rows),
        "closed_sessions": closed_sessions,
        "all_expected_sessions_closed": all_expected_closed,
    }


def _cleanup_run(
    state: Mapping[str, Any],
    temp_root: Path,
    *,
    force_temp_root: Path | None = None,
) -> dict[str, Any]:
    temp_root = force_temp_root or temp_root
    result: dict[str, Any] = {
        "client_processes_closed": True,
        "mpv_processes_stopped": True,
        "service_stopped": True,
        "forced_service_kill": False,
        "remaining_pids": [],
        "temporary_root_removed": False,
        "cleanup_ok": False,
    }
    for client in list(state.get("clients") or []):
        try:
            if isinstance(client, NativeClient):
                client.close()
        except Exception:  # noqa: BLE001
            result["client_processes_closed"] = False
    for pid in sorted(state.get("mpv_pids") or []):
        if isinstance(pid, int) and _pid_alive(pid):
            _terminate_pids([pid])
    for pid in sorted(state.get("mpv_pids") or []):
        if isinstance(pid, int) and _pid_alive(pid):
            result["mpv_processes_stopped"] = False
    service_root = Path(state.get("service_root", temp_root / "service"))
    env_file = state.get("env_file")
    stop_result = _stop_managed_service(
        temp_root,
        service_root,
        env_file if isinstance(env_file, Path) else None,
        python=str(state.get("service_python", sys.executable)),
    )
    result["service_stopped"] = bool(stop_result.get("stop_ok"))
    result["forced_service_kill"] = bool(stop_result.get("forced"))
    # Stop anything else whose cmdline still references the unique temporary root.
    stray = _pids_referencing(temp_root)
    if stray:
        _terminate_pids(stray, grace=2.0)
    remaining = sorted(set(_pids_referencing(temp_root)) | set(stop_result.get("remaining_pids") or []))
    result["remaining_pids"] = [pid for pid in remaining if _pid_alive(pid)]
    try:
        if temp_root.exists() or temp_root.is_symlink():
            if temp_root.is_symlink():
                temp_root.unlink()
            else:
                shutil.rmtree(temp_root)
    except OSError:
        pass
    result["temporary_root_removed"] = not temp_root.exists() and not temp_root.is_symlink()
    result["cleanup_ok"] = bool(
        result["client_processes_closed"]
        and result["mpv_processes_stopped"]
        and result["service_stopped"]
        and not result["remaining_pids"]
        and result["temporary_root_removed"]
    )
    return result


def parse_args(argv: Sequence[str] | None = None) -> RunOptions:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--tmp-parent", default=None,
        help="existing real directory under which the private temporary root is created",
    )
    parser.add_argument(
        "--direct-seconds", type=float, default=DEFAULT_DIRECT_SECONDS,
        help="sustained direct playback window in seconds (>=125, default 130)",
    )
    parser.add_argument(
        "--hls-seconds", type=float, default=DEFAULT_HLS_SECONDS,
        help="HLS playback window in seconds (>=25, default 45)",
    )
    parser.add_argument("--clip-seconds", type=float, default=None)
    parser.add_argument("--width", type=int, default=640)
    parser.add_argument("--height", type=int, default=360)
    parser.add_argument("--fps", type=int, default=24)
    parser.add_argument("--seek-seconds", type=float, default=15.0)
    parser.add_argument(
        "--probe-gpu-encode", action="store_true",
        help="explicitly run one bounded synthetic h264_nvenc encode in the temporary root",
    )
    parser.add_argument("--gpu-index", type=int, default=0)
    parser.add_argument("--hls-encoder", choices=("libx264", "h264_nvenc"), default="libx264")
    parser.add_argument(
        "--hls-start-trials", type=int, default=1,
        help="fresh-client HLS start/stop/package-cleanup trials before the sustained HLS session (1-10, default 1)",
    )
    parser.add_argument("--mpv", default=None, help="mpv executable path (default: PATH lookup)")
    parser.add_argument("--native-bin", default=None, help="native CLI binary path")
    parser.add_argument("--max-wall-seconds", type=float, default=None)
    args = parser.parse_args(argv)
    return RunOptions(
        tmp_parent=args.tmp_parent,
        direct_seconds=args.direct_seconds,
        hls_seconds=args.hls_seconds,
        clip_seconds=args.clip_seconds,
        width=args.width,
        height=args.height,
        fps=args.fps,
        seek_seconds=args.seek_seconds,
        probe_gpu_encode=args.probe_gpu_encode,
        gpu_index=args.gpu_index,
        hls_encoder=args.hls_encoder,
        hls_start_trials=args.hls_start_trials,
        mpv=args.mpv,
        native_bin=args.native_bin,
        max_wall_seconds=args.max_wall_seconds,
    )


def main(argv: Sequence[str] | None = None) -> int:
    try:
        options = validate_options(parse_args(argv))
        report = run_qualification(options)
    except Exception as exc:  # noqa: BLE001 - keep errors sanitized
        print(json.dumps({
            "ok": False,
            "schema": REPORT_SCHEMA,
            "scope": SCOPE_LABEL,
            "rust_cutover_signoff": False,
            "error": f"{type(exc).__name__}: {str(exc)[:1200]}",
        }, sort_keys=True))
        return 1
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
