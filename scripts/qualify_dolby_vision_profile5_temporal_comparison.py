#!/usr/bin/env python3
"""Compare Profile 5 RPU application at widely separated source positions.

The private source is selected read-only from Jellyfin's database and must be
the recorded 1920x1080, 1604.768-second Profile 5 item. It is never named in
stdout or the report. Both implementations emit one raw frame at a time into
memory; no source copy, transformed video, or raw frame is persisted.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import subprocess
import time

import numpy as np
from scipy.ndimage import uniform_filter

ROOT = Path(__file__).resolve().parents[1]
CONTAINER = "jellyfin"
GPU_UUID = "GPU-e88e2536-789f-8b56-b2c0-db9e1197497b"
WIDTH = 1920
HEIGHT = 1080
RUNTIME_TICKS = 16_047_680_000
RUNTIME_SECONDS = RUNTIME_TICKS / 10_000_000
POSITIONS = (0.02, 0.20, 0.40, 0.60, 0.80, 0.98)
EVIDENCE = Path.home() / ".config/ozma/media-qualification/evidence/dolby-vision-profile5-temporal-2026-12-15"
LVP_ICD = Path("/usr/share/vulkan/icd.d/lvp_icd.json")
EXPECTED_BYTES = WIDTH * HEIGHT * 3 // 2 * 2


def run(args: list[str], *, timeout: int = 30, env: dict[str, str] | None = None) -> subprocess.CompletedProcess:
    return subprocess.run(args, check=True, capture_output=True, timeout=timeout, env=env)


def select_source() -> tuple[str, Path, int]:
    query = r'''import json,sqlite3
c=sqlite3.connect("file:/config/data/jellyfin.db?mode=ro",uri=True)
q="""select distinct b.Path from MediaStreamInfos s join BaseItems b on b.Id=s.ItemId
where s.StreamType=1 and s.DvProfile=5 and s.DvBlSignalCompatibilityId=0
and s.RpuPresentFlag=1 and s.BlPresentFlag=1 and s.Width=? and s.Height=?
and b.RunTimeTicks=?"""
rows=[r[0] for r in c.execute(q,(1920,1080,16047680000))]
print(json.dumps(rows))'''
    rows = json.loads(run([
        "sudo", "-n", "podman", "exec", CONTAINER, "python3", "-c", query,
    ]).stdout)
    if len(rows) != 1 or not isinstance(rows[0], str):
        raise RuntimeError("private Profile 5 source selector did not return exactly one item")
    container_path = Path(rows[0])
    if not container_path.is_absolute() or not container_path.is_relative_to("/media"):
        raise RuntimeError("selected media source is outside the declared Jellyfin media mount")

    inspect = json.loads(run([
        "sudo", "-n", "podman", "inspect", CONTAINER,
    ]).stdout)[0]
    mounts = [m for m in inspect.get("Mounts", []) if m.get("Destination") == "/media"]
    if len(mounts) != 1 or not mounts[0].get("Source"):
        raise RuntimeError("Jellyfin media mount is not uniquely inspectable")
    host_root = Path(mounts[0]["Source"]).resolve(strict=True)
    host_path = (host_root / container_path.relative_to("/media")).resolve(strict=True)
    if not host_path.is_relative_to(host_root) or not host_path.is_file():
        raise RuntimeError("selected source is not readable inside the media mount")
    return str(container_path), host_path, host_path.stat().st_size


def extract_cuda_frame(container_path: str, offset: float) -> tuple[bytes, str]:
    filters = (
        "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc,"
        "format=p010le,hwupload=derive_device=cuda,"
        "tonemap_cuda=tonemap=none:transfer=smpte2084:matrix=bt2020:"
        "primaries=bt2020:range=tv:format=p010le:apply_dovi=true,"
        "hwdownload,format=p010le,format=yuv420p10le"
    )
    args = [
        "sudo", "-n", "podman", "exec", "--env", "CUDA_DEVICE_ORDER=PCI_BUS_ID",
        CONTAINER, "/usr/lib/jellyfin-ffmpeg/ffmpeg", "-nostdin", "-hide_banner",
        "-loglevel", "verbose", "-init_hw_device", "cuda=cu:0", "-filter_hw_device", "cu",
        "-ss", f"{offset:.3f}", "-i", container_path, "-map", "0:v:0", "-an", "-sn",
        "-vf", filters, "-frames:v", "1", "-pix_fmt", "yuv420p10le",
        "-f", "rawvideo", "pipe:1",
    ]
    result = run(args, timeout=90)
    if len(result.stdout) != EXPECTED_BYTES:
        raise RuntimeError("CUDA frame has an unexpected raw pixel size")
    return result.stdout


def extract_reference_frame(host_path: Path, offset: float) -> bytes:
    filters = (
        "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc,"
        "libplacebo=apply_dolbyvision=true:tonemapping=clip:colorspace=bt2020nc:"
        "color_primaries=bt2020:color_trc=smpte2084:range=limited:format=yuv420p10le"
    )
    env = dict(os.environ)
    env["VK_ICD_FILENAMES"] = str(LVP_ICD)
    result = run([
        "ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error",
        "-init_hw_device", "vulkan=vk:0", "-filter_hw_device", "vk",
        "-ss", f"{offset:.3f}", "-i", str(host_path), "-map", "0:v:0", "-an", "-sn",
        "-vf", filters, "-frames:v", "1", "-pix_fmt", "yuv420p10le",
        "-f", "rawvideo", "pipe:1",
    ], timeout=120, env=env)
    if len(result.stdout) != EXPECTED_BYTES:
        raise RuntimeError("libplacebo frame has an unexpected raw pixel size")
    return result.stdout


def planes(raw: bytes) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    data = np.frombuffer(raw, dtype="<u2")
    y_size = WIDTH * HEIGHT
    c_size = y_size // 4
    if data.size != y_size + 2 * c_size:
        raise RuntimeError("raw frame does not match yuv420p10le dimensions")
    return (
        data[:y_size].reshape(HEIGHT, WIDTH),
        data[y_size:y_size + c_size].reshape(HEIGHT // 2, WIDTH // 2),
        data[y_size + c_size:].reshape(HEIGHT // 2, WIDTH // 2),
    )


def metrics(candidate: bytes, reference: bytes) -> dict[str, object]:
    c_planes = planes(candidate)
    r_planes = planes(reference)
    constants = ((0.01 * 1023) ** 2, (0.03 * 1023) ** 2)
    x = c_planes[0].astype(np.float64)
    y = r_planes[0].astype(np.float64)
    ux = uniform_filter(x, size=11, mode="reflect")
    uy = uniform_filter(y, size=11, mode="reflect")
    vx = uniform_filter(x * x, size=11, mode="reflect") - ux * ux
    vy = uniform_filter(y * y, size=11, mode="reflect") - uy * uy
    covariance = uniform_filter(x * y, size=11, mode="reflect") - ux * uy
    c1, c2 = constants
    ssim = ((2 * ux * uy + c1) * (2 * covariance + c2)) / (
        (ux * ux + uy * uy + c1) * (vx + vy + c2)
    )
    result: dict[str, object] = {"luma_ssim_11x11": float(np.mean(ssim))}
    for name, a, b in zip(("Y", "U", "V"), c_planes, r_planes):
        delta = np.abs(a.astype(np.int32) - b.astype(np.int32))
        result[name] = {
            "mae_codes": float(np.mean(delta)),
            "p99_abs_error_codes": float(np.percentile(delta, 99)),
            "max_abs_error_codes": int(np.max(delta)),
        }
    return result


def main() -> int:
    argparse.ArgumentParser(
        description=(
            "Compare six Dolby Vision Profile 5 frames from the selected "
            "Jellyfin source against FFmpeg libplacebo."
        ),
    ).parse_args()
    started = time.monotonic()
    report: dict[str, object] = {
        "schema": "org.ozma.media.profile5-temporal-comparison/1",
        "date": "2026-12-15",
        "source_selector": {
            "provider": "Jellyfin local database, read-only",
            "video_stream": True,
            "dolby_vision_profile": 5,
            "base_layer_compatibility_id": 0,
            "rpu_present": True,
            "base_layer_present": True,
            "width": WIDTH,
            "height": HEIGHT,
            "runtime_ticks": RUNTIME_TICKS,
            "path_title_and_item_id_retained": False,
        },
        "candidate": "Jellyfin FFmpeg tonemap_cuda with apply_dovi=true and tonemap=none",
        "candidate_gpu": {"ffmpeg_cuda_index": 0, "expected_uuid": GPU_UUID},
        "reference": "FFmpeg libplacebo apply_dolbyvision=true, tonemapping=clip, Mesa lavapipe",
        "output": "1920x1080 yuv420p10le BT.2020/PQ limited range",
        "requested_positions_percent": list(POSITIONS),
        "criteria": {
            "minimum_per_frame_luma_ssim_11x11": 0.98,
            "maximum_plane_mae_codes": 8.0,
            "maximum_plane_p99_abs_error_codes": 32.0,
        },
        "frames": [],
        "raw_frames_retained": False,
        "source_copies_created": False,
    }
    stage = "preflight"
    try:
        if not LVP_ICD.is_file():
            raise RuntimeError("Mesa lavapipe Vulkan ICD is unavailable")
        gpu_rows = run([
            "nvidia-smi", "--query-gpu=index,name,uuid,memory.free", "--format=csv,noheader",
        ]).stdout.decode().splitlines()
        target_gpu = next((row.strip() for row in gpu_rows if GPU_UUID in row), None)
        if not target_gpu or not target_gpu.startswith("0, NVIDIA GeForce GTX 1660 SUPER,"):
            raise RuntimeError("CUDA device 0 is not the GTX 1660 SUPER")
        free_mib = int(target_gpu.rsplit(",", 1)[1].strip().split()[0])
        if free_mib < 1200:
            raise RuntimeError("GTX 1660 SUPER has insufficient free memory for a bounded frame probe")
        report["candidate_gpu"]["nvidia_smi"] = target_gpu
        report["candidate_gpu"]["memory_free_before_mib"] = free_mib
        container_rows = run([
            "sudo", "-n", "podman", "exec", "--env", "CUDA_DEVICE_ORDER=PCI_BUS_ID",
            CONTAINER, "nvidia-smi", "--query-gpu=index,name,uuid,memory.free", "--format=csv,noheader",
        ]).stdout.decode().splitlines()
        container_gpu = next((row.strip() for row in container_rows if GPU_UUID in row), None)
        if not container_gpu or not container_gpu.startswith("0, NVIDIA GeForce GTX 1660 SUPER,"):
            raise RuntimeError("Jellyfin CUDA device 0 is not the GTX 1660 SUPER")
        report["candidate_gpu"]["container_nvidia_smi"] = container_gpu

        stage = "source_selection"
        container_path, host_path, source_bytes = select_source()
        report["source_selector"]["source_size_bytes"] = source_bytes
        report["source_mount_readable"] = True

        for fraction in POSITIONS:
            offset = RUNTIME_SECONDS * fraction
            stage = "cuda_frame"
            candidate = extract_cuda_frame(container_path, offset)
            stage = "reference_frame"
            reference = extract_reference_frame(host_path, offset)
            stage = "frame_metrics"
            result = metrics(candidate, reference)
            result["requested_position_percent"] = fraction * 100
            result["pass"] = (
                result["luma_ssim_11x11"] >= 0.98
                and all(result[p]["mae_codes"] <= 8 for p in ("Y", "U", "V"))
                and all(result[p]["p99_abs_error_codes"] <= 32 for p in ("Y", "U", "V"))
            )
            report["frames"].append(result)
            del candidate, reference

        report["result"] = "pass" if all(f["pass"] for f in report["frames"]) else "fail"
        report["source_privacy"] = "No title, provider item ID, or filesystem path was emitted or persisted."
    except Exception as exc:
        report["result"] = "incomplete"
        failure: dict[str, object] = {"stage": stage, "type": type(exc).__name__}
        if isinstance(exc, RuntimeError):
            failure["message"] = str(exc)
        if isinstance(exc, subprocess.CalledProcessError):
            stderr = exc.stderr.decode("utf-8", "replace") if isinstance(exc.stderr, bytes) else str(exc.stderr or "")
            for private_value in locals().get("container_path", ""), str(locals().get("host_path", "")):
                if private_value:
                    stderr = stderr.replace(private_value, "<private-source>")
            allow = ("cuda", "device", "filter", "format", "error", "failed", "unavailable", "memory")
            diagnostics = [line.strip()[:400] for line in stderr.splitlines()
                           if any(word in line.casefold() for word in allow)]
            failure["returncode"] = exc.returncode
            failure["diagnostics"] = diagnostics[-12:]
        report["failure"] = failure
    finally:
        report["elapsed_seconds"] = round(time.monotonic() - started, 3)
        EVIDENCE.mkdir(parents=True, exist_ok=True, mode=0o700)
        EVIDENCE.chmod(0o700)
        path = EVIDENCE / "report.json"
        path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
        path.chmod(0o600)

    summary = {
        "result": report["result"],
        "frames": len(report["frames"]),
        "passed": sum(bool(f.get("pass")) for f in report["frames"]),
        "failure": report.get("failure"),
        "evidence": str(EVIDENCE / "report.json"),
    }
    print(json.dumps(summary, sort_keys=True))
    return 0 if report["result"] == "pass" else 1


if __name__ == "__main__":
    raise SystemExit(main())
