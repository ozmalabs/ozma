"""Bounded, offline 1080p AVC provider execution. May be piped to python3 -B - over SSH."""

import hashlib
import json
import os
import socket
import subprocess
import tempfile
import time
from pathlib import Path

W, H, N = 1920, 1080, 12
SIZE = W * H * 3 // 2
BASE = [
    "ffmpeg",
    "-nostdin",
    "-v",
    "error",
    "-xerror",
    "-filter_threads",
    "1",
    "-threads",
    "1",
]


def run(args):
    start = time.monotonic_ns()
    result = subprocess.run(args, capture_output=True, timeout=15, check=False)
    elapsed = (time.monotonic_ns() - start) // 1000
    if result.returncode:
        raise ValueError(result.stderr.decode(errors="replace").strip()[:320])
    return result.stdout, elapsed


def source(path):
    # Byte-identical input across FFmpeg versions. The moving stripe alternates
    # vertical detail and flat regions against a static desktop-like grid.
    row = bytes([50] * 96 + [170] * 2 + [50] * 22) * 16
    uv = bytes([128]) * (W * H // 2)
    digest = hashlib.sha256()
    with path.open("xb") as out:
        for idx in range(N):
            x = 40 + idx * 120
            stripe = row[:x] + bytes([228]) * 96 + row[x + 96 :]
            frame = (stripe * 29 + bytes([128]) * W) * (H // 30) + uv
            digest.update(frame)
            out.write(frame)
    return digest.hexdigest()


def providers():
    yield (
        "cpu",
        [],
        [
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-qp",
            "24",
        ],
        [],
    )
    for dev in sorted(Path("/dev/dri").glob("renderD*"))[:4]:
        yield (
            str(dev),
            ["-vaapi_device", str(dev)],
            ["-vf", "format=nv12,hwupload", "-c:v", "h264_vaapi", "-qp", "24"],
            [
                "-hwaccel",
                "vaapi",
                "-hwaccel_device",
                str(dev),
                "-hwaccel_output_format",
                "vaapi",
            ],
        )
    if Path("/dev/nvidiactl").exists():
        for i in range(2):
            if Path(f"/dev/nvidia{i}").exists():
                yield (
                    f"cuda:{i}",
                    [],
                    [
                        "-c:v",
                        "h264_nvenc",
                        "-gpu",
                        str(i),
                        "-preset",
                        "p1",
                        "-tune",
                        "ull",
                        "-rc",
                        "constqp",
                        "-qp",
                        "24",
                    ],
                    ["-c:v", "h264_cuvid", "-gpu", str(i)],
                )


def main():
    os.environ["MESA_SHADER_CACHE_DISABLE"] = "true"
    with tempfile.TemporaryDirectory(prefix="ov-providers-") as tmp:
        path = Path(tmp) / "input.yuv"
        report = {
            "host": socket.gethostname(),
            "measured_at": time.time(),
            "source": source(path),
            "frames": N,
            "ffmpeg": run(["ffmpeg", "-version"])[0].decode().splitlines()[0],
            "routes": [],
        }
        for name, init, settings, decoder in providers():
            row = {"device": name, "eligible": False, "stage": "encode"}
            report["routes"].append(row)
            output = Path(tmp) / "clip.h264"
            try:
                _, row["encode_us"] = run(
                    BASE
                    + init
                    + [
                        "-f",
                        "rawvideo",
                        "-pix_fmt",
                        "yuv420p",
                        "-s",
                        f"{W}x{H}",
                        "-r",
                        "60",
                        "-i",
                        str(path),
                        "-frames:v",
                        str(N),
                        "-threads",
                        "2",
                    ]
                    + settings
                    + ["-bf", "0", "-g", "60", "-f", "h264", "-y", str(output)]
                )
                row["bytes"] = output.stat().st_size
                row["stage"] = "software verification"
                tail = [
                    "-i",
                    str(output),
                    "-frames:v",
                    str(N + 1),
                    "-threads",
                    "1",
                    "-pix_fmt",
                    "yuv420p",
                    "-f",
                    "rawvideo",
                    "-",
                ]
                pixels, row["decode_us"] = run(BASE + tail)
                if len(pixels) != SIZE * N:
                    raise ValueError("decoded size")
                for i in range(N):
                    line = pixels[i * SIZE + 10 * W : i * SIZE + 11 * W]
                    x = 40 + i * 120
                    if min(line[x + 8 : x + 88]) < 190 or max(line[:20]) > 90:
                        raise ValueError("marker mismatch")
                row["verified_frames"] = N
                row["decoded_sha256"] = hashlib.sha256(pixels).hexdigest()
                if decoder:
                    row["stage"] = "hardware verification"
                    if name.startswith("/dev/dri/"):
                        tail[2:2] = ["-vf", "hwdownload,format=nv12,format=yuv420p"]
                    hw, row["hardware_decode_us"] = run(BASE + decoder + tail)
                    if hw != pixels:
                        raise ValueError("hardware decode differs")
                row.update(stage="verified", eligible=True)
            except (ValueError, subprocess.TimeoutExpired, OSError) as exc:
                row["error"] = str(exc)[:320]
        print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
