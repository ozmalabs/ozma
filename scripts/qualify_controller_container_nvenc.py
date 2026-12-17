#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Verify H.264 NVENC inside the deployed controller uses the GTX 1660 SUPER."""

from __future__ import annotations

import argparse
from datetime import datetime
import json
import os
from pathlib import Path
import subprocess
import urllib.request


CONTAINER = "ozma-controller"
GPU_UUID = "GPU-e88e2536-789f-8b56-b2c0-db9e1197497b"
GPU_NAME = "NVIDIA GeForce GTX 1660 SUPER"


def run(command: list[str]) -> str:
    result = subprocess.run(command, check=True, capture_output=True, text=True, timeout=30)
    return result.stdout.strip()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args()
    inspected = json.loads(run(["docker", "inspect", CONTAINER]))[0]
    runtime = inspected["HostConfig"].get("Runtime")
    environment = dict(
        value.split("=", 1) for value in inspected["Config"].get("Env", []) if "=" in value
    )
    expected_environment = {
        "NVIDIA_VISIBLE_DEVICES": "all",
        "NVIDIA_DRIVER_CAPABILITIES": "compute,video,utility",
        "CUDA_DEVICE_ORDER": "PCI_BUS_ID",
        "CUDA_VISIBLE_DEVICES": GPU_UUID,
        "OZMA_MEDIA_HLS_GPU_INDEX": "0",
    }
    if runtime != "nvidia" or any(environment.get(k) != v for k, v in expected_environment.items()):
        raise RuntimeError("Controller container does not have the qualified GTX 1660 SUPER mapping")

    gpu_rows = []
    for line in run([
        "nvidia-smi", "--query-gpu=index,name,pci.bus_id,uuid", "--format=csv,noheader",
    ]).splitlines():
        index, name, pci_bus_id, uuid = (part.strip() for part in line.split(",", 3))
        gpu_rows.append({"index": int(index), "name": name, "pci_bus_id": pci_bus_id, "uuid": uuid})
    selected = next((row for row in gpu_rows if row["uuid"] == GPU_UUID), None)
    if selected is None or selected["name"] != GPU_NAME:
        raise RuntimeError("The pinned CUDA UUID no longer identifies the GTX 1660 SUPER")

    ffmpeg_version = run(["docker", "exec", CONTAINER, "ffmpeg", "-version"]).splitlines()[0]
    encoders = run([
        "docker", "exec", CONTAINER, "ffmpeg", "-hide_banner", "-encoders",
    ])
    if "h264_nvenc" not in encoders:
        raise RuntimeError("Controller FFmpeg has no h264_nvenc encoder")
    command = [
        "docker", "exec", CONTAINER, "ffmpeg", "-hide_banner", "-loglevel", "verbose",
        "-f", "lavfi", "-i", "testsrc=size=640x360:rate=1", "-t", "1",
        "-c:v", "h264_nvenc", "-gpu", "0", "-f", "null", "-",
    ]
    encoded = subprocess.run(command, check=True, capture_output=True, text=True, timeout=30)
    ffmpeg_log = encoded.stderr
    if (
        "GPU #0 - < NVIDIA GeForce GTX 1660 SUPER >" not in ffmpeg_log
        or "supports NVENC" not in ffmpeg_log
        or "1 frames encoded" not in ffmpeg_log
    ):
        raise RuntimeError("Controller FFmpeg did not verify one encoded frame on the selected GPU")

    with urllib.request.urlopen("http://127.0.0.1:7380/health", timeout=3) as response:
        health_status = response.status
    report = {
        "captured_at": datetime.now().astimezone().isoformat(),
        "qualification": "deployed controller container H.264 NVENC on the GTX 1660 SUPER",
        "container": CONTAINER,
        "container_runtime": runtime,
        "cuda_environment": {key: environment.get(key) for key in expected_environment},
        "gpu_inventory": gpu_rows,
        "selected_gpu": selected,
        "ffmpeg_version": ffmpeg_version,
        "ffmpeg_encoder": "h264_nvenc",
        "ffmpeg_device_log": [
            line.strip() for line in ffmpeg_log.splitlines()
            if "GPU #0 -" in line or "supports NVENC" in line or "frames encoded" in line
        ],
        "frames_encoded_to_null_output": 1,
        "controller_health_http_status": health_status,
        "persistent_media_output_created": False,
    }
    evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence/controller-container-nvenc-2026-12-15"
    evidence_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    evidence_dir.chmod(0o700)
    evidence = evidence_dir / "report.json"
    evidence.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    evidence.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"protected_evidence={evidence}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
