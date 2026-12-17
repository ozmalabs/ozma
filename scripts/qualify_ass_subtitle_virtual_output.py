#!/usr/bin/env python3
"""Verify ASS subtitle burn-in and virtual playback on a synthetic clip."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import time


EXPECTED = "ASS SUBTITLE TEST"
EVIDENCE = (
    Path.home() / ".config/ozma/media-qualification/evidence"
    / "ass-subtitle-virtual-2026-12-15"
)


def run(args: list[str], *, timeout: float = 30) -> subprocess.CompletedProcess:
    return subprocess.run(args, check=True, capture_output=True, timeout=timeout)


def mpv_command(path: Path, command: list[object], request_id: int) -> dict:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.settimeout(3)
        connection.connect(str(path))
        connection.sendall((json.dumps({
            "command": command, "request_id": request_id,
        }) + "\n").encode())
        pending = b""
        while True:
            chunk = connection.recv(65536)
            if not chunk:
                raise RuntimeError("mpv IPC closed before replying")
            pending += chunk
            while b"\n" in pending:
                line, pending = pending.split(b"\n", 1)
                reply = json.loads(line)
                if reply.get("request_id") == request_id:
                    return reply


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--evidence-dir", type=Path, default=EVIDENCE)
    args = parser.parse_args()
    for tool in ("ffmpeg", "ffprobe", "mpv", "xvfb-run", "tesseract"):
        if shutil.which(tool) is None:
            parser.error(f"{tool} is required")

    report: dict[str, object] = {
        "schema": "org.ozma.media.ass-subtitle-virtual/1",
        "date": datetime.now(timezone.utc).date().isoformat(),
        "source": "generated 640x360 test pattern, no audio",
        "subtitle": "synthetic ASS dialogue with bold white text and outline",
        "expected_cue": EXPECTED,
        "receiver": "mpv X11 output under Xvfb",
        "burn_in": None,
        "virtual_playback": None,
        "ocr_text": None,
        "result": "incomplete",
    }
    with tempfile.TemporaryDirectory(prefix="ozma-ass-subtitle-") as temp_name:
        root = Path(temp_name)
        ass = root / "sample.ass"
        encoded = root / "burned.mp4"
        frame = root / "frame.png"
        ipc = root / "mpv.sock"
        ass.write_text(
            "[Script Info]\nScriptType: v4.00+\nPlayResX: 640\nPlayResY: 360\n"
            "WrapStyle: 2\nScaledBorderAndShadow: yes\n\n"
            "[V4+ Styles]\n"
            "Format: Name,Fontname,Fontsize,PrimaryColour,SecondaryColour,"
            "OutlineColour,BackColour,Bold,Italic,Underline,StrikeOut,ScaleX,"
            "ScaleY,Spacing,Angle,BorderStyle,Outline,Shadow,Alignment,"
            "MarginL,MarginR,MarginV,Encoding\n"
            "Style: Ozma,DejaVu Sans,34,&H00FFFFFF,&H000000FF,&H00000000,"
            "&H64000000,1,0,0,0,100,100,0,0,1,3,0,2,30,30,36,1\n\n"
            "[Events]\n"
            "Format: Layer,Start,End,Style,Name,MarginL,MarginR,MarginV,Effect,Text\n"
            "Dialogue: 0,0:00:01.000,0:00:03.000,Ozma,,0,0,0,,"
            "{\\pos(320,300)}ASS SUBTITLE TEST\n",
            encoding="utf-8",
        )
        filter_value = f"subtitles=filename={ass}"
        run([
            "ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "color=c=black:size=640x360:rate=24:duration=4",
            "-vf", filter_value, "-an", "-c:v", "libx264", "-pix_fmt", "yuv420p",
            "-movflags", "+faststart", str(encoded),
        ], timeout=60)
        probe = json.loads(run([
            "ffprobe", "-v", "error", "-select_streams", "v:0",
            "-show_entries", "stream=codec_name,width,height,pix_fmt",
            "-of", "json", str(encoded),
        ]).stdout)
        stream = probe["streams"][0]
        if stream != {
            "codec_name": "h264", "width": 640, "height": 360,
            "pix_fmt": "yuv420p",
        }:
            raise RuntimeError("burn-in output has unexpected video properties")
        report["burn_in"] = {
            "codec": stream["codec_name"], "width": stream["width"],
            "height": stream["height"], "pixel_format": stream["pix_fmt"],
        }

        player = subprocess.Popen([
            "xvfb-run", "-a", "-s", "-screen 0 640x360x24", "mpv", "--no-config",
            "--vo=x11", "--ao=null", "--really-quiet", "--no-terminal",
            "--start=1.5", "--keep-open=yes",
            f"--input-ipc-server={ipc}", str(encoded),
        ], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        try:
            deadline = time.monotonic() + 10
            while not ipc.exists() and time.monotonic() < deadline:
                if player.poll() is not None:
                    raise RuntimeError("mpv exited before virtual playback was ready")
                time.sleep(0.05)
            if not ipc.exists():
                raise RuntimeError("mpv virtual output did not create its IPC socket")
            position_value = None
            previous = None
            advancing = False
            deadline = time.monotonic() + 8
            request_id = 1
            while time.monotonic() < deadline:
                position = mpv_command(ipc, ["get_property", "time-pos"], request_id)
                request_id += 1
                value = position.get("data")
                if isinstance(value, (int, float)):
                    if previous is not None and value > previous + 0.02:
                        advancing = True
                    previous = float(value)
                    if value >= 2.0 and advancing:
                        position_value = float(value)
                        break
                time.sleep(0.1)
            if position_value is None:
                raise RuntimeError("mpv did not advance through the ASS cue")
            time.sleep(0.25)
            screenshot = mpv_command(ipc, ["screenshot-to-file", str(frame), "video"], 2)
            if screenshot.get("error") != "success" or not frame.is_file():
                raise RuntimeError(f"mpv virtual output did not capture a frame: {screenshot}")
            ocr = run(["tesseract", str(frame), "stdout", "--psm", "6"], timeout=15)
            text = " ".join(ocr.stdout.decode("utf-8", "replace").upper().split())
            report["ocr_text"] = text
            if EXPECTED not in text:
                raise RuntimeError(f"rendered ASS cue was not visible in virtual output OCR: {text!r}")
            report["virtual_playback"] = {
                "position_seconds": round(position_value, 3),
                "frame_bytes": frame.stat().st_size,
                "xvfb": True,
            }
            report["result"] = "pass"
        finally:
            if player.poll() is None:
                try:
                    mpv_command(ipc, ["quit"], 3)
                    player.wait(timeout=5)
                except Exception:
                    player.terminate()
                    try:
                        player.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        player.kill()
                        player.wait(timeout=3)

    args.evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    args.evidence_dir.chmod(0o700)
    report_path = args.evidence_dir / "report.json"
    report_path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    report_path.chmod(0o600)
    print(json.dumps({
        "result": report["result"], "evidence": str(report_path),
        "ocr_text": report["ocr_text"],
    }, sort_keys=True))
    return 0 if report["result"] == "pass" else 1


if __name__ == "__main__":
    raise SystemExit(main())
